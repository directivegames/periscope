//! The connection to the host: the handshake, the video datagrams and the
//! control stream.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, bail};
use periscope_core::identity::{Fingerprint, Identity};
use periscope_core::keys;
use periscope_core::pairing::{self, Pairing, Role};
use periscope_core::stats::{self, Totals, ViewerStats};
use periscope_core::trust::TrustStore;
use periscope_core::video::{EncodedFrame, Reassembler};
use periscope_core::wire::{self, ControlMessage, CursorImage, HostStats, InputEvent, ScreenInfo};
use periscope_core::{ALPN, PROTOCOL_VERSION};
use tokio::sync::mpsc;

use crate::zero_copy::Target;

/// A decoded frame, ready to draw.
pub type Frame = crate::decode::Picture;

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

/// What goes to the task that writes the control stream.
enum Outgoing {
    Message(ControlMessage),
    /// Finish the stream once what came before is written, wait a moment
    /// for the host to have it all, then say so.
    Finish(tokio::sync::oneshot::Sender<()>),
}

/// How long the window's size must stay the same before the host hears it.
const RESIZE_QUIET: Duration = Duration::from_millis(300);

/// Starts a task that tells the host the window's size once it settles.
fn send_window_size(control: Control) -> tokio::sync::watch::Sender<(u32, u32)> {
    let (tx, mut rx) = tokio::sync::watch::channel((0, 0));
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            loop {
                match tokio::time::timeout(RESIZE_QUIET, rx.changed()).await {
                    Ok(Ok(())) => continue,
                    Ok(Err(_)) => return,
                    Err(_) => break,
                }
            }
            let (width, height) = *rx.borrow_and_update();
            control.send(ControlMessage::WindowSize { width, height });
        }
    });
    tx
}

/// Queues control messages for the host.
#[derive(Clone)]
struct Control(mpsc::UnboundedSender<Outgoing>);

impl Control {
    fn send(&self, message: ControlMessage) {
        let _ = self.0.send(Outgoing::Message(message));
    }
}

/// Sends input to the host, and closes the connection.
#[derive(Clone)]
pub struct Stream {
    control: Control,
    /// The window's size, for the host to fit the video to; `None` for a
    /// host too old to take it.
    window: Option<tokio::sync::watch::Sender<(u32, u32)>>,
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
        self.control.send(ControlMessage::Input(event));
    }

    /// Asks the host to press Ctrl+Alt+Del, which it cannot get as keys.
    pub fn send_ctrl_alt_del(&self) {
        self.control.send(ControlMessage::SecureAttention);
    }

    /// Asks the host to send a whole picture again, even if the screen has
    /// not changed.
    pub fn request_keyframe(&self) {
        self.control.send(ControlMessage::RequestKeyframe);
    }

    /// Tells the host the window's size in pixels, so it sends video no
    /// larger than that. Sent once the size stops changing for a moment,
    /// as each new size makes the host start a new encoder.
    pub fn window_size(&self, width: u32, height: u32) {
        if let Some(window) = &self.window
            && width > 0
            && height > 0
        {
            window.send_replace((width, height));
        }
    }

    /// Asks the host for another of its screens. The host answers with
    /// [`Event::ScreenChanged`].
    pub fn select_screen(&self, index: usize) {
        self.control.send(ControlMessage::SelectScreen {
            index: index as u32,
        });
    }

    /// Closes the connection and waits a moment for the host to hear it,
    /// so it does not wait for a timeout. Call before the program exits.
    /// Input sent before, such as keys let go, reaches the host first.
    pub async fn close(&self) {
        let (done, finished) = tokio::sync::oneshot::channel();
        if self.control.0.send(Outgoing::Finish(done)).is_ok() {
            let _ = tokio::time::timeout(FINISH_WAIT * 2, finished).await;
        }
        self.conn.close(0u32.into(), b"bye");
        drain(&self.endpoint).await;
    }
}

/// How long closing waits for the host to have the last control messages.
const FINISH_WAIT: Duration = Duration::from_millis(300);

async fn drain(endpoint: &quinn::Endpoint) {
    let _ = tokio::time::timeout(Duration::from_secs(1), endpoint.wait_idle()).await;
}

/// Who the viewer is and who it trusts, for [`connect`].
pub struct Trust<'a> {
    pub identity: &'a Identity,
    pub hosts: &'a mut TrustStore,
    /// This machine's name, which the host shows and keeps.
    pub name: &'a str,
    /// The host's fingerprint, when the caller knows which host it means.
    /// A host with another certificate is refused before anything is sent.
    pub expected: Option<Fingerprint>,
}

/// How long to wait for a host to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);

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
    check_expected(host, trust.expected, host_name)?;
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
            say!("{host_name} has forgotten this viewer, so the two must pair again.");
        } else {
            say!(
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
        say!("Paired with {host_name}. Next time no code is needed.");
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

/// Refuses a host whose fingerprint is not the one the caller expects, as
/// when another machine now answers at a paired host's address.
fn check_expected(
    host: Fingerprint,
    expected: Option<Fingerprint>,
    host_name: &str,
) -> anyhow::Result<()> {
    match expected {
        Some(expected) if expected != host => bail!(
            "the computer that answered is not the {host_name} this viewer paired with: its fingerprint is {}, not {}. If {host_name} was set up again, forget it and pair again.",
            host.short(),
            expected.short()
        ),
        _ => Ok(()),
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
        let (control_tx, mut control_rx) = mpsc::unbounded_channel::<Outgoing>();
        let control = Control(control_tx);
        let swap_keys = keys::swaps_control_and_command(keys::this_os(), &self.host_os);
        let window = wire::version_at_least(&self.host_version, wire::WINDOW_SIZE_SINCE)
            .then(|| send_window_size(control.clone()));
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
            while let Some(outgoing) = control_rx.recv().await {
                match outgoing {
                    Outgoing::Message(message) => {
                        if send.write_all(&message.encode()).await.is_err() {
                            break;
                        }
                    }
                    Outgoing::Finish(done) => {
                        if send.finish().is_ok() {
                            let _ = tokio::time::timeout(FINISH_WAIT, send.stopped()).await;
                        }
                        let _ = done.send(());
                        break;
                    }
                }
            }
        });

        if options.ctrl_alt_del {
            control.send(ControlMessage::SecureAttention);
        }

        let clipboard = options.clipboard.then(|| {
            let control = control.clone();
            periscope_clipboard::Sharing::start(
                conn.clone(),
                clipboard_folder(),
                true,
                move |text| control.send(ControlMessage::Clipboard { text }),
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
                    let message = match read_control(&mut recv).await {
                        Ok(Ok(message)) => message,
                        // The stream is still in step: skip the message.
                        Ok(Err(err)) => {
                            warn!("could not read a control message from the host: {err:#}");
                            continue;
                        }
                        Err(Gone::BadLength(err)) => {
                            break format!("the host sent a bad control message: {err:#}");
                        }
                        Err(Gone::Closed) => match conn.closed().await {
                            quinn::ConnectionError::LocallyClosed => return,
                            // The host's own words, such as why it ended.
                            quinn::ConnectionError::ApplicationClosed(close)
                                if !close.reason.is_empty() =>
                            {
                                break String::from_utf8_lossy(&close.reason).into_owned();
                            }
                            err => break err.to_string(),
                        },
                    };
                    match message {
                        ControlMessage::CursorShape(image) => {
                            notify(Event::CursorShape(Arc::new(image)))
                        }
                        ControlMessage::CursorPosition { x, y, visible } => {
                            notify(Event::CursorPosition { x, y, visible })
                        }
                        ControlMessage::ScreenChanged { index, first_frame } => {
                            latest.new_screen(first_frame);
                            notify(Event::ScreenChanged(index as usize))
                        }
                        ControlMessage::Clipboard { text } => {
                            if let Some(clipboard) = &clipboard {
                                clipboard.text_from_peer(text);
                            }
                        }
                        ControlMessage::HostStats(host) => {
                            collected.lock().unwrap().host = Some(host);
                        }
                        ControlMessage::Rejected { reason } => break reason,
                        other => warn!("ignored an unexpected message from the host: {other:?}"),
                    }
                };
                notify(Event::Closed(reason));
            });
        }

        // Video: datagrams to frames on this task, decoding on a thread.
        // The queue between them is short: a decoder that falls behind
        // loses frames and catches up at a keyframe, rather than lagging.
        let (frames_tx, frames_rx) = std::sync::mpsc::sync_channel::<EncodedFrame>(FRAME_QUEUE);
        // The decode thread asks for a keyframe through here after an error,
        // with the id of the frame that failed.
        let (recover_tx, mut recover_rx) = mpsc::unbounded_channel::<u32>();
        {
            let notify = notify.clone();
            let collected = collected.clone();
            let software = options.software;
            std::thread::spawn(move || {
                decode(frames_rx, latest, recover_tx, notify, collected, software)
            });
        }
        {
            let control = control.clone();
            let collected = collected.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                let mut reassembler = Reassembler::new();
                let mut asker = KeyframeAsker::default();
                let ask = |asker: &mut KeyframeAsker| {
                    if asker.ask(Instant::now()) {
                        control.send(ControlMessage::RequestKeyframe);
                        collected.lock().unwrap().keyframes_asked += 1;
                    }
                };
                // Ask at once: the host may have sent the first keyframe
                // before this task started listening.
                ask(&mut asker);
                let mut last_datagram = Instant::now();
                // The newest keyframe given to the decoder.
                let mut last_keyframe: Option<u32> = None;
                let mut lose = Loss::from_env();
                let mut tick = tokio::time::interval(TICK);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                loop {
                    tokio::select! {
                        datagram = conn.read_datagram() => {
                            let Ok(datagram) = datagram else { break };
                            last_datagram = Instant::now();
                            collected.lock().unwrap().received += datagram.len() as u64;
                            if lose.drop_this() {
                                continue;
                            }
                            let pushed = match reassembler.push(&datagram) {
                                Ok(pushed) => pushed,
                                Err(err) => {
                                    warn!("bad video datagram: {err:#}");
                                    continue;
                                }
                            };
                            if pushed.request_keyframe {
                                ask(&mut asker);
                            }
                            if pushed.rebuilt {
                                collected.lock().unwrap().rebuilt += 1;
                            }
                            let Some(frame) = pushed.frame else { continue };
                            let (id, keyframe) = (frame.id, frame.keyframe);
                            match frames_tx.try_send(frame) {
                                Ok(()) => {
                                    if keyframe {
                                        last_keyframe = Some(id);
                                    }
                                }
                                // The decoder is behind: start again from
                                // a keyframe rather than wait for it.
                                Err(std::sync::mpsc::TrySendError::Full(_)) => {
                                    reassembler.skip_to_keyframe();
                                    ask(&mut asker);
                                }
                                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => break,
                            }
                        }
                        failed = recover_rx.recv() => {
                            let Some(failed) = failed else { break };
                            // A keyframe after the failed frame is on its
                            // way to the decoder already, and recovers it.
                            if last_keyframe.is_none_or(|k| !is_at_or_after(k, failed.wrapping_add(1))) {
                                reassembler.skip_to_keyframe();
                                ask(&mut asker);
                            }
                        }
                        _ = tick.tick() => {
                            // A frame whose last chunk was lost, on a screen
                            // that then stayed still, would wait for ever.
                            if last_datagram.elapsed() >= SILENCE && reassembler.give_up_partial() {
                                ask(&mut asker);
                            }
                            // The keyframe asked for may be lost too.
                            if reassembler.waiting_for_keyframe() {
                                ask(&mut asker);
                            }
                        }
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
                        say!(
                            "{}{}",
                            crate::hosts_window::STATS,
                            stats.summary().join(" · ")
                        );
                    } else if now - logged.0 >= LOG_PERIOD {
                        let over = current.stats_since(&logged.1, now - logged.0, conn.rtt());
                        if over.width > 0 {
                            say!("{}", over.log_line());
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
            window,
            swap_keys,
            conn,
            endpoint,
        }
    }
}

/// How many whole frames may wait for the decoder.
const FRAME_QUEUE: usize = 3;

/// How often the video task checks for lost video when no datagram comes.
const TICK: Duration = Duration::from_millis(50);

/// After this long without a datagram, a frame still missing chunks will
/// not be completed.
const SILENCE: Duration = Duration::from_millis(150);

/// How often to ask for a keyframe at most. Until one comes, the video task
/// asks again this often.
const ASK_AGAIN: Duration = Duration::from_millis(250);

/// How often a session run from a terminal prints its stats.
const LOG_PERIOD: Duration = Duration::from_secs(5);

/// Where this session receives copied images and files: a folder of its
/// own, so sessions do not delete each other's. Folders that earlier
/// sessions left more than a day ago are removed.
fn clipboard_folder() -> PathBuf {
    let base = std::env::temp_dir().join("periscope-clipboard");
    let own = std::process::id().to_string();
    remove_stale(&base, &own, SystemTime::now());
    base.join(own)
}

/// How old another session's clipboard folder must be to be removed.
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// Removes what is in `base`, other than `own`, that was last changed more
/// than [`STALE_AFTER`] before `now`. Errors are ignored: another session
/// may be using it, and it does no harm left there.
fn remove_stale(base: &Path, own: &str, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_name() == own {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if is_stale(modified, now) {
            let path = entry.path();
            let _ = std::fs::remove_dir_all(&path).or_else(|_| std::fs::remove_file(&path));
        }
    }
}

/// Whether something last changed at `modified` is old enough to remove.
fn is_stale(modified: SystemTime, now: SystemTime) -> bool {
    now.duration_since(modified)
        .is_ok_and(|age| age > STALE_AFTER)
}

/// What the network tasks and the decode thread count for the stats.
#[derive(Default, Clone)]
struct Collected {
    decoded: Totals,
    /// Bytes of video datagrams received.
    received: u64,
    keyframes_asked: u64,
    rebuilt: u64,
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
            rebuilt: self.rebuilt,
            host: self.host.clone(),
        }
    }
}

/// Drops video datagrams on purpose, to see how the video copes with a
/// network that loses them: `PERISCOPE_LOSE_VIDEO=2` drops 2 in 100, in
/// bursts of one to four, as Wi-Fi tends to.
struct Loss {
    /// Out of 2^32, the chance that a burst starts at a datagram.
    chance: u64,
    burst: u32,
    state: u64,
}

impl Loss {
    fn from_env() -> Self {
        let percent: f64 = std::env::var("PERISCOPE_LOSE_VIDEO")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(0.0);
        if percent > 0.0 {
            warn!("Dropping {percent}% of video datagrams on purpose (PERISCOPE_LOSE_VIDEO)");
        }
        // Bursts average 2.5 datagrams.
        let chance = (percent / 100.0 / 2.5 * u32::MAX as f64).clamp(0.0, u32::MAX as f64);
        Self {
            chance: chance as u64,
            burst: 0,
            state: 0x9E37_79B9_7F4A_7C15,
        }
    }

    fn drop_this(&mut self) -> bool {
        if self.chance == 0 {
            return false;
        }
        if self.burst > 0 {
            self.burst -= 1;
            return true;
        }
        // xorshift: plenty for a test, and no dependency.
        self.state ^= self.state << 13;
        self.state ^= self.state >> 7;
        self.state ^= self.state << 17;
        if (self.state & 0xFFFF_FFFF) < self.chance {
            self.burst = (self.state >> 32) as u32 % 4;
            return true;
        }
        false
    }
}

/// Decides when to ask for keyframes: not more than a few times a second,
/// since a keyframe takes a while to arrive and every loss until then
/// would ask again.
#[derive(Default)]
struct KeyframeAsker {
    last: Option<Instant>,
}

impl KeyframeAsker {
    /// Returns whether to ask now.
    fn ask(&mut self, now: Instant) -> bool {
        if self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < ASK_AGAIN)
        {
            return false;
        }
        self.last = Some(now);
        true
    }
}

/// How the decode thread gets over errors.
///
/// After an error it skips frames until a keyframe, since frames that
/// refer to a broken one decode as garbage. A decoder that keeps failing,
/// such as one whose GPU device was lost, is opened again, and in the end
/// replaced by the software decoder.
#[derive(Debug, Default)]
struct Recovery {
    /// Skipping frames until a keyframe.
    skipping: bool,
    /// Errors since the last picture.
    failures: u32,
    /// Times the decoder was opened again since the last picture.
    reopened: u32,
}

/// What to do after a decoder error.
#[derive(Debug, PartialEq, Eq)]
enum AfterError {
    /// Ask for a keyframe and skip to it.
    Skip,
    /// Also open the decoder again, in software if `software`.
    Reopen { software: bool },
}

/// Errors in a row before the decoder is opened again.
const REOPEN_AFTER: u32 = 3;

/// Times the GPU decoder is opened again before software takes over.
const GPU_REOPENS: u32 = 1;

impl Recovery {
    /// Whether to decode this frame.
    fn wants(&mut self, keyframe: bool) -> bool {
        if keyframe {
            self.skipping = false;
        }
        !self.skipping
    }

    /// A picture came out: the decoder works.
    fn decoded(&mut self) {
        self.failures = 0;
        self.reopened = 0;
    }

    /// The decoder failed on a frame.
    fn failed(&mut self, software: bool) -> AfterError {
        self.skipping = true;
        self.failures += 1;
        if self.failures < REOPEN_AFTER {
            return AfterError::Skip;
        }
        self.failures = 0;
        self.reopened += 1;
        AfterError::Reopen {
            software: software || self.reopened > GPU_REOPENS,
        }
    }
}

fn decode(
    frames: std::sync::mpsc::Receiver<EncodedFrame>,
    latest: Arc<Latest>,
    recover: mpsc::UnboundedSender<u32>,
    notify: Arc<dyn Fn(Event) + Send + Sync>,
    collected: Arc<Mutex<Collected>>,
    mut software: bool,
) {
    let open = |software: bool| match crate::decode::open(software, latest.target()) {
        Ok((decoder, name)) => {
            say!("Video: {name}");
            collected.lock().unwrap().decoder = name;
            Some(decoder)
        }
        Err(err) => {
            notify(Event::Closed(format!("could not start a decoder: {err:#}")));
            None
        }
    };
    let Some(mut decoder) = open(software) else {
        return;
    };
    let mut recovery = Recovery::default();
    for frame in frames {
        if !recovery.wants(frame.keyframe) {
            continue;
        }
        let started = Instant::now();
        match decoder.decode(&frame.data) {
            Ok(Some(picture)) => {
                recovery.decoded();
                {
                    let mut collected = collected.lock().unwrap();
                    collected.decoded.add(frame.data.len(), started.elapsed());
                    collected.size = picture.size();
                }
                if latest.put(frame.id, picture) {
                    notify(Event::Frame);
                }
            }
            Ok(None) => {}
            Err(err) => {
                warn!("could not decode frame {}: {err:#}", frame.id);
                if let AfterError::Reopen { software: soft } = recovery.failed(software) {
                    warn!("The decoder keeps failing, so it starts again.");
                    // Let go of the old one first: it may hold the GPU.
                    drop(decoder);
                    software = soft;
                    match open(software) {
                        Some(new) => decoder = new,
                        None => return,
                    }
                }
                let _ = recover.send(frame.id);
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
    /// Where the window says it can take pictures that stay on the GPU.
    target: Arc<Target>,
}

#[derive(Default)]
struct LatestInner {
    picture: Option<(u32, Frame)>,
    /// Frames before this id show a screen the host no longer sends.
    first_frame: u32,
}

impl Latest {
    /// Where the window publishes its GPU, for the decoder.
    pub fn target(&self) -> Arc<Target> {
        self.target.clone()
    }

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

/// Why no more control messages can be read.
enum Gone {
    /// The stream or the connection ended.
    Closed,
    /// A message length out of range: the stream is out of step.
    BadLength(anyhow::Error),
}

/// Reads one control message in a session. The outer error means no more
/// can be read. The inner one is a message that could not be decoded, such
/// as one from a newer version; the next one can still be read.
async fn read_control(
    recv: &mut quinn::RecvStream,
) -> Result<anyhow::Result<ControlMessage>, Gone> {
    let mut len = [0u8; 4];
    recv.read_exact(&mut len).await.map_err(|_| Gone::Closed)?;
    let len = wire::decode_len(len).map_err(Gone::BadLength)?;
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await.map_err(|_| Gone::Closed)?;
    Ok(ControlMessage::decode(&buf))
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
        Frame::Memory(periscope_core::yuv::Nv12::from_i420(
            2,
            2,
            (&[0; 4], &[128], &[128]),
            (2, 1, 1),
        ))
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

    #[test]
    fn keyframes_are_asked_for_at_most_every_250_ms() {
        let start = Instant::now();
        let mut asker = KeyframeAsker::default();
        assert!(asker.ask(start));
        assert!(!asker.ask(start + Duration::from_millis(100)));
        assert!(!asker.ask(start + Duration::from_millis(249)));
        assert!(asker.ask(start + Duration::from_millis(250)));
        assert!(!asker.ask(start + Duration::from_millis(300)));
        assert!(asker.ask(start + Duration::from_millis(500)));
    }

    #[test]
    fn after_a_decoder_error_frames_are_skipped_until_a_keyframe() {
        let mut recovery = Recovery::default();
        assert!(recovery.wants(false));
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert!(!recovery.wants(false));
        assert!(recovery.wants(true));
        assert!(recovery.wants(false));
    }

    #[test]
    fn a_decoder_that_keeps_failing_is_opened_again_then_replaced_by_software() {
        let mut recovery = Recovery::default();
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(
            recovery.failed(false),
            AfterError::Reopen { software: false }
        );
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(
            recovery.failed(false),
            AfterError::Reopen { software: true }
        );
    }

    #[test]
    fn a_picture_resets_the_count_of_decoder_errors() {
        let mut recovery = Recovery::default();
        recovery.failed(false);
        recovery.failed(false);
        recovery.wants(true);
        recovery.decoded();
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(recovery.failed(false), AfterError::Skip);
        assert_eq!(
            recovery.failed(false),
            AfterError::Reopen { software: false }
        );
    }

    #[test]
    fn clipboard_folders_older_than_a_day_are_stale() {
        let now = SystemTime::now();
        let hour = Duration::from_secs(60 * 60);
        assert!(!is_stale(now - hour, now));
        assert!(!is_stale(now - 23 * hour, now));
        assert!(is_stale(now - 25 * hour, now));
        // A clock that went back is not a reason to delete.
        assert!(!is_stale(now + hour, now));
    }

    #[test]
    fn another_host_than_the_one_expected_is_refused() {
        let paired = Fingerprint([1; 32]);
        let other = Fingerprint([2; 32]);
        assert!(check_expected(paired, Some(paired), "office").is_ok());
        assert!(check_expected(other, None, "office").is_ok());
        let err = check_expected(other, Some(paired), "office").unwrap_err();
        assert!(format!("{err:#}").contains("not the office this viewer paired with"));
    }
}
