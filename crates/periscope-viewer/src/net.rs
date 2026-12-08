//! The connection to the host: the handshake, the video datagrams and the
//! control stream.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use periscope_core::identity::{Fingerprint, Identity};
use periscope_core::pairing::{self, Pairing, Role};
use periscope_core::trust::TrustStore;
use periscope_core::video::{EncodedFrame, Reassembler};
use periscope_core::wire::{self, ControlMessage, InputEvent};
use periscope_core::yuv::Nv12;
use periscope_core::{ALPN, PROTOCOL_VERSION};
use tokio::sync::mpsc;

/// A decoded frame, ready to draw.
pub type Frame = Nv12;

/// What the network side tells the window.
pub enum Event {
    /// A new frame is in [`Session::latest`].
    Frame,
    /// The connection ended.
    Closed(String),
}

/// A connection that has passed the handshake.
pub struct Session {
    pub width: u32,
    pub height: u32,
    /// The newest decoded frame. The window takes it; frames it never took
    /// are simply replaced, so a slow window never falls behind.
    pub latest: Arc<Mutex<Option<Frame>>>,
    conn: quinn::Connection,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    endpoint: quinn::Endpoint,
}

/// Sends input to the host, and closes the connection.
#[derive(Clone)]
pub struct Stream {
    control: mpsc::UnboundedSender<ControlMessage>,
    conn: quinn::Connection,
    endpoint: quinn::Endpoint,
}

impl Stream {
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.control.send(ControlMessage::Input(event));
    }

    /// Closes the connection and waits a moment for the host to hear it,
    /// so it does not wait for a timeout. Call before the program exits.
    pub async fn close(&self) {
        self.conn.close(0u32.into(), b"bye");
        drain(&self.endpoint).await;
    }
}

async fn drain(endpoint: &quinn::Endpoint) {
    let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
}

/// Who the viewer is and who it trusts, for [`connect`].
pub struct Trust<'a> {
    pub identity: &'a Identity,
    pub hosts: &'a mut TrustStore,
    /// This machine's name, which the host shows and keeps.
    pub name: &'a str,
}

/// Connects and gets through the handshake. If the host is not paired yet,
/// `ask_code` is called for the code the host shows, and the two pair.
pub async fn connect(
    addr: SocketAddr,
    host_name: &str,
    trust: Trust<'_>,
    ask_code: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<Session> {
    let mut endpoint = quinn::Endpoint::client(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
    endpoint.set_default_client_config(client_config(trust.identity)?);
    let conn = endpoint
        .connect(addr, "periscope")?
        .await
        .with_context(|| format!("could not connect to {addr}"))?;

    match handshake(&conn, host_name, trust, ask_code).await {
        Ok((width, height, send, recv)) => Ok(Session {
            width,
            height,
            latest: Arc::new(Mutex::new(None)),
            conn,
            send,
            recv,
            endpoint,
        }),
        Err(err) => {
            conn.close(1u32.into(), b"handshake failed");
            drain(&endpoint).await;
            Err(err)
        }
    }
}

/// From `Hello` to `Welcome`, pairing on the way if needed. Returns the
/// host's screen size and the control stream.
async fn handshake(
    conn: &quinn::Connection,
    host_name: &str,
    trust: Trust<'_>,
    ask_code: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<(u32, u32, quinn::SendStream, quinn::RecvStream)> {
    let host = peer_fingerprint(conn)?;
    let paired = trust.hosts.get(host).is_some();
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(
        &ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            name: trust.name.to_string(),
            pair: !paired,
        }
        .encode(),
    )
    .await?;

    let mut answer = read_message(&mut recv)
        .await
        .context("the host did not answer")?;
    if let ControlMessage::NeedPairing = answer {
        if paired {
            println!("{host_name} has forgotten this viewer, so the two must pair again.");
        } else {
            println!(
                "{host_name} is not paired with this viewer (host fingerprint {}).",
                host.short()
            );
        }
        let code = ask_code()?;
        pairing::check_code(&code)?;
        pair_with(
            &code,
            host,
            trust.identity.fingerprint(),
            &mut send,
            &mut recv,
        )
        .await?;
        trust.hosts.add(host, host_name)?;
        println!("Paired with {host_name}. Next time no code is needed.");
        answer = read_message(&mut recv)
            .await
            .context("the host did not answer")?;
    } else if !paired {
        // The viewer asked to pair; a host that skips it is not to be trusted.
        bail!("the host did not pair, but this viewer does not know it");
    }

    match answer {
        ControlMessage::Welcome { width, height } => Ok((width, height, send, recv)),
        ControlMessage::Rejected { reason } => bail!("the host refused: {reason}"),
        other => bail!("expected Welcome, got {other:?}"),
    }
}

/// Runs the viewer's side of pairing. See `periscope_core::pairing`.
async fn pair_with(
    code: &str,
    host: Fingerprint,
    viewer: Fingerprint,
    send: &mut quinn::SendStream,
    recv: &mut quinn::RecvStream,
) -> anyhow::Result<()> {
    let (pairing, ours) = Pairing::start(Role::Viewer, code);
    send.write_all(&ControlMessage::Pake(ours).encode()).await?;
    let theirs = match read_message(recv).await? {
        ControlMessage::Pake(theirs) => theirs,
        ControlMessage::Rejected { reason } => bail!("the host refused: {reason}"),
        other => bail!("expected a pairing message, got {other:?}"),
    };
    let keyed = pairing.finish(&theirs, host, viewer)?;
    send.write_all(&ControlMessage::Proof(keyed.proof()).encode())
        .await?;
    match read_message(recv).await? {
        ControlMessage::Proof(proof) => keyed.verify(&proof),
        ControlMessage::Rejected { reason } => bail!("the host refused: {reason}"),
        other => bail!("expected a pairing proof, got {other:?}"),
    }
}

/// The fingerprint of the certificate the host showed in TLS.
fn peer_fingerprint(conn: &quinn::Connection) -> anyhow::Result<Fingerprint> {
    let certs = conn
        .peer_identity()
        .context("the host showed no certificate")?
        .downcast::<Vec<rustls::pki_types::CertificateDer<'static>>>()
        .map_err(|_| anyhow::anyhow!("the host's certificate is of an unknown kind"))?;
    let cert = certs.first().context("the host showed no certificate")?;
    Ok(Fingerprint::of(cert))
}

impl Session {
    /// Starts receiving video and sending input. `notify` is called from
    /// other threads for every [`Event`]. With `software`, decodes on the
    /// CPU even where the GPU could. Must run inside the tokio runtime.
    pub fn start(self, software: bool, notify: impl Fn(Event) + Send + Sync + 'static) -> Stream {
        let notify = Arc::new(notify);
        let (control, mut control_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let Session {
            latest,
            conn,
            mut send,
            mut recv,
            endpoint,
            ..
        } = self;

        // Control messages out.
        tokio::spawn(async move {
            while let Some(message) = control_rx.recv().await {
                if send.write_all(&message.encode()).await.is_err() {
                    break;
                }
            }
        });

        // The host sends nothing more on the control stream; reading it
        // tells us when it goes away.
        {
            let notify = notify.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                let reason = match read_message(&mut recv).await {
                    Ok(message) => format!("unexpected message {message:?}"),
                    Err(_) => match conn.closed().await {
                        quinn::ConnectionError::LocallyClosed => return,
                        err => err.to_string(),
                    },
                };
                notify(Event::Closed(reason));
            });
        }

        // Video: datagrams to frames on this task, decoding on a thread.
        let (frames_tx, frames_rx) = std::sync::mpsc::channel::<EncodedFrame>();
        {
            let control = control.clone();
            let notify = notify.clone();
            std::thread::spawn(move || decode(frames_rx, latest, control, notify, software));
        }
        {
            let control = control.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                let mut reassembler = Reassembler::new();
                let mut asked = KeyframeAsker::default();
                // Ask at once: the host may have sent the first keyframe
                // before this task started listening.
                asked.ask(&control);
                while let Ok(datagram) = conn.read_datagram().await {
                    let pushed = match reassembler.push(&datagram) {
                        Ok(pushed) => pushed,
                        Err(err) => {
                            eprintln!("bad video datagram: {err:#}");
                            continue;
                        }
                    };
                    if pushed.request_keyframe {
                        asked.ask(&control);
                    }
                    if let Some(frame) = pushed.frame
                        && frames_tx.send(frame).is_err()
                    {
                        break;
                    }
                }
            });
        }

        Stream {
            control,
            conn,
            endpoint,
        }
    }
}

/// Asks for keyframes, but not more than a few times a second: a keyframe
/// takes a while to arrive, and every loss until then would ask again.
#[derive(Default)]
struct KeyframeAsker {
    last: Option<Instant>,
}

impl KeyframeAsker {
    fn ask(&mut self, control: &mpsc::UnboundedSender<ControlMessage>) {
        if self
            .last
            .is_none_or(|last| last.elapsed() > Duration::from_millis(250))
        {
            self.last = Some(Instant::now());
            let _ = control.send(ControlMessage::RequestKeyframe);
        }
    }
}

fn decode(
    frames: std::sync::mpsc::Receiver<EncodedFrame>,
    latest: Arc<Mutex<Option<Frame>>>,
    control: mpsc::UnboundedSender<ControlMessage>,
    notify: Arc<dyn Fn(Event) + Send + Sync>,
    software: bool,
) {
    let mut decoder = match crate::decode::open(software) {
        Ok((decoder, name)) => {
            println!("Video: {name}");
            decoder
        }
        Err(err) => {
            notify(Event::Closed(format!("could not start a decoder: {err:#}")));
            return;
        }
    };
    let mut stats = Stats::new();
    for frame in frames {
        let started = Instant::now();
        match decoder.decode(&frame.data) {
            Ok(Some(picture)) => {
                stats.add(started.elapsed(), &picture);
                *latest.lock().unwrap() = Some(picture);
                notify(Event::Frame);
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("could not decode frame {}: {err:#}", frame.id);
                let _ = control.send(ControlMessage::RequestKeyframe);
            }
        }
    }
}

/// Prints frame rate and decode time every few seconds.
struct Stats {
    since: Instant,
    frames: u32,
    decode: Duration,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            decode: Duration::ZERO,
        }
    }

    fn add(&mut self, decode: Duration, picture: &Frame) {
        self.frames += 1;
        self.decode += decode;
        let elapsed = self.since.elapsed();
        if elapsed >= Duration::from_secs(5) {
            println!(
                "{}x{}: {:.1} fps, decode {:.1} ms",
                picture.width,
                picture.height,
                self.frames as f64 / elapsed.as_secs_f64(),
                self.decode.as_secs_f64() * 1000.0 / self.frames as f64,
            );
            *self = Self::new();
        }
    }
}
async fn read_message(recv: &mut quinn::RecvStream) -> anyhow::Result<ControlMessage> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await?;
    let mut buf = vec![0u8; wire::decode_len(len)?];
    recv.read_exact(&mut buf).await?;
    ControlMessage::decode(&buf)
}

fn client_config(identity: &Identity) -> anyhow::Result<quinn::ClientConfig> {
    let provider = crypto_provider();
    let cert = rustls::pki_types::CertificateDer::from(identity.cert_der.clone());
    let key = rustls::pki_types::PrivatePkcs8KeyDer::from(identity.key_der.clone());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
        .with_client_auth_cert(vec![cert], key.into())?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    let crypto = quinn::crypto::rustls::QuicClientConfig::try_from(tls)?;

    let mut transport = quinn::TransportConfig::default();
    // Keyframes are big; see the host's send buffer.
    transport.datagram_receive_buffer_size(Some(16 * 1024 * 1024));
    // A still screen sends nothing; keep the connection from timing out.
    transport.keep_alive_interval(Some(Duration::from_secs(5)));
    let mut config = quinn::ClientConfig::new(Arc::new(crypto));
    config.transport_config(Arc::new(transport));
    Ok(config)
}

/// See the host's `crypto_provider` for why this is ring.
#[allow(deprecated)]
fn crypto_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Accepts the host's self-signed certificate at the TLS level and checks
/// its signature. Whether the host is trusted is decided after the
/// handshake, from its fingerprint: see [`connect`].
#[derive(Debug)]
struct AcceptAnyCert(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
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
