//! The connection to the host: the handshake, the video datagrams and the
//! control stream.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use periscope_core::identity::{Fingerprint, Identity};
use periscope_core::keys;
use periscope_core::pairing::{self, Pairing, Role};
use periscope_core::stats::{self, Totals, ViewerStats};
use periscope_core::trust::TrustStore;
use periscope_core::video::{EncodedFrame, Reassembler};
use periscope_core::wire::{self, ControlMessage, CursorImage, HostStats, InputEvent, ScreenInfo};
use periscope_core::yuv::Nv12;
use periscope_core::{ALPN, PROTOCOL_VERSION};
use tokio::sync::mpsc;

/// A decoded frame, ready to draw.
pub type Frame = Nv12;

/// What the network side tells the window.
#[derive(Debug)]
pub enum Event {
    /// A new frame is in [`Session::latest`].
    Frame,
    /// The host's pointer looks like this from now on.
    CursorShape(Arc<CursorImage>),
    /// Where the host's pointer is, as a fraction of the screen shown.
    CursorPosition { x: f32, y: f32, visible: bool },
    /// The host now sends this screen, an index into [`Session::screens`].
    ScreenChanged(usize),
    /// How the video is doing, about once a second.
    Stats(Arc<ViewerStats>),
    /// The connection ended.
    Closed(String),
}

/// What [`Session::start`] should do besides showing video.
#[derive(Clone, Copy)]
pub struct StartOptions {
    /// Decode on the CPU even where the GPU could.
    pub software: bool,
    /// Share the clipboard with the host: text, images and files.
    pub clipboard: bool,
    /// Ask the host for Ctrl+Alt+Del once connected.
    pub ctrl_alt_del: bool,
    /// Print the stats every second, for the list to show, rather than
    /// every few seconds.
    pub stats_every_second: bool,
}

/// A connection that has passed the handshake.
pub struct Session {
    /// The host's screens, and the one it sends first.
    pub screens: Vec<ScreenInfo>,
    pub current: usize,
    /// The host's certificate fingerprint.
    pub host: Fingerprint,
    /// The host's Periscope version, and its system (`windows`, `macos`).
    pub host_version: String,
    pub host_os: String,
    /// The newest decoded frame. The window takes it; frames it never took
    /// are simply replaced, so a slow window never falls behind.
    pub latest: Arc<Latest>,
    conn: quinn::Connection,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    endpoint: quinn::Endpoint,
}

/// Sends input to the host, and closes the connection.
#[derive(Clone)]
pub struct Stream {
    control: mpsc::UnboundedSender<ControlMessage>,
    /// Swap Control and Command, between a Mac and another system.
    swap_keys: bool,
    conn: quinn::Connection,
    endpoint: quinn::Endpoint,
}

impl Stream {
    pub fn send_input(&self, event: InputEvent) {
        let event = match event {
            InputEvent::Key { usage, pressed } if self.swap_keys => InputEvent::Key {
                usage: keys::swap_control_and_command(usage),
                pressed,
            },
            other => other,
        };
        let _ = self.control.send(ControlMessage::Input(event));
    }

    /// Asks the host to press Ctrl+Alt+Del, which it cannot get as keys.
    pub fn send_ctrl_alt_del(&self) {
        let _ = self.control.send(ControlMessage::SecureAttention);
    }

    /// Asks the host to send a whole picture again, even if the screen has
    /// not changed.
    pub fn request_keyframe(&self) {
        let _ = self.control.send(ControlMessage::RequestKeyframe);
    }

    /// Asks the host for another of its screens. The host answers with
    /// [`Event::ScreenChanged`].
    pub fn select_screen(&self, index: usize) {
        let _ = self.control.send(ControlMessage::SelectScreen {
            index: index as u32,
        });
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
/// How long to wait for a host to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

/// `ask_code` is called for the code the host shows, and the two pair.
pub async fn connect(
    addr: SocketAddr,
    host_name: &str,
    trust: Trust<'_>,
    ask_code: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<Session> {
    let mut endpoint = quinn::Endpoint::client(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))?;
    endpoint.set_default_client_config(client_config(trust.identity)?);
    // QUIC on its own waits 30 seconds for an answer; a host on the LAN
    // answers at once.
    let connecting = endpoint.connect(addr, "periscope")?;
    let conn = match tokio::time::timeout(CONNECT_TIMEOUT, connecting).await {
        Ok(conn) => conn.with_context(|| format!("could not connect to {addr}"))?,
        Err(_) => bail!(
            "could not connect to {addr}: no answer. Is periscope-host running there, and does its firewall allow UDP port {}?",
            addr.port()
        ),
    };

    match handshake(&conn, host_name, trust, ask_code).await {
        Ok((welcome, send, recv)) => Ok(Session {
            screens: welcome.screens,
            current: welcome.current,
            host: peer_fingerprint(&conn)?,
            host_version: welcome.app_version,
            host_os: welcome.os,
            latest: Arc::new(Latest::default()),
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

/// What the host's `Welcome` said.
struct Welcome {
    screens: Vec<ScreenInfo>,
    current: usize,
    app_version: String,
    os: String,
}

/// From `Hello` to `Welcome`, pairing on the way if needed. Returns what the
/// host said, and the control stream.
async fn handshake(
    conn: &quinn::Connection,
    host_name: &str,
    trust: Trust<'_>,
    ask_code: impl FnOnce() -> anyhow::Result<String>,
) -> anyhow::Result<(Welcome, quinn::SendStream, quinn::RecvStream)> {
    let host = peer_fingerprint(conn)?;
    let paired = trust.hosts.get(host).is_some();
    let (mut send, mut recv) = conn.open_bi().await?;
    send.write_all(
        &ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            name: trust.name.to_string(),
            pair: !paired,
            app_version: env!("CARGO_PKG_VERSION").into(),
        }
        .encode(),
    )
    .await?;

    let mut answer = read_message(&mut recv)
        .await
        .context("the host did not answer")?;
    // Before anything else: a refusal says why, such as a version to update.
    if let ControlMessage::Rejected { reason } = &answer {
        bail!("the host refused: {reason}");
    }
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
        ControlMessage::Welcome {
            screens,
            current,
            app_version,
            os,
        } => Ok((
            Welcome {
                screens,
                current: current as usize,
                app_version,
                os,
            },
            send,
            recv,
        )),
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
    /// other threads for every [`Event`]. Must run inside the tokio runtime.
    pub fn start(
        self,
        options: StartOptions,
        notify: impl Fn(Event) + Send + Sync + 'static,
    ) -> Stream {
        let notify = Arc::new(notify);
        let collected = Arc::new(Mutex::new(Collected::default()));
        let (control, mut control_rx) = mpsc::unbounded_channel::<ControlMessage>();
        let swap_keys = keys::swaps_control_and_command(keys::this_os(), &self.host_os);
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

        if options.ctrl_alt_del {
            let _ = control.send(ControlMessage::SecureAttention);
        }

        let clipboard = options.clipboard.then(|| {
            let control = control.clone();
            periscope_clipboard::Sharing::start(
                conn.clone(),
                std::env::temp_dir().join("periscope-clipboard"),
                true,
                move |text| {
                    let _ = control.send(ControlMessage::Clipboard { text });
                },
            )
        });

        // Control messages in, until the host goes away.
        {
            let notify = notify.clone();
            let conn = conn.clone();
            let latest = latest.clone();
            let collected = collected.clone();
            tokio::spawn(async move {
                let reason = loop {
                    match read_message(&mut recv).await {
                        Ok(ControlMessage::CursorShape(image)) => {
                            notify(Event::CursorShape(Arc::new(image)))
                        }
                        Ok(ControlMessage::CursorPosition { x, y, visible }) => {
                            notify(Event::CursorPosition { x, y, visible })
                        }
                        Ok(ControlMessage::ScreenChanged { index, first_frame }) => {
                            latest.new_screen(first_frame);
                            notify(Event::ScreenChanged(index as usize))
                        }
                        Ok(ControlMessage::Clipboard { text }) => {
                            if let Some(clipboard) = &clipboard {
                                clipboard.text_from_peer(text);
                            }
                        }
                        Ok(ControlMessage::HostStats(host)) => {
                            collected.lock().unwrap().host = Some(host);
                        }
                        Ok(message) => break format!("unexpected message {message:?}"),
                        Err(_) => match conn.closed().await {
                            quinn::ConnectionError::LocallyClosed => return,
                            // The host's own words, such as why it ended.
                            quinn::ConnectionError::ApplicationClosed(close)
                                if !close.reason.is_empty() =>
                            {
                                break String::from_utf8_lossy(&close.reason).into_owned();
                            }
                            err => break err.to_string(),
                        },
                    }
                };
                notify(Event::Closed(reason));
            });
        }

        // Video: datagrams to frames on this task, decoding on a thread.
        let (frames_tx, frames_rx) = std::sync::mpsc::channel::<EncodedFrame>();
        {
            let control = control.clone();
            let notify = notify.clone();
            let collected = collected.clone();
            let software = options.software;
            std::thread::spawn(move || {
                decode(frames_rx, latest, control, notify, collected, software)
            });
        }
        {
            let control = control.clone();
            let collected = collected.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                let mut reassembler = Reassembler::new();
                let mut asked = KeyframeAsker::default();
                // Ask at once: the host may have sent the first keyframe
                // before this task started listening.
                asked.ask(&control);
                while let Ok(datagram) = conn.read_datagram().await {
                    collected.lock().unwrap().received += datagram.len() as u64;
                    let pushed = match reassembler.push(&datagram) {
                        Ok(pushed) => pushed,
                        Err(err) => {
                            eprintln!("bad video datagram: {err:#}");
                            continue;
                        }
                    };
                    if pushed.request_keyframe && asked.ask(&control) {
                        collected.lock().unwrap().keyframes_asked += 1;
                    }
                    if let Some(frame) = pushed.frame
                        && frames_tx.send(frame).is_err()
                    {
                        break;
                    }
                }
            });
        }

        // Stats, once a second until the connection ends.
        {
            let conn = conn.clone();
            let every_second = options.stats_every_second;
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(stats::PERIOD);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                // The first tick comes at once, with nothing to show.
                tick.tick().await;
                let start = (Instant::now(), Collected::default());
                let mut last = start.clone();
                // A terminal gets a line every few seconds, over those
                // seconds, so a slow screen does not read as zero.
                let mut logged = start;
                loop {
                    tokio::select! {
                        _ = tick.tick() => {}
                        _ = conn.closed() => break,
                    }
                    let now = Instant::now();
                    let current = collected.lock().unwrap().clone();
                    let stats = current.stats_since(&last.1, now - last.0, conn.rtt());
                    if every_second {
                        println!(
                            "{}{}",
                            crate::hosts_window::STATS,
                            stats.summary().join(" · ")
                        );
                    } else if now - logged.0 >= LOG_PERIOD {
                        let over = current.stats_since(&logged.1, now - logged.0, conn.rtt());
                        if over.width > 0 {
                            println!("{}", over.log_line());
                        }
                        logged = (now, current.clone());
                    }
                    last = (now, current);
                    notify(Event::Stats(Arc::new(stats)));
                }
            });
        }

        Stream {
            control,
            swap_keys,
            conn,
            endpoint,
        }
    }
}

/// How often a session run from a terminal prints its stats.
const LOG_PERIOD: Duration = Duration::from_secs(5);

/// What the network tasks and the decode thread count for the stats.
#[derive(Default, Clone)]
struct Collected {
    decoded: Totals,
    /// Bytes of video datagrams received.
    received: u64,
    keyframes_asked: u64,
    decoder: String,
    size: (u32, u32),
    host: Option<HostStats>,
}

impl Collected {
    /// The stats from `earlier` to now, `elapsed` later.
    fn stats_since(
        &self,
        earlier: &Collected,
        elapsed: Duration,
        round_trip: Duration,
    ) -> ViewerStats {
        let decoded = self.decoded.rates_since(&earlier.decoded, elapsed);
        let received = Totals {
            bytes: self.received,
            ..Totals::default()
        }
        .rates_since(
            &Totals {
                bytes: earlier.received,
                ..Totals::default()
            },
            elapsed,
        );
        ViewerStats {
            width: self.size.0,
            height: self.size.1,
            decoder: self.decoder.clone(),
            fps: decoded.fps,
            decode: decoded.busy_per_frame,
            received_bits_per_second: received.bits_per_second,
            round_trip,
            keyframes_asked: self.keyframes_asked,
            host: self.host.clone(),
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
    /// Returns whether it asked.
    fn ask(&mut self, control: &mpsc::UnboundedSender<ControlMessage>) -> bool {
        if self
            .last
            .is_some_and(|last| last.elapsed() <= Duration::from_millis(250))
        {
            return false;
        }
        self.last = Some(Instant::now());
        let _ = control.send(ControlMessage::RequestKeyframe);
        true
    }
}

fn decode(
    frames: std::sync::mpsc::Receiver<EncodedFrame>,
    latest: Arc<Latest>,
    control: mpsc::UnboundedSender<ControlMessage>,
    notify: Arc<dyn Fn(Event) + Send + Sync>,
    collected: Arc<Mutex<Collected>>,
    software: bool,
) {
    let mut decoder = match crate::decode::open(software) {
        Ok((decoder, name)) => {
            println!("Video: {name}");
            collected.lock().unwrap().decoder = name.to_string();
            decoder
        }
        Err(err) => {
            notify(Event::Closed(format!("could not start a decoder: {err:#}")));
            return;
        }
    };
    for frame in frames {
        let started = Instant::now();
        match decoder.decode(&frame.data) {
            Ok(Some(picture)) => {
                {
                    let mut collected = collected.lock().unwrap();
                    collected.decoded.add(frame.data.len(), started.elapsed());
                    collected.size = (picture.width, picture.height);
                }
                if latest.put(frame.id, picture) {
                    notify(Event::Frame);
                }
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("could not decode frame {}: {err:#}", frame.id);
                let _ = control.send(ControlMessage::RequestKeyframe);
                collected.lock().unwrap().keyframes_asked += 1;
            }
        }
    }
}

/// The newest decoded picture, passed from the decode thread to whoever
/// shows it.
///
/// After the host switches screens, pictures of the old screen may still
/// come out of the decoder; they are dropped here.
#[derive(Default)]
pub struct Latest {
    inner: Mutex<LatestInner>,
}

#[derive(Default)]
struct LatestInner {
    picture: Option<(u32, Frame)>,
    /// Frames before this id show a screen the host no longer sends.
    first_frame: u32,
}

impl Latest {
    /// Takes the newest picture, if there is one not taken yet.
    pub fn take(&self) -> Option<Frame> {
        self.inner.lock().unwrap().picture.take().map(|(_, p)| p)
    }

    /// Keeps the picture decoded from frame `id`. Returns false if it shows
    /// an old screen and was dropped.
    fn put(&self, id: u32, picture: Frame) -> bool {
        let mut inner = self.inner.lock().unwrap();
        if !is_at_or_after(id, inner.first_frame) {
            return false;
        }
        inner.picture = Some((id, picture));
        true
    }

    /// From now on, drops pictures from frames before `first_frame`.
    fn new_screen(&self, first_frame: u32) {
        let mut inner = self.inner.lock().unwrap();
        inner.first_frame = first_frame;
        if inner
            .picture
            .as_ref()
            .is_some_and(|(id, _)| !is_at_or_after(*id, first_frame))
        {
            inner.picture = None;
        }
    }
}

/// Whether frame `id` comes at or after `first`, allowing for ids that
/// wrap around.
fn is_at_or_after(id: u32, first: u32) -> bool {
    (id.wrapping_sub(first) as i32) >= 0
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

#[cfg(test)]
mod tests {
    use super::*;

    fn picture() -> Frame {
        Frame::from_i420(2, 2, (&[0; 4], &[128], &[128]), (2, 1, 1))
    }

    #[test]
    fn pictures_of_an_old_screen_are_dropped_after_a_switch() {
        let latest = Latest::default();
        assert!(latest.put(5, picture()));
        // The host switched at frame 8: the waiting picture is old.
        latest.new_screen(8);
        assert!(latest.take().is_none());
        assert!(!latest.put(7, picture()));
        assert!(latest.put(8, picture()));
        assert!(latest.take().is_some());
    }

    #[test]
    fn a_new_screen_picture_decoded_before_the_switch_message_is_kept() {
        let latest = Latest::default();
        assert!(latest.put(9, picture()));
        latest.new_screen(8);
        assert!(latest.take().is_some());
    }

    #[test]
    fn frame_ids_compare_across_wrapping() {
        assert!(is_at_or_after(2, u32::MAX - 1));
        assert!(!is_at_or_after(u32::MAX - 1, 2));
        assert!(is_at_or_after(8, 8));
    }
}
