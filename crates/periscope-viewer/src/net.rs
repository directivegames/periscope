//! The connection to the host: the handshake, the video datagrams and the
//! control stream.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;
use periscope_core::video::{EncodedFrame, Reassembler};
use periscope_core::wire::{self, ControlMessage, InputEvent};
use periscope_core::{ALPN, PROTOCOL_VERSION};
use tokio::sync::mpsc;

/// A decoded frame, ready to draw.
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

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
    _endpoint: quinn::Endpoint,
}

/// Sends input to the host, and closes the connection.
#[derive(Clone)]
pub struct Stream {
    control: mpsc::UnboundedSender<ControlMessage>,
    conn: quinn::Connection,
}

impl Stream {
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.control.send(ControlMessage::Input(event));
    }

    pub fn close(&self) {
        self.conn.close(0u32.into(), b"bye");
    }
}

pub async fn connect(addr: SocketAddr, code: &str) -> anyhow::Result<Session> {
    let mut endpoint = quinn::Endpoint::client(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
    endpoint.set_default_client_config(client_config()?);
    let conn = endpoint
        .connect(addr, "periscope")?
        .await
        .with_context(|| format!("could not connect to {addr}"))?;

    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(
        &ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            code: code.to_string(),
        }
        .encode(),
    )
    .await?;
    match read_message(&mut recv)
        .await
        .context("the host did not answer")?
    {
        ControlMessage::Welcome { width, height } => Ok(Session {
            width,
            height,
            latest: Arc::new(Mutex::new(None)),
            conn,
            send,
            recv,
            _endpoint: endpoint,
        }),
        ControlMessage::Rejected { reason } => bail!("the host refused: {reason}"),
        other => bail!("expected Welcome, got {other:?}"),
    }
}

impl Session {
    /// Starts receiving video and sending input. `notify` is called from
    /// other threads for every [`Event`]. Must run inside the tokio runtime.
    pub fn start(self, notify: impl Fn(Event) + Send + Sync + 'static) -> Stream {
        let notify = Arc::new(notify);
        let (control, mut control_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let Session {
            latest,
            conn,
            mut send,
            mut recv,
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
            std::thread::spawn(move || decode(frames_rx, latest, control, notify));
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

        Stream { control, conn }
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
) {
    let mut decoder = match Decoder::new() {
        Ok(decoder) => decoder,
        Err(err) => {
            notify(Event::Closed(format!(
                "could not start the H.264 decoder: {err}"
            )));
            return;
        }
    };
    for frame in frames {
        match decoder.decode(&frame.data) {
            Ok(Some(yuv)) => {
                let (width, height) = yuv.dimensions();
                let mut rgba = vec![0u8; width * height * 4];
                yuv.write_rgba8(&mut rgba);
                *latest.lock().unwrap() = Some(Frame {
                    width: width as u32,
                    height: height as u32,
                    rgba,
                });
                notify(Event::Frame);
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("could not decode frame {}: {err}", frame.id);
                let _ = control.send(ControlMessage::RequestKeyframe);
            }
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

fn client_config() -> anyhow::Result<quinn::ClientConfig> {
    let provider = crypto_provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
        .with_no_client_auth();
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

/// Accepts the host's self-signed certificate without checking it. The
/// traffic is encrypted, but a man in the middle is not stopped. Step 2
/// replaces this with pairing and a pinned certificate.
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
