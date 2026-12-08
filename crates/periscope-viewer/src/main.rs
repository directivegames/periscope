//! The viewer: runs on the machine you sit at.
//!
//! It finds a host over mDNS (or takes an address), connects over QUIC,
//! pairs with it the first time using the code the host shows, decodes the
//! H.264 stream and draws it in a window, and sends mouse and keyboard input
//! back.

mod decode;
mod discover;
mod keymap;
#[cfg(windows)]
mod mf_decode;
mod net;
mod window;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use periscope_core::DEFAULT_PORT;
use periscope_core::identity::{self, Identity};
use periscope_core::trust::TrustStore;

struct Options {
    host: Option<String>,
    code: Option<String>,
    snapshot: Option<PathBuf>,
    software: bool,
    forget_hosts: bool,
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        host: None,
        code: None,
        snapshot: None,
        software: false,
        forget_hosts: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--code" => options.code = Some(args.next().context("--code needs the pairing code")?),
            "--snapshot" => {
                options.snapshot = Some(args.next().context("--snapshot needs a file name")?.into())
            }
            "--forget-hosts" => options.forget_hosts = true,
            "--software" => options.software = true,
            "--help" | "-h" => {
                println!(
                    "Usage: periscope [HOST[:PORT]] [--code CODE] [--snapshot FILE.png] [--software] [--forget-hosts]"
                );
                println!();
                println!("Without HOST, periscope looks for hosts on the LAN, paired ones first.");
                println!("--code          the pairing code the host shows; asked for when needed");
                println!("--snapshot      save the first frame to a file and quit, with no window");
                println!("--software      decode on the CPU, even if the GPU can");
                println!("--forget-hosts  unpair every host, then quit");
                std::process::exit(0);
            }
            other if other.starts_with('-') => bail!("unknown argument {other}; try --help"),
            other => options.host = Some(other.to_string()),
        }
    }
    Ok(options)
}

fn main() {
    if let Err(err) = run() {
        eprintln!("periscope: {err:#}");
        std::process::exit(1);
    }
}

fn run() -> anyhow::Result<()> {
    let options = parse_args()?;
    let dir = identity::data_dir()?;
    let mut hosts = TrustStore::load(&dir.join("trusted-hosts.txt"))?;
    if options.forget_hosts {
        hosts.clear()?;
        println!("Forgot every paired host.");
        return Ok(());
    }
    let identity = Identity::load_or_create(&dir, "viewer")?;
    let runtime = tokio::runtime::Runtime::new()?;

    let (addr, name) = match &options.host {
        Some(host) => (resolve(host)?, host.clone()),
        None => {
            println!("Looking for hosts on the LAN...");
            let host = discover::find_host(Duration::from_secs(3), &hosts)?;
            println!("Found {} at {}", host.name, host.addr);
            (host.addr, host.name)
        }
    };

    let this_machine = hostname();
    let trust = net::Trust {
        identity: &identity,
        hosts: &mut hosts,
        name: &this_machine,
    };
    let code = options.code;
    let session = runtime.block_on(net::connect(addr, &name, trust, move || match code {
        Some(code) => Ok(code),
        None => prompt("Pairing code shown by the host: "),
    }))?;
    println!(
        "Connected to {name}, screen {}x{}",
        session.width, session.height
    );

    match options.snapshot {
        Some(path) => snapshot(&runtime, session, options.software, &path),
        None => window::run(&runtime, session, options.software, &name),
    }
}

/// Saves the first frame that decodes, then quits. Useful to check the
/// whole pipeline without a window.
fn snapshot(
    runtime: &tokio::runtime::Runtime,
    session: net::Session,
    software: bool,
    path: &PathBuf,
) -> anyhow::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let latest = session.latest.clone();
    let stream = {
        let _guard = runtime.enter();
        session.start(software, move |event| {
            let _ = tx.send(event);
        })
    };
    let result = match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(net::Event::Frame) => save_frame(&latest, path),
        Ok(net::Event::Closed(reason)) => {
            Err(anyhow::anyhow!("the host closed the connection: {reason}"))
        }
        Err(_) => Err(anyhow::anyhow!("no frame arrived within 10 seconds")),
    };
    runtime.block_on(stream.close());
    result
}

fn save_frame(latest: &std::sync::Mutex<Option<net::Frame>>, path: &PathBuf) -> anyhow::Result<()> {
    let frame = latest
        .lock()
        .unwrap()
        .take()
        .context("frame went missing")?;
    let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.to_rgba())
        .context("frame has the wrong size")?;
    image
        .save(path)
        .with_context(|| format!("could not save {}", path.display()))?;
    println!(
        "Saved a {}x{} frame to {}",
        frame.width,
        frame.height,
        path.display()
    );
    Ok(())
}

fn resolve(host: &str) -> anyhow::Result<SocketAddr> {
    use std::net::ToSocketAddrs;
    let with_port = if host.parse::<std::net::IpAddr>().is_ok() || !host.contains(':') {
        format!("{host}:{DEFAULT_PORT}")
    } else {
        host.to_string()
    };
    with_port
        .to_socket_addrs()
        .with_context(|| format!("could not resolve {host}"))?
        .find(SocketAddr::is_ipv4)
        .with_context(|| format!("{host} has no IPv4 address"))
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "periscope viewer".to_string())
}

fn prompt(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}
