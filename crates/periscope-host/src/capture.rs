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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::Context;
use periscope_core::video::{EncodedFrame, packetize};

use crate::screens::Screen;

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

    /// Waits up to `wait` for the screen to change and encodes it. If
    /// `want_keyframe` is set, clears it and encodes the latest image as a
    /// keyframe even if nothing changed. Returns no frames when there is
    /// nothing to send. An error means the source is broken.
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
    /// Frame ids come from `ids`, so they keep rising when the viewer
    /// switches screens and the stream starts again.
    pub fn stream(
        &mut self,
        conn: &quinn::Connection,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
        ids: &AtomicU32,
    ) -> anyhow::Result<()> {
        self.source.start()?;
        let result = self.stream_started(conn, want_keyframe, stop, ids);
        self.source.stop();
        result
    }

    fn stream_started(
        &mut self,
        conn: &quinn::Connection,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
        ids: &AtomicU32,
    ) -> anyhow::Result<()> {
        let mut stats = Stats::new();

        while !stop.load(Ordering::Relaxed) {
            // The desktop sends no frames while nothing changes, so wake now
            // and then to answer keyframe requests and to see `stop`.
            let frames = self
                .source
                .next(want_keyframe, Duration::from_millis(100))?;
            for frame in frames {
                let encoded = EncodedFrame {
                    id: ids.fetch_add(1, Ordering::Relaxed),
                    keyframe: frame.keyframe,
                    data: frame.data,
                };
                let max = conn
                    .max_datagram_size()
                    .context("the viewer does not accept datagrams")?;
                for datagram in packetize(&encoded, max)? {
                    match conn.send_datagram(datagram.into()) {
                        Ok(()) => {}
                        Err(quinn::SendDatagramError::ConnectionLost(_)) => return Ok(()),
                        Err(err) => return Err(err.into()),
                    }
                }
                stats.add(frame.took, encoded.data.len(), frame.width, frame.height);
            }
        }
        Ok(())
    }
}

/// Starts streaming on a new thread. The thread hands the capture back when
/// it ends, or `None` if the capture broke.
pub fn spawn(
    mut capture: Capture,
    conn: quinn::Connection,
    want_keyframe: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    ids: Arc<AtomicU32>,
) -> std::thread::JoinHandle<Option<Capture>> {
    std::thread::spawn(
        move || match capture.stream(&conn, &want_keyframe, &stop, &ids) {
            Ok(()) => Some(capture),
            Err(err) => {
                eprintln!("video stopped: {err:#}");
                conn.close(1u32.into(), format!("video stopped: {err:#}").as_bytes());
                None
            }
        },
    )
}

/// Prints frame rate, encode time and bitrate every few seconds.
struct Stats {
    since: Instant,
    frames: u32,
    bytes: usize,
    encode: Duration,
}

impl Stats {
    fn new() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            bytes: 0,
            encode: Duration::ZERO,
        }
    }

    fn add(&mut self, encode: Duration, bytes: usize, width: u32, height: u32) {
        self.frames += 1;
        self.bytes += bytes;
        self.encode += encode;
        let elapsed = self.since.elapsed();
        if elapsed >= Duration::from_secs(5) {
            let secs = elapsed.as_secs_f64();
            println!(
                "{width}x{height}: {:.1} fps, encode {:.1} ms, {:.1} Mbit/s",
                self.frames as f64 / secs,
                self.encode.as_secs_f64() * 1000.0 / self.frames as f64,
                self.bytes as f64 * 8.0 / secs / 1e6,
            );
            *self = Self::new();
        }
    }
}
