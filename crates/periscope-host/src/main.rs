//! The host: runs on the machine being controlled.
//!
//! It announces itself over mDNS, waits for a viewer on QUIC, checks the
//! pairing code, then streams the primary screen as H.264 datagrams and
//! applies the input the viewer sends back. One viewer at a time.

mod capture;
mod encode;
mod input;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};
use periscope_core::wire::{self, ControlMessage};
use periscope_core::{ALPN, DEFAULT_PORT, PROTOCOL_VERSION, SERVICE_TYPE};

struct Options {
    port: u16,
    view_only: bool,
    max_width: u32,
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        port: DEFAULT_PORT,
        view_only: false,
        max_width: 1920,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let port = args.next().context("--port needs a number")?;
                options.port = port.parse().with_context(|| format!("bad port {port}"))?;
            }
            "--view-only" => options.view_only = true,
            "--max-width" => {
                let width = args.next().context("--max-width needs a number")?;
                options.max_width = width
                    .parse()
                    .with_context(|| format!("bad width {width}"))?;
            }
            "--help" | "-h" => {
                println!("Usage: periscope-host [--port PORT] [--view-only] [--max-width PIXELS]");
                println!();
                println!("--view-only   ignore mouse and keyboard input from the viewer");
                println!(
                    "--max-width   shrink the screen to at most this width before encoding (default 1920)"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument {other}; try --help"),
        }
    }
    Ok(options)
}

#[tokio::main]
async fn main() {
    if let Err(err) = run().await {
        eprintln!("periscope-host: {err:#}");
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let options = parse_args()?;
    let provider = crypto_provider();
    let code = pairing_code(&provider)?;

    let endpoint = quinn::Endpoint::server(
        server_config(provider)?,
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, options.port)),
    )
    .with_context(|| format!("could not listen on UDP port {}", options.port))?;
    let mut capture = Some(capture::Capture::open()?);
    let _mdns = announce(options.port)?;

    println!(
        "periscope-host {} listening on UDP port {}",
        env!("CARGO_PKG_VERSION"),
        options.port
    );
    println!("Pairing code: {code}");
    if options.view_only {
        println!("View only: input from the viewer is ignored.");
    }

    while let Some(incoming) = endpoint.accept().await {
        let peer = incoming.remote_address();
        let conn = match incoming.await {
            Ok(conn) => conn,
            Err(err) => {
                eprintln!("{peer}: handshake failed: {err:#}");
                continue;
            }
        };
        println!("{peer}: connected");
        match serve(conn, &code, &options, &mut capture).await {
            Ok(()) => println!("{peer}: disconnected"),
            Err(err) => println!("{peer}: disconnected: {err:#}"),
        }
    }
    Ok(())
}

/// The TLS crypto provider. rustls 0.23.48 deprecates its ring provider
/// because ring has no post-quantum key exchange. The other provider,
/// aws-lc-rs, needs extra build tools on Windows, so ring stays until pairing
/// is reworked in step 2.
#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// A six-digit code the viewer must send. It stops other people on the LAN
/// from taking over the machine until proper pairing arrives in step 2.
fn pairing_code(provider: &rustls::crypto::CryptoProvider) -> anyhow::Result<String> {
    let mut bytes = [0u8; 4];
    provider
        .secure_random
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("could not get random bytes for the pairing code"))?;
    Ok(format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000))
}

/// TLS with a fresh self-signed certificate. The viewer does not check it
/// yet, so this hides traffic but does not stop a man in the middle.
fn server_config(
    provider: Arc<rustls::crypto::CryptoProvider>,
) -> anyhow::Result<quinn::ServerConfig> {
    let cert = rcgen::generate_simple_self_signed(vec!["periscope".to_string()])
        .context("could not make a certificate")?;
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![cert.cert.der().clone()], key.into())?;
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

/// Announces the host on the LAN. Dropping the daemon stops the announcement.
fn announce(port: u16) -> anyhow::Result<mdns_sd::ServiceDaemon> {
    let name = hostname();
    let mdns = mdns_sd::ServiceDaemon::new().context("could not start mDNS")?;
    let info = mdns_sd::ServiceInfo::new(
        SERVICE_TYPE,
        &name,
        &format!("{name}.local."),
        "",
        port,
        &[("version", PROTOCOL_VERSION.to_string().as_str())][..],
    )?
    .enable_addr_auto();
    mdns.register(info).context("could not announce on mDNS")?;
    Ok(mdns)
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "periscope-host".to_string())
}

/// Runs one viewer's session until it disconnects.
async fn serve(
    conn: quinn::Connection,
    code: &str,
    options: &Options,
    capture: &mut Option<capture::Capture>,
) -> anyhow::Result<()> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    match read_message(&mut recv).await? {
        ControlMessage::Hello {
            protocol_version,
            code: given,
        } => {
            let refusal = if protocol_version != PROTOCOL_VERSION {
                Some(format!(
                    "the host speaks protocol {PROTOCOL_VERSION}, the viewer {protocol_version}"
                ))
            } else if given != code {
                Some("wrong pairing code".to_string())
            } else {
                None
            };
            if let Some(reason) = refusal {
                send.write_all(
                    &ControlMessage::Rejected {
                        reason: reason.clone(),
                    }
                    .encode(),
                )
                .await?;
                send.finish()?;
                // Give the message time to arrive before the connection closes.
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(1), conn.closed()).await;
                bail!("refused: {reason}");
            }
        }
        other => bail!("expected Hello, got {other:?}"),
    }

    // A broken capture (the display changed, say) is opened again.
    let open = match capture.take() {
        Some(open) => open,
        None => capture::Capture::open()?,
    };
    let (width, height) = (open.width, open.height);
    send.write_all(&ControlMessage::Welcome { width, height }.encode())
        .await?;

    let want_keyframe = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let video = capture::spawn(
        open,
        conn.clone(),
        options.max_width,
        want_keyframe.clone(),
        stop.clone(),
    );
    let input = (!options.view_only).then(input::spawn);

    let result = loop {
        match read_message(&mut recv).await {
            Ok(ControlMessage::Input(event)) => {
                if let Some(input) = &input {
                    let _ = input.send(event);
                }
            }
            Ok(ControlMessage::RequestKeyframe) => want_keyframe.store(true, Ordering::Relaxed),
            Ok(other) => break Err(anyhow::anyhow!("unexpected message {other:?}")),
            Err(err) => break Err(err),
        }
    };

    stop.store(true, Ordering::Relaxed);
    *capture = tokio::task::spawn_blocking(move || video.join())
        .await?
        .unwrap_or_else(|_| {
            eprintln!("video thread panicked");
            None
        });
    match result {
        Err(err) if is_closed(&err) => Ok(()),
        other => other,
    }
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
