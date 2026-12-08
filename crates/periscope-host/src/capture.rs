//! Captures the primary screen and sends it to the viewer.
//!
//! xcap streams frames from DXGI Desktop Duplication on Windows and from
//! ScreenCaptureKit on macOS. Frames come as RGBA in CPU memory, which is
//! fine for this first version; a GPU-only path comes with hardware encoding.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Context;
use periscope_core::scale;
use periscope_core::video::{EncodedFrame, packetize};
use xcap::{Monitor, VideoRecorder, VideoRecorderOptions};

use crate::encode::H264;

/// A screen recorder that lives as long as the host, not one session.
/// On Windows, xcap's recorder keeps its desktop duplication after `stop`,
/// and a second duplication of the same screen in one process fails.
pub struct Capture {
    recorder: VideoRecorder,
    frames: Receiver<xcap::Frame>,
    /// The newest frame, kept across sessions: a still screen sends no new
    /// frames, and a new viewer still needs one.
    last: Option<xcap::Frame>,
    pub width: u32,
    pub height: u32,
}

impl Capture {
    /// Opens the primary monitor. On macOS this is when the system asks for
    /// Screen Recording permission.
    pub fn open() -> anyhow::Result<Self> {
        let monitors = Monitor::all().context("could not list monitors")?;
        let primary = monitors
            .iter()
            .position(|m| m.is_primary().unwrap_or(false))
            .unwrap_or(0);
        let monitor = monitors
            .into_iter()
            .nth(primary)
            .context("no monitor found")?;
        let (recorder, frames) = monitor
            .video_recorder_with_options(VideoRecorderOptions::default().fps(60))
            .context("could not open screen capture")?;
        Ok(Self {
            recorder,
            frames,
            last: None,
            width: monitor.width()?,
            height: monitor.height()?,
        })
    }

    /// Captures, encodes and sends until `stop` is set or the connection
    /// closes. Runs on its own thread: encoding is slow, blocking work.
    /// An error means the capture is broken and must be opened again.
    pub fn stream(
        &mut self,
        conn: &quinn::Connection,
        max_width: u32,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        self.recorder
            .start()
            .context("could not start screen capture")?;
        let result = self.stream_started(conn, max_width, want_keyframe, stop);
        let _ = self.recorder.stop();
        result
    }

    fn stream_started(
        &mut self,
        conn: &quinn::Connection,
        max_width: u32,
        want_keyframe: &AtomicBool,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        let mut encoder: Option<H264> = None;
        let mut id = 0u32;
        let mut stats = Stats::new();

        while !stop.load(Ordering::Relaxed) {
            // The desktop sends no frames while nothing changes, so wake now
            // and then to answer keyframe requests with the last frame.
            let fresh = match self.frames.recv_timeout(Duration::from_millis(100)) {
                Ok(frame) => {
                    self.last = Some(frame);
                    true
                }
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("screen capture stopped"),
            };
            let force_keyframe = want_keyframe.swap(false, Ordering::Relaxed);
            if !fresh && !force_keyframe {
                continue;
            }
            let Some(frame) = &self.last else { continue };

            let started = Instant::now();
            let factor = scale::factor_for(frame.width, max_width);
            let scaled;
            let (pixels, width, height) = if factor > 1 {
                scaled = scale::downscale_rgba(&frame.raw, frame.width, frame.height, factor);
                (&scaled.0, scaled.1, scaled.2)
            } else {
                (&frame.raw, frame.width, frame.height)
            };
            if encoder.as_ref().is_none_or(|e| !e.fits(width, height)) {
                encoder = Some(H264::new(width, height)?);
            }
            let encoder = encoder.as_mut().expect("set above");
            let (data, keyframe) = encoder.encode(pixels, width, force_keyframe)?;
            if data.is_empty() {
                continue;
            }
            let encoded = EncodedFrame { id, keyframe, data };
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
            stats.add(started.elapsed(), encoded.data.len(), width, height);
            id = id.wrapping_add(1);
        }
        Ok(())
    }
}

/// Starts streaming on a new thread. The thread hands the capture back when
/// it ends, or `None` if the capture broke.
pub fn spawn(
    mut capture: Capture,
    conn: quinn::Connection,
    max_width: u32,
    want_keyframe: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<Option<Capture>> {
    std::thread::spawn(
        move || match capture.stream(&conn, max_width, &want_keyframe, &stop) {
            Ok(()) => Some(capture),
            Err(err) => {
                eprintln!("video stopped: {err:#}");
                conn.close(1u32.into(), format!("video stopped: {err:#}").as_bytes());
                None
            }
        },
    )
}

/// Prints frame rate, scale-and-encode time and bitrate every few seconds.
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
