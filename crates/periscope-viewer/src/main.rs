//! The viewer: runs on the machine you sit at.
//!
//! It finds a host over mDNS (or takes an address), connects over QUIC,
//! pairs with it the first time using the code the host shows, decodes the
//! H.264 stream and draws it in a window with the host's pointer, sends
//! mouse and keyboard input back, and shares clipboard text.

mod clipboard;
mod decode;
mod discover;
mod keymap;
#[cfg(windows)]
mod mf_decode;
mod net;
mod update;
mod window;

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use periscope_core::DEFAULT_PORT;
use periscope_core::identity::{self, Identity};
use periscope_core::trust::TrustStore;

struct Options {
    host: Option<String>,
    code: Option<String>,
    snapshot: Option<PathBuf>,
    /// With `snapshot`, keep going and save a numbered picture this often.
    every: Option<Duration>,
    /// The host screen to show first, counting from 1.
    screen: Option<usize>,
    start: net::StartOptions,
    forget_hosts: bool,
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        host: None,
        code: None,
        snapshot: None,
        every: None,
        screen: None,
        start: net::StartOptions {
            software: false,
            clipboard: true,
            ctrl_alt_del: false,
        },
        forget_hosts: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--code" => options.code = Some(args.next().context("--code needs the pairing code")?),
            "--snapshot" => {
                options.snapshot = Some(args.next().context("--snapshot needs a file name")?.into())
            }
            "--every" => {
                let secs = args.next().context("--every needs a number of seconds")?;
                let secs: f64 = secs
                    .parse()
                    .with_context(|| format!("bad number of seconds {secs}"))?;
                anyhow::ensure!(secs > 0.0, "--every needs more than 0 seconds");
                options.every = Some(Duration::from_secs_f64(secs));
            }
            "--forget-hosts" => options.forget_hosts = true,
            "--software" => options.start.software = true,
            "--no-clipboard" => options.start.clipboard = false,
            "--ctrl-alt-del" => options.start.ctrl_alt_del = true,
            "--screen" => {
                let n = args.next().context("--screen needs a number")?;
                let n: usize = n
                    .parse()
                    .with_context(|| format!("bad screen number {n}"))?;
                anyhow::ensure!(n > 0, "screens count from 1");
                options.screen = Some(n);
            }
            "--help" | "-h" => {
                println!(
                    "Usage: periscope [HOST[:PORT]] [--code CODE] [--screen N] [--snapshot FILE.png [--every SECONDS]] [--software] [--no-clipboard] [--ctrl-alt-del] [--forget-hosts]"
                );
                println!("       periscope --update | --version");
                println!();
                println!("Without HOST, periscope looks for hosts on the LAN, paired ones first.");
                println!("--code          the pairing code the host shows; asked for when needed");
                println!("--snapshot      save the first frame to a file and quit, with no window");
                println!("--every         with --snapshot, save FILE-1.png, FILE-2.png and so on");
                println!("                this often, until the host goes away");
                println!(
                    "--screen        the host screen to show, counting from 1 (default: its main one)"
                );
                println!("                in the window, Ctrl+Alt+Shift+1 to 9 switch screens");
                println!("--software      decode on the CPU, even if the GPU can");
                println!("--no-clipboard  do not share clipboard text with the host");
                println!("--ctrl-alt-del  press Ctrl+Alt+Del on the host once connected");
                println!("                in the window, Ctrl+Alt+End does it");
                println!("--forget-hosts  unpair every host, then quit");
                println!("--update        install the latest release, if newer, then quit");
                println!("--version       print the version, then quit");
                std::process::exit(0);
            }
            other if other.starts_with('-') => bail!("unknown argument {other}; try --help"),
            other => options.host = Some(other.to_string()),
        }
    }
    Ok(options)
}

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("periscope {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--update") => periscope_update::update_cli("periscope"),
        _ => run(),
    };
    if let Err(err) = result {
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
    // Not for snapshots, which scripts take.
    let updates = options.snapshot.is_none().then(update::start).flatten();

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
    println!("Connected to {name}");
    for (i, screen) in session.screens.iter().enumerate() {
        println!(
            "  screen {}: {}x{}{}",
            i + 1,
            screen.width,
            screen.height,
            if i == session.current { " (shown)" } else { "" }
        );
    }
    let screen = match options.screen {
        Some(n) if n > session.screens.len() => {
            bail!("{name} has {} screen(s), not {n}", session.screens.len())
        }
        Some(n) => Some(n - 1).filter(|&i| i != session.current),
        None => None,
    };

    anyhow::ensure!(
        options.every.is_none() || options.snapshot.is_some(),
        "--every goes with --snapshot"
    );
    match options.snapshot {
        Some(path) => snapshot(
            &runtime,
            session,
            options.start,
            screen,
            &path,
            options.every,
        ),
        None => {
            let result = window::run(&runtime, session, options.start, screen, &name);
            if let Some(updates) = updates {
                updates.finish();
            }
            result
        }
    }
}

/// Saves the first frame that decodes, with the host's pointer drawn on
/// it, then quits. Useful to check the whole pipeline without a window.
/// With `every`, keeps one connection open and saves a numbered picture
/// that often instead, until the host goes away: for watching the host
/// through something, such as its lock screen.
fn snapshot(
    runtime: &tokio::runtime::Runtime,
    session: net::Session,
    options: net::StartOptions,
    screen: Option<usize>,
    path: &Path,
    every: Option<Duration>,
) -> anyhow::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let latest = session.latest.clone();
    let stream = {
        let _guard = runtime.enter();
        session.start(options, move |event| {
            let _ = tx.send(event);
        })
    };
    if let Some(index) = screen {
        stream.select_screen(index);
    }
    let mut pointer = HostPointer::default();
    let result = match every {
        None => wait_for_picture(&rx, &latest, screen.is_some(), &mut pointer, path),
        Some(every) => (1..).try_for_each(|n| {
            if n > 1 {
                std::thread::sleep(every);
                // A still screen sends nothing new: ask for it again.
                stream.request_keyframe();
            }
            let switching = n == 1 && screen.is_some();
            wait_for_picture(&rx, &latest, switching, &mut pointer, &numbered(path, n))
        }),
    };
    runtime.block_on(stream.close());
    result
}

/// `shot.png` becomes `shot-3.png`.
fn numbered(path: &Path, n: u32) -> PathBuf {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let name = match path.extension() {
        Some(ext) => format!("{stem}-{n}.{}", ext.to_string_lossy()),
        None => format!("{stem}-{n}"),
    };
    path.with_file_name(name)
}

/// What the snapshot has heard of the host's pointer so far.
#[derive(Default)]
struct HostPointer {
    image: Option<std::sync::Arc<periscope_core::wire::CursorImage>>,
    /// `None` when hidden or on another screen.
    at: Option<(f32, f32)>,
}

fn wait_for_picture(
    rx: &std::sync::mpsc::Receiver<net::Event>,
    latest: &net::Latest,
    mut switching: bool,
    pointer: &mut HostPointer,
    path: &Path,
) -> anyhow::Result<()> {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut frame = None;
    // After the first frame, wait a little longer for the pointer.
    let mut pointer_deadline = None;
    loop {
        let until = pointer_deadline.unwrap_or(deadline);
        let left = until.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(net::Event::Frame) => {
                let taken = latest.take();
                if !switching && frame.is_none() && taken.is_some() {
                    frame = taken;
                    pointer_deadline = Some(std::time::Instant::now() + Duration::from_millis(300));
                }
            }
            Ok(net::Event::ScreenChanged(_)) => switching = false,
            Ok(net::Event::CursorShape(image)) => pointer.image = Some(image),
            Ok(net::Event::CursorPosition { x, y, visible }) => {
                pointer.at = visible.then_some((x, y));
            }
            Ok(net::Event::Closed(reason)) => {
                bail!("the host closed the connection: {reason}")
            }
            Err(_) => break,
        }
        if frame.is_some() && pointer.image.is_some() && pointer.at.is_some() {
            break;
        }
    }
    let frame = frame.context("no frame arrived within 10 seconds")?;
    let mut rgba = frame.to_rgba();
    let pointer = match (&pointer.image, pointer.at) {
        (Some(image), Some((x, y))) => {
            let px = (x * (frame.width - 1) as f32).round() as i32;
            let py = (y * (frame.height - 1) as f32).round() as i32;
            periscope_core::cursor::draw(&mut rgba, frame.width, frame.height, image, px, py);
            format!(", pointer ({}x{}) at {px},{py}", image.width, image.height)
        }
        _ => ", pointer not on this screen".to_string(),
    };
    let image = image::RgbaImage::from_raw(frame.width, frame.height, rgba)
        .context("frame has the wrong size")?;
    image
        .save(path)
        .with_context(|| format!("could not save {}", path.display()))?;
    println!(
        "Saved a {}x{} frame to {}{pointer}",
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
