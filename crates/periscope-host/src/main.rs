//! The host: runs on the machine being controlled.
//!
//! It announces itself over mDNS and waits for a viewer on QUIC. A viewer it
//! has not paired with must pair using the code the host prints; after that
//! the viewer's certificate is enough. Then the host streams a screen as
//! H.264 datagrams, tells the viewer where its pointer is, shares clipboard
//! text, and applies the input the viewer sends back. One viewer at a time.
//!
//! It can also run as a service (`periscope-host service`), which starts by
//! itself and reaches the lock screen and UAC prompts on Windows, and the
//! login window on macOS.

mod announce;
mod awake;
mod capture;
mod code_window;
mod cursor;
mod desktop;
mod encode;
#[cfg(windows)]
mod gpu;
#[cfg(target_os = "macos")]
#[path = "gpu_macos/mod.rs"]
mod gpu;
mod input;
mod outbox;
mod permissions;
mod program;
mod screens;
mod service;
mod software;
mod update;

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use periscope_core::identity::{self, Fingerprint, Identity};
use periscope_core::local_session::{self, LocalSession, SentStats};
use periscope_core::pairing::{Pairing, Role, Throttle};
use periscope_core::trust::TrustStore;
use periscope_core::wire::{self, ControlMessage};
use periscope_core::{ALPN, DEFAULT_PORT, PROTOCOL_VERSION};

/// How long a viewer has from connecting to sending `Hello`. The host
/// serves one connection at a time, so a peer that stalls must not hold it.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// How long pairing may take. A person types the code, hence minutes.
const PAIRING_TIMEOUT: Duration = Duration::from_secs(120);

/// How often the host reads the screen layout again during a session, so
/// clicks follow a change of resolution, scale or screens.
const SCREEN_REFRESH: Duration = Duration::from_secs(2);

/// How long a session waits for a screen to appear, as a display that was
/// asleep turns on.
const SCREEN_WAKE: Duration = Duration::from_secs(5);

/// How often the service's host looks, between viewers, whether its program
/// file was replaced (`program`). One look costs one file lookup.
const PROGRAM_CHECK: Duration = Duration::from_secs(2);

struct Options {
    port: u16,
    /// The name viewers list; the machine's name by default.
    name: Option<String>,
    view_only: bool,
    clipboard: bool,
    video: capture::Settings,
    forget_viewers: bool,
    /// Started by the service: on Windows as SYSTEM in the user's session,
    /// on macOS by launchd at the login window or in a user's session.
    service_helper: bool,
    /// Do not look for new releases.
    no_update: bool,
}

/// What the host keeps between sessions.
struct Host {
    provider: Arc<rustls::crypto::CryptoProvider>,
    fingerprint: Fingerprint,
    trusted: TrustStore,
    code: String,
    /// Where the pairing code is written as well as printed, for
    /// `periscope-host service code`.
    code_file: Option<std::path::PathBuf>,
    /// Slows down anyone guessing the code.
    throttle: Throttle,
    /// The note that says macOS has asked for permission to send input:
    /// see [`input`].
    asked_for_input: std::path::PathBuf,
}

impl Host {
    /// Shows the pairing code, and writes it down if the service runs us.
    fn show_code(&self, intro: &str) {
        println!("{intro}: {}", self.code);
        if let Some(path) = &self.code_file
            && let Err(err) = std::fs::write(path, &self.code)
        {
            eprintln!("could not write {}: {err}", path.display());
        }
    }
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        port: DEFAULT_PORT,
        name: None,
        view_only: false,
        clipboard: true,
        video: capture::Settings {
            software: false,
            max_width: None,
        },
        forget_viewers: false,
        service_helper: false,
        no_update: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let port = args.next().context("--port needs a number")?;
                options.port = port.parse().with_context(|| format!("bad port {port}"))?;
            }
            "--view-only" => options.view_only = true,
            "--name" => options.name = Some(args.next().context("--name needs a name")?),
            "--software" => options.video.software = true,
            "--no-clipboard" => options.clipboard = false,
            "--forget-viewers" => options.forget_viewers = true,
            "--service-helper" => options.service_helper = true,
            "--no-update" => options.no_update = true,
            "--max-width" => {
                let width = args.next().context("--max-width needs a number")?;
                options.video.max_width = Some(
                    width
                        .parse()
                        .with_context(|| format!("bad width {width}"))?,
                );
            }
            "--help" | "-h" => {
                println!(
                    "Usage: periscope-host [--port PORT] [--name NAME] [--view-only] [--max-width PIXELS] [--software] [--no-clipboard] [--no-update] [--forget-viewers]"
                );
                println!("       periscope-host --update | --version");
                println!();
                println!("--name            the name viewers list (default: this machine's name)");
                println!("--view-only       ignore mouse and keyboard input from the viewer");
                println!(
                    "--max-width       shrink the screen to at most this width before encoding"
                );
                println!("                  (default: full size on the GPU, 1920 in software)");
                println!("--software        capture and encode on the CPU, even if the GPU can");
                println!(
                    "--no-clipboard    do not share the clipboard (text, images, files) with the viewer"
                );
                println!(
                    "--no-update       do not look for new releases; the service installs them"
                );
                println!("                  by itself otherwise");
                println!("--forget-viewers  unpair every viewer, then quit");
                println!("--update          install the latest release, if newer, then quit");
                println!("--version         print the version, then quit");
                println!();
                println!("periscope-host service    run as a service; see its help");
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}; try --help"),
        }
    }
    Ok(options)
}

fn main() {
    screens::stay_out_of_dock();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("service") => service::command(&args[1..]),
        Some("--version") => {
            println!("periscope-host {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--update") => dg_update::update_cli(&update::SPEC).map_err(anyhow::Error::from),
        _ => tokio::runtime::Runtime::new()
            .context("could not start the async runtime")
            .and_then(|runtime| runtime.block_on(run())),
    };
    if let Err(err) = result {
        eprintln!("periscope-host: {err:#}");
        std::process::exit(1);
    }
}

/// Presses Ctrl+Alt+Del for the viewer. Windows takes it only from a
/// service, so the host asks the one that started it.
fn ctrl_alt_del(options: &Options) {
    match service::request_ctrl_alt_del(options.service_helper) {
        Ok(()) => println!("Asked the service for Ctrl+Alt+Del"),
        Err(err) => println!("Could not press Ctrl+Alt+Del: {err:#}"),
    }
}

/// Where the identity and paired viewers live. The service's host keeps
/// its own, apart from any user's.
fn data_dir(options: &Options) -> anyhow::Result<std::path::PathBuf> {
    if options.service_helper {
        return Ok(service::data_dir());
    }
    identity::data_dir()
}

async fn run() -> anyhow::Result<()> {
    screens::set_dpi_aware();
    let options = parse_args()?;
    let dir = data_dir(&options)?;
    // Before the service's host waits for permission, so the list can say
    // what it waits for.
    permissions::report(status_folder(&options));
    if options.service_helper && !service::prepare_helper(&dir)? {
        return Ok(());
    }
    let mut trusted = TrustStore::load(&dir.join("trusted-viewers.txt"))?;
    if options.forget_viewers {
        trusted.clear()?;
        println!("Forgot every paired viewer.");
        return Ok(());
    }
    let identity = Identity::load_or_create(&dir, "host")?;
    // Left by a host that stopped while a viewer was connected.
    local_session::remove(&status_folder(&options));
    let provider = crypto_provider();
    let mut host = Host {
        code: pairing_code(&provider)?,
        provider: provider.clone(),
        fingerprint: identity.fingerprint(),
        trusted,
        code_file: None,
        throttle: Throttle::new(),
        asked_for_input: dir.join("asked-for-accessibility.txt"),
    };
    if options.service_helper {
        host.code_file = Some(service::code_file(&dir));
    }

    let endpoint = quinn::Endpoint::server(
        server_config(provider, &identity)?,
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, options.port)),
    )
    .with_context(|| format!("could not listen on UDP port {}", options.port))?;
    // Open the primary screen now, so a broken capture shows at once and
    // the log says which encoder is used. With the display asleep there is
    // no screen yet: the host listens anyway, and wakes it for a viewer.
    let screens = screens::list().unwrap_or_else(|err| {
        println!("No screen to open yet, as when the display sleeps: {err:#}");
        Vec::new()
    });
    for screen in &screens {
        let r = screen.rect;
        println!(
            "Screen {}: {}x{} at {},{}{}",
            screen.info.name,
            r.width,
            r.height,
            r.x,
            r.y,
            if screen.info.primary {
                " (primary)"
            } else {
                ""
            }
        );
    }
    let mut captures = HashMap::new();
    if let Some(primary) = screens.first() {
        captures.insert(
            primary.info.name.clone(),
            capture::Capture::open(options.video, primary)?,
        );
    }
    let announcer = announce::Announcer::start(
        &options.name.clone().unwrap_or_else(hostname),
        options.port,
        host.fingerprint,
        screens.len().max(1),
        options.service_helper,
    )?;

    println!(
        "periscope-host {} listening on UDP port {}",
        env!("CARGO_PKG_VERSION"),
        options.port
    );
    println!("Host fingerprint: {}", host.fingerprint.short());
    match host.trusted.peers().len() {
        0 => println!("No viewers paired yet."),
        n => println!(
            "{n} paired viewer(s): {}",
            host.trusted
                .peers()
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
    host.show_code("Pairing code for new viewers");
    if options.view_only {
        println!("View only: input and copies from the viewer are ignored.");
    }

    // The service's host installs a new release itself, keeping it in its
    // own folder, which only administrators can change.
    let mut updates = if options.no_update {
        tokio::sync::mpsc::unbounded_channel().1
    } else if options.service_helper {
        update::watch(true, dir.join("updates"))
    } else {
        update::watch(false, dg_update::user_downloads())
    };

    // The service's host starts again when its program file is replaced,
    // as the viewer's update does on macOS: one running from a deleted file
    // cannot capture the screen there.
    let program = if options.service_helper {
        program::ProgramFile::current()
    } else {
        None
    };
    let mut program_check = tokio::time::interval(PROGRAM_CHECK);
    program_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        // Between viewers, so an update never cuts a session short.
        let incoming = tokio::select! {
            incoming = endpoint.accept() => incoming,
            Some(ready) = updates.recv() => {
                ready.install().await;
                continue;
            }
            _ = program_check.tick(), if program.is_some() => {
                restart_if_replaced(program.as_ref());
                continue;
            }
        };
        let Some(incoming) = incoming else { break };
        let peer = incoming.remote_address();
        // Connections are served one at a time, so a slow one must not
        // hold the host.
        let conn = match tokio::time::timeout(HELLO_TIMEOUT, incoming).await {
            Ok(Ok(conn)) => conn,
            Ok(Err(err)) => {
                eprintln!("{peer}: handshake failed: {err:#}");
                continue;
            }
            Err(_) => {
                eprintln!("{peer}: handshake took too long");
                continue;
            }
        };
        println!("{peer}: connected");
        announcer.set_busy(true);
        match serve(conn, &mut host, &options, &mut captures).await {
            Ok(()) => println!("{peer}: disconnected"),
            Err(err) => println!("{peer}: disconnected: {err:#}"),
        }
        if options.service_helper && input::lacks_permission() {
            // A new process sees permission given since this one started.
            println!("Starting again to see the permission to send input.");
            std::process::exit(service::RESTART);
        }
        restart_if_replaced(program.as_ref());
        announcer.set_busy(false);
    }
    Ok(())
}

/// Quits for the service to start the new program, if this one's file was
/// replaced since it started (`program`).
fn restart_if_replaced(program: Option<&program::ProgramFile>) {
    if program.is_some_and(program::ProgramFile::replaced) {
        println!(
            "This program was replaced, as by an update. Quitting so that the new one starts."
        );
        std::process::exit(service::RESTART);
    }
}

/// The TLS crypto provider. rustls 0.23.48 deprecates its ring provider
/// because ring has no post-quantum key exchange. The other provider,
/// aws-lc-rs, needs extra build tools (CMake, NASM) on Windows. On a LAN,
/// with traffic that is not kept for years, ring is fine for now.
#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The six-digit code a new viewer pairs with. See `periscope_core::pairing`.
fn pairing_code(provider: &rustls::crypto::CryptoProvider) -> anyhow::Result<String> {
    let mut bytes = [0u8; 4];
    provider
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not get random bytes for the pairing code"))?;
    Ok(format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000))
}

/// TLS with the host's own certificate. Viewers must show a certificate
/// too; whether the host trusts it is decided after the handshake, in `serve`.
fn server_config(
    provider: Arc<rustls::crypto::CryptoProvider>,
    identity: &Identity,
) -> anyhow::Result<quinn::ServerConfig> {
    let cert = rustls::pki_types::CertificateDer::from(identity.cert_der.clone());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(identity.key_der.clone());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AnyClientCert(provider)))
        .with_single_cert(vec![cert], key.into())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut transport = quinn::TransportConfig::default();
    // A keyframe can be several megabytes. A small buffer would drop the
    // start of it, which costs another keyframe.
    transport.datagram_send_buffer_size(16 * 1024 * 1024);
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// Requires a client certificate and checks its signature, but not who
/// issued it: viewers sign their own. `serve` checks the fingerprint.
#[derive(Debug)]
struct AnyClientCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::server::danger::ClientCertVerifier for AnyClientCert {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        Ok(rustls::server::danger::ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Announces the host on the LAN. Dropping the daemon stops the announcement.
/// The fingerprint goes in the announcement so a viewer can tell hosts it
/// has paired with from others. It is a hint only; the TLS check decides.
fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "periscope-host".to_string())
}

/// Runs one viewer's session until it disconnects. Captures are kept in
/// `captures` by screen name between sessions; see [`capture::Capture`].
async fn serve(
    conn: quinn::Connection,
    host: &mut Host,
    options: &Options,
    captures: &mut HashMap<String, capture::Capture>,
) -> anyhow::Result<()> {
    // The host serves one viewer at a time, so `handshake` gives each step
    // its own time limit.
    let (mut send, mut recv, viewer) = handshake(&conn, host).await?;
    let parity = wire::version_at_least(&viewer.version, wire::PARITY_SINCE);

    // What the video thread sends, for the status file.
    let sent = capture::Sent::default();
    // So the viewer on this computer can show who is connected.
    let status = StatusFile::start(
        status_folder(options),
        conn.clone(),
        sent.clone(),
        LocalSession {
            viewer: viewer.name,
            app_version: (!viewer.version.is_empty()).then_some(viewer.version),
            addr: conn.remote_address(),
            since: unix_now(),
            updated: unix_now(),
            view_only: options.view_only,
            stats: None,
        },
    );

    // Until the session ends, which drops it. First, as it turns on a
    // display that sleeps, and then the screens are there to list.
    let _awake = awake::KeepAwake::start("Periscope: a viewer is connected");
    // Screens may have come or gone since the last viewer.
    let mut screens = tokio::task::spawn_blocking(|| screens::list_within(SCREEN_WAKE))
        .await
        .context("listing the screens failed")??;
    let welcome = ControlMessage::Welcome {
        screens: screens.iter().map(|s| s.info.clone()).collect(),
        current: 0,
        app_version: env!("CARGO_PKG_VERSION").into(),
        os: periscope_core::keys::this_os().into(),
    };
    send.write_all(&welcome.encode()).await?;

    // Everything the host sends from now on goes through one writer.
    let (out, mut out_rx) = outbox::channel();
    let writer = tokio::spawn(async move {
        while let Some(message) = out_rx.recv().await {
            if send.write_all(&message.encode()).await.is_err() {
                break;
            }
        }
    });

    // The screen being shown, by name: the list is read again during the
    // session, and its order can change.
    let mut shown = screens[0].info.name.clone();
    let rect = Arc::new(Mutex::new(screens[0].rect));
    let link = capture::Link {
        conn: conn.clone(),
        ids: Arc::new(AtomicU32::new(0)),
        out: out.clone(),
        sent: sent.clone(),
        // The viewer's window size, which the video fits; 0 until it says.
        window: Arc::new(AtomicU64::new(0)),
        parity,
    };
    // `None` only if starting another screen failed, which ends the session.
    let mut video = Some(Video::start(captures, options, &screens[0], &link).await?);
    let input =
        (!options.view_only).then(|| input::spawn(rect.clone(), host.asked_for_input.clone()));
    let stop_cursor = Arc::new(AtomicBool::new(false));
    let cursor = cursor::spawn(rect.clone(), out.clone(), stop_cursor.clone());
    let clipboard_folder = if options.clipboard {
        match clipboard_folder(options) {
            Ok(folder) => Some(folder),
            Err(err) => {
                println!("Not sharing the clipboard: {err:#}");
                None
            }
        }
    } else {
        None
    };
    let clipboard = clipboard_folder.map(|folder| {
        let out = out.clone();
        // A host that is only viewed takes nothing from the viewer.
        periscope_clipboard::Sharing::start(conn.clone(), folder, !options.view_only, move |text| {
            let _ = out.send(ControlMessage::Clipboard { text });
        })
    });

    let mut refresh = tokio::time::interval(SCREEN_REFRESH);
    refresh.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick comes at once, and the list is fresh.
    refresh.tick().await;
    let result = loop {
        let message = tokio::select! {
            message = read_message(&mut recv) => message,
            () = status.ended() => {
                println!("The session was ended from this computer.");
                conn.close(ENDED_HERE.into(), b"the session was ended at the host");
                break Ok(());
            }
            _ = refresh.tick() => {
                // Keep the old list if this fails: it is read again soon.
                if let Ok(Ok(fresh)) = tokio::task::spawn_blocking(screens::list).await {
                    screens = fresh;
                    if let Some(screen) = screens.iter().find(|s| s.info.name == shown) {
                        let mut rect = rect.lock().unwrap();
                        if *rect != screen.rect {
                            *rect = screen.rect;
                            let r = screen.rect;
                            println!(
                                "Screen {shown} is now {}x{} at {},{}",
                                r.width, r.height, r.x, r.y
                            );
                        }
                    }
                }
                continue;
            }
        };
        match message {
            Ok(ControlMessage::Input(event)) => {
                if let Some(input) = &input {
                    // Never waits: a full queue drops the event.
                    let _ = input.try_send(event);
                }
            }
            Ok(ControlMessage::RequestKeyframe) => {
                if let Some(video) = &video {
                    video.want_keyframe.store(true, Ordering::Relaxed);
                }
            }
            Ok(ControlMessage::SelectScreen { index }) => {
                let index = index as usize;
                if index >= screens.len() || screens[index].info.name == shown {
                    continue;
                }
                if let Some(video) = video.take() {
                    video.finish(captures).await;
                }
                // Before the new screen's video and pointer positions, so
                // the viewer can tell old frames from new ones.
                let _ = out.send(ControlMessage::ScreenChanged {
                    index: index as u32,
                    first_frame: link.ids.load(Ordering::Relaxed),
                });
                shown = screens[index].info.name.clone();
                *rect.lock().unwrap() = screens[index].rect;
                // Opening a screen can take a while, so it runs off this task.
                match Video::start(captures, options, &screens[index], &link).await {
                    Ok(started) => video = Some(started),
                    Err(err) => break Err(err),
                }
                println!("Showing screen {}", screens[index].info.name);
            }
            Ok(ControlMessage::Clipboard { text }) => {
                if let Some(clipboard) = &clipboard {
                    clipboard.text_from_peer(text);
                }
            }
            Ok(ControlMessage::WindowSize { width, height }) => {
                link.window
                    .store(capture::pack_window(width, height), Ordering::Relaxed);
            }
            Ok(ControlMessage::SecureAttention) => {
                if !options.view_only {
                    ctrl_alt_del(options);
                }
            }
            Ok(other) => break Err(anyhow::anyhow!("unexpected message {other:?}")),
            Err(err) => break Err(err),
        }
    };

    if let Some(video) = video {
        video.finish(captures).await;
    }
    stop_cursor.store(true, Ordering::Relaxed);
    drop(clipboard);
    let _ = tokio::task::spawn_blocking(move || cursor.join()).await;
    writer.abort();
    match result {
        Err(err) if is_closed(&err) => Ok(()),
        other => other,
    }
}

/// A screen being streamed on its own thread.
struct Video {
    name: String,
    want_keyframe: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<Option<capture::Capture>>,
}

impl Video {
    /// Starts streaming `screen`, with a capture from `captures` or a new one.
    async fn start(
        captures: &mut HashMap<String, capture::Capture>,
        options: &Options,
        screen: &screens::Screen,
        link: &capture::Link,
    ) -> anyhow::Result<Self> {
        let name = screen.info.name.clone();
        let capture = match captures.remove(&name) {
            Some(capture) => capture,
            None => {
                // Opening waits for the first image, for up to 2 seconds.
                let (settings, screen) = (options.video, screen.clone());
                tokio::task::spawn_blocking(move || capture::Capture::open(settings, &screen))
                    .await
                    .context("opening the screen failed")??
            }
        };
        // A new viewer, or a viewer on a new screen, starts from a keyframe.
        let want_keyframe = Arc::new(AtomicBool::new(true));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = capture::spawn(capture, link.clone(), want_keyframe.clone(), stop.clone());
        Ok(Self {
            name,
            want_keyframe,
            stop,
            thread,
        })
    }

    /// Stops streaming and keeps the capture for next time, unless it broke.
    async fn finish(self, captures: &mut HashMap<String, capture::Capture>) {
        self.stop.store(true, Ordering::Relaxed);
        let thread = self.thread;
        match tokio::task::spawn_blocking(move || thread.join()).await {
            Ok(Ok(Some(capture))) => {
                captures.insert(self.name, capture);
            }
            Ok(Ok(None)) => {}
            _ => eprintln!("video thread panicked"),
        }
    }
}

/// The viewer, as its `Hello` names it.
struct Viewer {
    name: String,
    version: String,
}

/// From the viewer's `Hello` to just before `Welcome`: checks the protocol,
/// and pairs if the viewer is new or asks to. Each step has its own time
/// limit, as the host serves one connection at a time.
async fn handshake(
    conn: &quinn::Connection,
    host: &mut Host,
) -> anyhow::Result<(quinn::SendStream, quinn::RecvStream, Viewer)> {
    let viewer = peer_fingerprint(conn)?;
    let hello = async {
        let (send, mut recv) = conn.accept_bi().await?;
        let hello = read_message(&mut recv).await?;
        anyhow::Ok((send, recv, hello))
    };
    let (mut send, mut recv, hello) = match tokio::time::timeout(HELLO_TIMEOUT, hello).await {
        Ok(result) => result?,
        Err(_) => {
            conn.close(1u32.into(), b"no hello in time");
            bail!("the viewer did not say hello in time");
        }
    };
    let (name, pair, version) = match hello {
        ControlMessage::Hello {
            protocol_version,
            name,
            pair,
            app_version,
        } => {
            if protocol_version != PROTOCOL_VERSION {
                let reason = mismatch(protocol_version, &app_version);
                return Err(refuse(conn, &mut send, reason).await);
            }
            (name, pair, app_version)
        }
        other => bail!("expected Hello, got {other:?}"),
    };
    // As people see it: "laptop (Periscope 0.3.0)".
    let name_and_version = format!("{name} (Periscope {version})");

    if pair || host.trusted.get(viewer).is_none() {
        // After too many wrong codes, say no at once: no code window, and
        // no wait that would hold the host.
        if let Err(wait) = host.throttle.check(Instant::now()) {
            println!("{name_and_version} asks to pair, but pairing is paused.");
            return Err(refuse(conn, &mut send, paused(wait)).await);
        }
        send.write_all(&ControlMessage::NeedPairing.encode())
            .await?;
        println!(
            "{name_and_version} asks to pair. Pairing code: {}",
            host.code
        );
        // Open while the person at the viewer types the code.
        let window = code_window::CodeWindow::open(&name, &version, &host.code);
        let paired = tokio::time::timeout(
            PAIRING_TIMEOUT,
            pair_with(host, viewer, &mut send, &mut recv),
        )
        .await
        .unwrap_or_else(|_| Err(anyhow::anyhow!("pairing took too long")));
        drop(window);
        // A wrong code, a timeout and a dropped connection all count.
        if let Err(err) = paired {
            let mut reason = format!("{err:#}");
            if host.throttle.failed(Instant::now()) {
                host.code = pairing_code(&host.provider)?;
                host.show_code("Too many failed pairings. New pairing code");
                if let Err(wait) = host.throttle.check(Instant::now()) {
                    println!("{}", paused(wait));
                    reason = format!("{reason}. {}", paused(wait));
                }
            }
            return Err(refuse(conn, &mut send, reason).await);
        }
        host.throttle.succeeded();
        host.trusted.add(viewer, &name)?;
        println!(
            "Paired with {name_and_version}, fingerprint {}",
            viewer.short()
        );
    } else {
        println!(
            "{name_and_version} is paired, fingerprint {}",
            viewer.short()
        );
    }
    Ok((send, recv, Viewer { name, version }))
}

/// Why pairing is refused while it is paused, in plain words.
fn paused(wait: Duration) -> String {
    let seconds = wait.as_secs() + u64::from(wait.subsec_nanos() > 0);
    let time = if seconds < 60 {
        plural(seconds.max(1), "second")
    } else {
        plural(seconds.div_ceil(60), "minute")
    };
    format!("Too many wrong pairing codes. Pairing is paused for {time}.")
}

fn plural(count: u64, unit: &str) -> String {
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}

/// Where this host says who is connected: see [`local_session`].
fn status_folder(options: &Options) -> std::path::PathBuf {
    if options.service_helper {
        local_session::service_folder()
    } else {
        // The same folder the viewer reads, as both use `PERISCOPE_HOME`.
        identity::data_dir().unwrap_or_else(|_| std::env::temp_dir().join("periscope"))
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The close code when the session is ended from the host's computer.
const ENDED_HERE: u32 = 2;

/// The session file, written again now and then while a viewer is
/// connected, and removed when it goes. It also watches for the viewer on
/// this computer asking to end the session.
struct StatusFile {
    dir: std::path::PathBuf,
    ended: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl StatusFile {
    /// Writes `session` every few seconds, with what `sent` says the video
    /// sends and the connection's round trip.
    fn start(
        dir: std::path::PathBuf,
        conn: quinn::Connection,
        sent: capture::Sent,
        mut session: LocalSession,
    ) -> Self {
        // A request left from an earlier session must not end this one.
        local_session::remove(&dir);
        let folder = dir.clone();
        let ended = Arc::new(tokio::sync::Notify::new());
        let notify = ended.clone();
        let task = tokio::spawn(async move {
            let mut warned = false;
            let mut tick = 0;
            loop {
                if tick % local_session::REFRESH_SECS == 0 {
                    session.updated = unix_now();
                    session.stats = sent_stats(&sent, &conn);
                    if let Err(err) = local_session::write(&folder, &session)
                        && !warned
                    {
                        eprintln!("could not say who is connected: {err:#}");
                        warned = true;
                    }
                }
                if local_session::end_requested(&folder, session.since) {
                    notify.notify_one();
                    return;
                }
                tick += 1;
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        });
        Self { dir, ended, task }
    }

    /// Waits until someone at this computer asks to end the session.
    async fn ended(&self) {
        self.ended.notified().await;
    }
}

impl Drop for StatusFile {
    fn drop(&mut self) {
        self.task.abort();
        local_session::remove(&self.dir);
    }
}

/// What the video sends and the round trip, once the video has measured a
/// second.
fn sent_stats(sent: &capture::Sent, conn: &quinn::Connection) -> Option<SentStats> {
    let (rates, (width, height)) = (*sent.lock().unwrap())?;
    Some(SentStats {
        width,
        height,
        fps: rates.fps,
        bits_per_second: rates.bits_per_second,
        encode_ms: rates.busy_per_frame.as_secs_f32() * 1000.0,
        round_trip_ms: conn.rtt().as_secs_f32() * 1000.0,
    })
}

/// Why a viewer on another protocol is refused, naming which side to update.
fn mismatch(protocol: u32, viewer_version: &str) -> String {
    let ours = env!("CARGO_PKG_VERSION");
    let viewer = if viewer_version.is_empty() {
        "an older Periscope".to_string()
    } else {
        format!("Periscope {viewer_version}")
    };
    let update = if protocol < PROTOCOL_VERSION {
        "Update the viewer"
    } else {
        "Update this host"
    };
    format!(
        "this host has Periscope {ours} and the viewer has {viewer}, which cannot work together. {update}."
    )
}

/// Where copies of files from the viewer go, ready to paste, made ready
/// for this session. The service decides for its host: on Windows it runs
/// as SYSTEM, whose temp folder the person at the screen cannot open.
fn clipboard_folder(options: &Options) -> anyhow::Result<std::path::PathBuf> {
    if options.service_helper {
        service::clipboard_folder()
    } else {
        service::user_clipboard_folder()
    }
}

/// Runs the host's side of pairing. Fails if the code is wrong or someone
/// is in the middle.
async fn pair_with(
    host: &Host,
    viewer: Fingerprint,
    send: &mut quinn::SendStream,
    recv: &mut quinn::RecvStream,
) -> anyhow::Result<()> {
    let ControlMessage::Pake(theirs) = read_message(recv).await? else {
        bail!("expected a pairing message");
    };
    let (pairing, ours) = Pairing::start(Role::Host, &host.code);
    send.write_all(&ControlMessage::Pake(ours).encode()).await?;
    let keyed = pairing.finish(&theirs, host.fingerprint, viewer)?;
    let ControlMessage::Proof(proof) = read_message(recv).await? else {
        bail!("expected a pairing proof");
    };
    keyed.verify(&proof)?;
    send.write_all(&ControlMessage::Proof(keyed.proof()).encode())
        .await?;
    Ok(())
}

/// Tells the viewer why it is refused. Returns the error that ends the session.
async fn refuse(
    conn: &quinn::Connection,
    send: &mut quinn::SendStream,
    reason: String,
) -> anyhow::Error {
    let message = ControlMessage::Rejected {
        reason: reason.clone(),
    };
    if send.write_all(&message.encode()).await.is_ok() && send.finish().is_ok() {
        // Give the message time to arrive before the connection closes.
        let _ = tokio::time::timeout(std::time::Duration::from_secs(1), conn.closed()).await;
    }
    anyhow::anyhow!("refused: {reason}")
}

/// The fingerprint of the certificate the viewer showed in TLS.
fn peer_fingerprint(conn: &quinn::Connection) -> anyhow::Result<Fingerprint> {
    let certs = conn
        .peer_identity()
        .context("the viewer showed no certificate")?
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .map_err(|_| anyhow::anyhow!("the viewer's certificate is of an unknown kind"))?;
    let cert = certs.first().context("the viewer showed no certificate")?;
    Ok(Fingerprint::of(cert))
}

fn is_closed(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<quinn::ReadExactError>(),
            Some(quinn::ReadExactError::FinishedEarly(_))
        ) || matches!(
            cause.downcast_ref::<quinn::ConnectionError>(),
            Some(quinn::ConnectionError::ApplicationClosed(_))
        ) || matches!(
            cause.downcast_ref::<quinn::ReadExactError>(),
            Some(quinn::ReadExactError::ReadError(
                quinn::ReadError::ConnectionLost(quinn::ConnectionError::ApplicationClosed(_))
            ))
        )
    })
}

async fn read_message(recv: &mut quinn::RecvStream) -> anyhow::Result<ControlMessage> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let mut buf = vec![0u8; wire::decode_len(len)?];
    recv.read_exact(&mut buf).await?;
    ControlMessage::decode(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_pairing_says_how_long_in_plain_words() {
        let says = |secs| paused(Duration::from_secs(secs));
        assert_eq!(
            says(120),
            "Too many wrong pairing codes. Pairing is paused for 2 minutes."
        );
        assert!(says(30).ends_with("for 30 seconds."));
        assert!(says(1).ends_with("for 1 second."));
        assert!(says(60).ends_with("for 1 minute."));
        assert!(says(61).ends_with("for 2 minutes."));
        assert!(paused(Duration::from_millis(1500)).ends_with("for 2 seconds."));
    }
}
