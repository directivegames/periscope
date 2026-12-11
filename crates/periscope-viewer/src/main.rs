//! The viewer: runs on the machine you sit at.
//!
//! Started without an address it opens a window listing the hosts it has
//! paired with and the ones on the network (`hosts_window`). With one, or
//! when the list starts a session, it connects over QUIC,
//! pairs with it the first time using the code the host shows, decodes the
//! H.264 stream and draws it in a window with the host's pointer, sends
//! mouse and keyboard input back, and shares the clipboard.

// A release build has no console window; command-line use attaches to the
// one it was started from.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

/// Prints a line on standard output and ignores errors. A session from the
/// list writes to a pipe, and the list may have closed: the session goes on.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

/// Prints a line on standard error and ignores errors, as [`say`] does.
macro_rules! warn {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

mod decode;
mod demo;
mod discover;
mod hosts_window;
mod keymap;
#[cfg(windows)]
mod mf_decode;
mod net;
mod overlay;
mod service;
mod update;
mod window;
mod zero_copy;

use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use periscope_core::DEFAULT_PORT;
use periscope_core::hosts::{Recent, RecentHosts};
use periscope_core::identity::{self, Fingerprint, Identity};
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
    /// Started by the host list: never ask on the console, and say what
    /// happened through the exit code and output the list reads.
    from_list: bool,
    /// The host's name, for the window title and the paired list, when
    /// `host` is only its address.
    name: Option<String>,
    /// The host's certificate fingerprint, when the caller knows which
    /// host it means. Another host at that address is refused.
    fingerprint: Option<Fingerprint>,
}

/// The error of a session from the list whose pairing the user cancelled.
/// It exits with `hosts_window::CANCELLED`, which the list does not report.
#[derive(Debug)]
struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("pairing was cancelled")
    }
}

impl std::error::Error for Cancelled {}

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
            stats_every_second: false,
        },
        forget_hosts: false,
        from_list: false,
        name: None,
        fingerprint: None,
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
            "--from-list" => {
                options.from_list = true;
                options.start.stats_every_second = true;
            }
            // Any argument means no window; this one is for when there is
            // no other.
            "--find" => {}
            "--name" => options.name = Some(args.next().context("--name needs a name")?),
            "--fingerprint" => {
                let hex = args
                    .next()
                    .context("--fingerprint needs the host's fingerprint")?;
                options.fingerprint = Some(
                    Fingerprint::from_hex(&hex)
                        .with_context(|| format!("bad fingerprint {hex}"))?,
                );
            }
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
                    "Usage: periscope [HOST[:PORT]] [--code CODE] [--fingerprint HEX] [--screen N] [--snapshot FILE.png [--every SECONDS]] [--software] [--no-clipboard] [--ctrl-alt-del] [--forget-hosts]"
                );
                println!("       periscope --update | --version");
                println!("       periscope --find");
                println!();
                println!("Without HOST, periscope opens a window that lists the hosts on the LAN.");
                println!(
                    "--find          without a window, connect to a host on the LAN, paired ones first"
                );
                println!("--code          the pairing code the host shows; asked for when needed");
                println!(
                    "--fingerprint   the host's fingerprint, 64 hex digits; refuse any other host"
                );
                println!("--snapshot      save the first frame to a file and quit, with no window");
                println!("--every         with --snapshot, save FILE-1.png, FILE-2.png and so on");
                println!("                this often, until the host goes away");
                println!(
                    "--screen        the host screen to show, counting from 1 (default: its main one)"
                );
                println!("                in the window, Ctrl+Alt+Shift+1 to 9 switch screens");
                println!("--software      decode on the CPU, even if the GPU can");
                println!(
                    "--no-clipboard  do not share the clipboard (text, images, files) with the host"
                );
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
    if std::env::args().len() > 1 {
        attach_console();
    }
    let result = match std::env::args().nth(1).as_deref() {
        None => hosts_window(),
        Some("--version") => {
            println!("periscope {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--update") => dg_update::update_cli(&update::SPEC).map_err(anyhow::Error::from),
        _ => run(),
    };
    if let Err(err) = result {
        warn!("periscope: {err:#}");
        let code = if err.is::<Cancelled>() {
            hosts_window::CANCELLED
        } else {
            1
        };
        std::process::exit(code);
    }
}

/// Opens the host list.
fn hosts_window() -> anyhow::Result<()> {
    let dir = identity::data_dir()?;
    let identity = Identity::load_or_create(&dir, "viewer")?;
    if demo::active() {
        hosts_window::run(dir, demo::NAME.into(), demo::FINGERPRINT.into());
    } else {
        hosts_window::run(dir, hostname(), identity.fingerprint().short());
    }
    Ok(())
}

/// Lets a release build, which has no console of its own, print to the
/// console it was started from.
fn attach_console() {
    #[cfg(all(windows, not(debug_assertions)))]
    {
        unsafe extern "system" {
            fn GetStdHandle(which: u32) -> isize;
            fn AttachConsole(process: u32) -> i32;
        }
        const STD_OUTPUT_HANDLE: u32 = -11i32 as u32;
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        // SAFETY: plain Win32 calls with constant arguments.
        unsafe {
            // Output that goes to a pipe, as from the host list, stays there.
            let handle = GetStdHandle(STD_OUTPUT_HANDLE);
            if handle == 0 || handle == -1 {
                AttachConsole(ATTACH_PARENT_PROCESS);
            }
        }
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
    // Not for snapshots, which scripts take, nor for sessions from the
    // list, which looks for updates itself.
    if options.snapshot.is_none() && !options.from_list {
        update::mention();
    }

    let (addr, name) = match &options.host {
        Some(host) => (
            resolve(host)?,
            options.name.clone().unwrap_or_else(|| host.clone()),
        ),
        None => {
            say!("Looking for hosts on the LAN...");
            let host = discover::find_host(Duration::from_secs(3), &hosts)?;
            (host.addr, host.name)
        }
    };
    // The name may come from the network, and the list reads this
    // program's output line by line.
    let name = printable(&name);
    if options.host.is_none() {
        say!("Found {name} at {addr}");
    }

    let this_machine = hostname();
    let trust = net::Trust {
        identity: &identity,
        hosts: &mut hosts,
        name: &this_machine,
        expected: options.fingerprint,
    };
    let code = options.code;
    let from_list = options.from_list;
    let session = runtime.block_on(net::connect(addr, &name, trust, move || match code {
        Some(code) => Ok(code),
        None if from_list => ask_list_for_code(),
        None => prompt("Pairing code shown by the host: "),
    }))?;
    // The host list waits for this line.
    say!("{}{name}", hosts_window::CONNECTED);
    say!(
        "{name} has Periscope {} on {}.",
        session.host_version,
        periscope_core::hosts::os_label(&session.host_os)
    );
    if periscope_core::keys::swaps_control_and_command(
        periscope_core::keys::this_os(),
        &session.host_os,
    ) {
        say!("Control and Command are swapped, so shortcuts such as copy stay the same.");
    }
    remember(&dir, addr, &session);
    for (i, screen) in session.screens.iter().enumerate() {
        say!(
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
        None => window::run(&runtime, session, options.start, screen, &name),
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
                // A snapshot has no window, so its pictures are in memory.
                let taken = latest.take().and_then(decode::Picture::into_memory);
                if !switching && frame.is_none() && taken.is_some() {
                    frame = taken;
                    pointer_deadline = Some(std::time::Instant::now() + Duration::from_millis(300));
                }
            }
            Ok(net::Event::ScreenChanged(_)) => switching = false,
            Ok(net::Event::Stats(_)) => {}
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
    say!(
        "Saved a {}x{} frame to {}{pointer}",
        frame.width,
        frame.height,
        path.display()
    );
    Ok(())
}

/// Notes the connection for the host list, which shows a paired host that
/// is switched off with its last address and when it was last used.
fn remember(dir: &Path, addr: SocketAddr, session: &net::Session) {
    let used = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let recent = Recent {
        fingerprint: session.host,
        addr,
        used,
        screens: session.screens.len() as u32,
    };
    let result =
        RecentHosts::load(&dir.join("recent-hosts.txt")).and_then(|mut hosts| hosts.record(recent));
    if let Err(err) = result {
        // Only the list's note; the session goes on.
        say!("could not note the connection: {err:#}");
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

/// `name` without control characters, such as a newline, so it prints on
/// one line.
fn printable(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).collect()
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "Periscope viewer".to_string())
}

/// Asks the host list for the pairing code, over this session's output and
/// input. The connection stays open meanwhile, and the host shows the code.
fn ask_list_for_code() -> anyhow::Result<String> {
    say!("{}", hosts_window::ASK_CODE);
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let code = line.trim();
    if code.is_empty() {
        return Err(Cancelled.into());
    }
    Ok(code.to_string())
}

fn prompt(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_loses_its_control_characters() {
        assert_eq!(
            printable(
                "Office
Connected to x
	"
            ),
            "OfficeConnected to x"
        );
        assert_eq!(printable("Café 2"), "Café 2");
    }
}
