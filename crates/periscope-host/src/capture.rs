//! Captures a screen, encodes it and sends it to the viewer.
//!
//! Two ways to get encoded frames, behind [`Source`]:
//!
//! - `gpu`: the frame stays on the GPU from capture to a hardware H.264
//!   encoder. Fast enough for a 4K screen at full size. On Windows through
//!   DXGI and Media Foundation, on macOS through ScreenCaptureKit and
//!   VideoToolbox.
//! - Everywhere, `software`: the frame is copied to the CPU and OpenH264
//!   encodes it. The fallback.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Context;
use periscope_core::stats::{self, Rates, Totals};
use periscope_core::video::{EncodedFrame, PARITY_GROUP, packetize, packetize_with_parity};
use periscope_core::wire::{ControlMessage, HostStats};

use crate::outbox::Outbox;
use crate::screens::Screen;

/// What the host sent over the last second, and the frame size, for the
/// session file. `None` until the first second is up.
pub type Sent = Arc<Mutex<Option<(Rates, (u32, u32))>>>;

/// What a session's video thread shares with the session.
#[derive(Clone)]
pub struct Link {
    pub conn: quinn::Connection,
    /// Frame ids, which keep rising when the viewer switches screens and
    /// the stream starts again.
    pub ids: Arc<AtomicU32>,
    /// `HostStats` go here about once a second.
    pub out: Outbox,
    /// The same numbers, for the session file.
    pub sent: Sent,
    /// The viewer's window size, packed by [`pack_window`].
    pub window: Arc<AtomicU64>,
    /// Send parity datagrams, for a viewer that can rebuild lost chunks.
    pub parity: bool,
}

/// One encoded frame and what it cost.
pub struct Encoded {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
    /// From having the screen image to having the H.264 bytes.
    pub took: Duration,
}

/// Where encoded frames come from.
pub trait Source: Send {
    /// Says which capture and encoder this is, for the log.
    fn describe(&self) -> String;

    /// Called when a viewer's video starts and stops.
    fn start(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&mut self) {}

    /// The viewer's window is this many pixels, or `None` if not known:
    /// encode no wider than fills it. The next frame takes the new size.
    fn fit_window(&mut self, _window: Option<(u32, u32)>) {}

    /// Waits up to `wait` for the screen to change and encodes it. If
    /// `want_keyframe` is set, encodes the latest image as a keyframe even
    /// if nothing changed, and clears it once a keyframe is made. Returns no
    /// frames when there is nothing to send. An error means the source is
    /// broken.
    fn next(&mut self, want_keyframe: &AtomicBool, wait: Duration) -> anyhow::Result<Vec<Encoded>>;
}

/// How the host should capture and encode.
#[derive(Clone, Copy)]
pub struct Settings {
    /// Encode with OpenH264 even where the GPU path works.
    pub software: bool,
    /// Shrink the screen to this width before encoding. `None` means the
    /// default: full size on the GPU path, 1920 in software.
    pub max_width: Option<u32>,
}

/// The software path's default width: OpenH264 manages about 30 fps at 1080p.
const SOFTWARE_MAX_WIDTH: u32 = 1920;

/// A screen source that lives as long as the host, not one session.
/// On Windows only one desktop duplication of a screen may exist per
/// process, so the source is opened once and reused for each viewer.
pub struct Capture {
    source: Box<dyn Source>,
}

impl Capture {
    /// Opens a screen, on the GPU path if it works here. On macOS this is
    /// when the system asks for Screen Recording permission.
    pub fn open(settings: Settings, screen: &Screen) -> anyhow::Result<Self> {
        let name = &screen.info.name;
        #[cfg(any(windows, target_os = "macos"))]
        if !settings.software {
            match crate::gpu::GpuSource::open(name, settings.max_width) {
                Ok(source) => return Ok(Self::with(Box::new(source))),
                Err(err) => {
                    println!("The GPU path does not work here, so encoding in software: {err:#}")
                }
            }
        }
        let max_width = settings.max_width.unwrap_or(SOFTWARE_MAX_WIDTH);
        let source = crate::software::SoftwareSource::open(name, max_width)?;
        Ok(Self::with(Box::new(source)))
    }

    fn with(source: Box<dyn Source>) -> Self {
        println!("Video: {}", source.describe());
        Self { source }
    }

    /// Captures, encodes and sends until `stop` is set or the connection
    /// closes. Runs on its own thread: it blocks. An error means the
    /// capture is broken and must be opened again.
    pub fn stream(
        &mut self,
        link: &Link,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        self.source.start()?;
        let result = self.stream_started(link, want_keyframe, stop);
        self.source.stop();
        result
    }

    fn stream_started(
        &mut self,
        link: &Link,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        let Link {
            conn,
            ids,
            out,
            sent,
            window,
            parity,
        } = link;
        let mut stats = Stats::new(self.source.describe());
        let mut room = Room::default();
        // Not a packed size, so the first look applies the window's.
        let mut fitted = u64::MAX;

        while !stop.load(Ordering::Relaxed) {
            let now = window.load(Ordering::Relaxed);
            if now != fitted {
                fitted = now;
                self.source.fit_window(unpack_window(now));
                // A still screen sends nothing: send it at the new size now.
                want_keyframe.store(true, Ordering::Relaxed);
            }
            // The desktop sends no frames while nothing changes, so wake now
            // and then to answer keyframe requests and to see `stop`.
            let frames = self
                .source
                .next(want_keyframe, Duration::from_millis(100))?;
            for frame in frames {
                // The id is taken only for a frame that is sent, so a
                // skipped frame leaves no gap for the viewer to see.
                let encoded = EncodedFrame {
                    id: ids.load(Ordering::Relaxed),
                    keyframe: frame.keyframe,
                    data: frame.data,
                };
                let max = conn
                    .max_datagram_size()
                    .context("the viewer does not accept datagrams")?;
                let datagrams = if *parity {
                    packetize_with_parity(&encoded, max, PARITY_GROUP)?
                } else {
                    packetize(&encoded, max)?
                };
                let bytes = datagrams.iter().map(|d| d.len()).sum();
                if !room.send(encoded.keyframe, bytes, conn.datagram_send_buffer_space()) {
                    want_keyframe.store(true, Ordering::Relaxed);
                    continue;
                }
                ids.fetch_add(1, Ordering::Relaxed);
                for datagram in datagrams {
                    match conn.send_datagram(datagram.into()) {
                        Ok(()) => {}
                        Err(quinn::SendDatagramError::ConnectionLost(_)) => return Ok(()),
                        Err(err) => return Err(err.into()),
                    }
                }
                stats.add(frame.took, encoded.data.len(), frame.width, frame.height);
            }
            stats.report(out, sent);
        }
        Ok(())
    }
}

/// Starts streaming on a new thread. The thread hands the capture back when
/// it ends, or `None` if the capture broke.
pub fn spawn(
    mut capture: Capture,
    link: Link,
    want_keyframe: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Option<Capture>> {
    std::thread::spawn(move || match capture.stream(&link, &want_keyframe, &stop) {
        Ok(()) => Some(capture),
        Err(err) => {
            eprintln!("video stopped: {err:#}");
            link.conn
                .close(1u32.into(), format!("video stopped: {err:#}").as_bytes());
            None
        }
    })
}

/// The viewer's window size in one number, for an atomic: 0 means not known.
pub fn pack_window(width: u32, height: u32) -> u64 {
    if width == 0 || height == 0 {
        return 0;
    }
    (width as u64) << 32 | height as u64
}

fn unpack_window(packed: u64) -> Option<(u32, u32)> {
    (packed != 0).then_some(((packed >> 32) as u32, packed as u32))
}

/// Decides which frames to send when the network is slower than the video.
///
/// Datagrams wait in a send buffer until the network takes them. Queued
/// frames are late frames, so when a frame does not fit in what is left,
/// it is skipped. Every frame after it until a keyframe depends on it, so
/// those are skipped too, and the caller asks for a keyframe. Keyframes are
/// always sent: the stream restarts from them.
#[derive(Debug, Default)]
struct Room {
    skipping: bool,
}

impl Room {
    /// Whether to send a frame of `bytes` when the buffer has `room` left.
    fn send(&mut self, keyframe: bool, bytes: usize, room: usize) -> bool {
        if keyframe {
            self.skipping = false;
        } else if self.skipping || bytes > room {
            self.skipping = true;
        }
        !self.skipping
    }
}

/// How often the log gets a line about the video.
const LOG_PERIOD: Duration = Duration::from_secs(5);

/// Sends the viewer frame rate, encode time and bitrate every second, and
/// prints them every few seconds while frames are sent.
struct Stats {
    encoder: String,
    totals: Totals,
    size: (u32, u32),
    sent: (Instant, Totals),
    logged: (Instant, Totals),
}

impl Stats {
    fn new(encoder: String) -> Self {
        let now = Instant::now();
        Self {
            encoder,
            totals: Totals::default(),
            size: (0, 0),
            sent: (now, Totals::default()),
            logged: (now, Totals::default()),
        }
    }

    fn add(&mut self, encode: Duration, bytes: usize, width: u32, height: u32) {
        self.totals.add(bytes, encode);
        self.size = (width, height);
    }

    fn report(&mut self, out: &Outbox, sent: &Sent) {
        let now = Instant::now();
        let since_sent = now - self.sent.0;
        if since_sent >= stats::PERIOD {
            let rates = self.totals.rates_since(&self.sent.1, since_sent);
            *sent.lock().unwrap() = Some((rates, self.size));
            let _ = out.send(ControlMessage::HostStats(HostStats {
                fps: rates.fps,
                encode_ms: rates.busy_per_frame.as_secs_f32() * 1000.0,
                bits_per_second: rates.bits_per_second,
                encoder: self.encoder.clone(),
            }));
            self.sent = (now, self.totals);
        }
        let since_logged = now - self.logged.0;
        if since_logged >= LOG_PERIOD {
            // A still screen sends nothing, and needs no line.
            if self.totals.frames != self.logged.1.frames {
                let rates = self.totals.rates_since(&self.logged.1, since_logged);
                let (width, height) = self.size;
                println!(
                    "{width}x{height}: {:.1} fps, encode {}, {}",
                    rates.fps,
                    stats::milliseconds(rates.busy_per_frame),
                    stats::bitrate(rates.bits_per_second),
                );
            }
            self.logged = (now, self.totals);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_that_does_not_fit_is_skipped_until_a_keyframe() {
        let mut room = Room::default();
        assert!(room.send(false, 100, 1000));
        assert!(!room.send(false, 2000, 1000), "too big for the room left");
        assert!(!room.send(false, 100, 1000), "depends on the skipped frame");
        assert!(room.send(true, 5000, 1000), "keyframes always go");
        assert!(room.send(false, 100, 1000));
    }
}
