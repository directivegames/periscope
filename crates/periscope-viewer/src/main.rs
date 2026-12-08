//! The viewer: runs on the machine you sit at.
//!
//! It finds a host over mDNS (or takes an address), connects over QUIC,
//! decodes the H.264 stream and draws it in a window, and sends mouse and
//! keyboard input back.

mod discover;
mod keymap;
mod net;
mod window;

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, bail};
use periscope_core::DEFAULT_PORT;

struct Options {
    host: Option<String>,
    code: Option<String>,
    snapshot: Option<PathBuf>,
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        host: None,
        code: None,
        snapshot: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--code" => options.code = Some(args.next().context("--code needs the pairing code")?),
            "--snapshot" => {
                options.snapshot = Some(args.next().context("--snapshot needs a file name")?.into())
            }
            "--help" | "-h" => {
                println!("Usage: periscope [HOST[:PORT]] [--code CODE] [--snapshot FILE.png]");
                println!();
                println!("Without HOST, periscope looks for hosts on the LAN.");
                println!("--snapshot saves the first frame to a file and quits, with no window.");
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
    let runtime = tokio::runtime::Runtime::new()?;

    let (addr, name) = match &options.host {
        Some(host) => (resolve(host)?, host.clone()),
        None => {
            println!("Looking for hosts on the LAN...");
            let host = discover::find_host(Duration::from_secs(3))?;
            println!("Found {} at {}", host.name, host.addr);
            (host.addr, host.name)
        }
    };
    let code = match options.code {
        Some(code) => code,
        None => prompt("Pairing code shown by the host: ")?,
    };

    let session = runtime.block_on(net::connect(addr, &code))?;
    println!(
        "Connected to {name}, screen {}x{}",
        session.width, session.height
    );

    match options.snapshot {
        Some(path) => snapshot(&runtime, session, &path),
        None => window::run(&runtime, session, &name),
    }
}

/// Saves the first frame that decodes, then quits. Useful to check the
/// whole pipeline without a window.
fn snapshot(
    runtime: &tokio::runtime::Runtime,
    session: net::Session,
    path: &PathBuf,
) -> anyhow::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let latest = session.latest.clone();
    let _guard = runtime.enter();
    let stream = session.start(move |event| {
        let _ = tx.send(event);
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(net::Event::Frame) => {
            let frame = latest
                .lock()
                .unwrap()
                .take()
                .context("frame went missing")?;
            let image = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba)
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
            stream.close();
            Ok(())
        }
        Ok(net::Event::Closed(reason)) => bail!("the host closed the connection: {reason}"),
        Err(_) => bail!("no frame arrived within 10 seconds"),
    }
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

fn prompt(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}
