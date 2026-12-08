//! The host: runs on the machine being controlled.
//!
//! It announces itself over mDNS and waits for a viewer on QUIC. A viewer it
//! has not paired with must pair using the code the host prints; after that
//! the viewer's certificate is enough. Then the host streams the primary
//! screen as H.264 datagrams and applies the input the viewer sends back.
//! One viewer at a time.

mod capture;
mod encode;
#[cfg(windows)]
mod gpu;
mod input;
mod software;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};
use periscope_core::identity::{self, Fingerprint, Identity};
use periscope_core::pairing::{Pairing, Role};
use periscope_core::trust::TrustStore;
use periscope_core::wire::{self, ControlMessage};
use periscope_core::{ALPN, DEFAULT_PORT, PROTOCOL_VERSION, SERVICE_TYPE};

/// Failed pairings allowed with one code before the host makes a new one.
/// Each failure is one guess out of a million.
const PAIRING_ATTEMPTS: u32 = 3;

/// How long a viewer has from connecting to being let in.
const HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

struct Options {
    port: u16,
    view_only: bool,
    video: capture::Settings,
    forget_viewers: bool,
}

/// What the host keeps between sessions.
struct Host {
    provider: Arc<rustls::crypto::CryptoProvider>,
    fingerprint: Fingerprint,
    trusted: TrustStore,
    code: String,
    failed_pairings: u32,
}

fn parse_args() -> anyhow::Result<Options> {
    let mut options = Options {
        port: DEFAULT_PORT,
        view_only: false,
        video: capture::Settings {
            software: false,
            max_width: None,
        },
        forget_viewers: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" => {
                let port = args.next().context("--port needs a number")?;
                options.port = port.parse().with_context(|| format!("bad port {port}"))?;
            }
            "--view-only" => options.view_only = true,
            "--software" => options.video.software = true,
            "--forget-viewers" => options.forget_viewers = true,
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
                    "Usage: periscope-host [--port PORT] [--view-only] [--max-width PIXELS] [--software] [--forget-viewers]"
                );
                println!();
                println!("--view-only       ignore mouse and keyboard input from the viewer");
                println!(
                    "--max-width       shrink the screen to at most this width before encoding"
                );
                println!("                  (default: full size on the GPU, 1920 in software)");
                println!("--software        capture and encode on the CPU, even if the GPU can");
                println!("--forget-viewers  unpair every viewer, then quit");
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
    let dir = identity::data_dir()?;
    let mut trusted = TrustStore::load(&dir.join("trusted-viewers.txt"))?;
    if options.forget_viewers {
        trusted.clear()?;
        println!("Forgot every paired viewer.");
        return Ok(());
    }
    let identity = Identity::load_or_create(&dir, "host")?;
    let provider = crypto_provider();
    let mut host = Host {
        code: pairing_code(&provider)?,
        provider: provider.clone(),
        fingerprint: identity.fingerprint(),
        trusted,
        failed_pairings: 0,
    };

    let endpoint = quinn::Endpoint::server(
        server_config(provider, &identity)?,
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, options.port)),
    )
    .with_context(|| format!("could not listen on UDP port {}", options.port))?;
    let mut capture = Some(capture::Capture::open(options.video)?);
    let _mdns = announce(options.port, host.fingerprint)?;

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
    println!("Pairing code for new viewers: {}", host.code);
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
        match serve(conn, &mut host, &options, &mut capture).await {
            Ok(()) => println!("{peer}: disconnected"),
            Err(err) => println!("{peer}: disconnected: {err:#}"),
        }
    }
    Ok(())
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
fn announce(port: u16, fingerprint: Fingerprint) -> anyhow::Result<mdns_sd::ServiceDaemon> {
    let name = hostname();
    let mdns = mdns_sd::ServiceDaemon::new().context("could not start mDNS")?;
    let info = mdns_sd::ServiceInfo::new(
        SERVICE_TYPE,
        &name,
        &format!("{name}.local."),
        "",
        port,
        &[
            ("version", PROTOCOL_VERSION.to_string().as_str()),
            ("fp", fingerprint.to_hex().as_str()),
        ][..],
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
    host: &mut Host,
    options: &Options,
    capture: &mut Option<capture::Capture>,
) -> anyhow::Result<()> {
    // The host serves one viewer at a time, so a viewer that stops
    // answering must not hold it for long. Pairing waits for a person to
    // type the code, hence minutes rather than seconds.
    let (mut send, mut recv) =
        match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&conn, host)).await {
            Ok(result) => result?,
            Err(_) => {
                conn.close(1u32.into(), b"handshake took too long");
                bail!("handshake took too long");
            }
        };

    // A broken capture (the display changed, say) is opened again.
    let open = match capture.take() {
        Some(open) => open,
        None => capture::Capture::open(options.video)?,
    };
    let (width, height) = open.screen_size();
    send.write_all(&ControlMessage::Welcome { width, height }.encode())
        .await?;

    let want_keyframe = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let video = capture::spawn(open, conn.clone(), want_keyframe.clone(), stop.clone());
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

/// From the viewer's `Hello` to just before `Welcome`: checks the protocol,
/// and pairs if the viewer is new or asks to.
async fn handshake(
    conn: &quinn::Connection,
    host: &mut Host,
) -> anyhow::Result<(quinn::SendStream, quinn::RecvStream)> {
    let viewer = peer_fingerprint(conn)?;
    let (mut send, mut recv) = conn.accept_bi().await?;
    let (name, pair) = match read_message(&mut recv).await? {
        ControlMessage::Hello {
            protocol_version,
            name,
            pair,
        } => {
            if protocol_version != PROTOCOL_VERSION {
                let reason = format!(
                    "the host speaks protocol {PROTOCOL_VERSION}, the viewer {protocol_version}"
                );
                return Err(refuse(conn, &mut send, reason).await);
            }
            (name, pair)
        }
        other => bail!("expected Hello, got {other:?}"),
    };

    if pair || host.trusted.get(viewer).is_none() {
        send.write_all(&ControlMessage::NeedPairing.encode())
            .await?;
        if let Err(err) = pair_with(host, viewer, &mut send, &mut recv).await {
            host.failed_pairings += 1;
            // Slow down guessing, and change the code after a few misses.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if host.failed_pairings >= PAIRING_ATTEMPTS {
                host.code = pairing_code(&host.provider)?;
                host.failed_pairings = 0;
                println!("Too many failed pairings. New pairing code: {}", host.code);
            }
            return Err(refuse(conn, &mut send, format!("{err:#}")).await);
        }
        host.failed_pairings = 0;
        host.trusted.add(viewer, &name)?;
        println!("Paired with {name} ({})", viewer.short());
    } else {
        println!("{name} is paired ({})", viewer.short());
    }
    Ok((send, recv))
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
