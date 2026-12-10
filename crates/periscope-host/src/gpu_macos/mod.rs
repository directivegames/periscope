//! The GPU path on macOS: the screen never leaves the GPU.
//!
//! ScreenCaptureKit gives the screen as NV12 pixel buffers, already scaled
//! by the window server to the size we ask for, and VideoToolbox's hardware
//! H.264 encoder reads those buffers as they are. Nothing is copied to the
//! CPU until the encoded bytes.

mod encoder;
mod stream;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use periscope_core::h264;

use crate::capture::{Encoded, Source};
use encoder::Encoder;
use stream::{Frame, Stream};

pub struct GpuSource {
    stream: Stream,
    encoder: Encoder,
    /// The newest screen image, kept across sessions: a still screen sends
    /// no new images, and a new viewer still needs one.
    last: Option<Frame>,
}

impl GpuSource {
    /// Opens the screen and starts the encoder, so a Mac without a hardware
    /// encoder falls back to software at once, not mid-session.
    pub fn open(name: &str, max_width: Option<u32>) -> anyhow::Result<Self> {
        let stream = Stream::open(name, max_width)?;
        let (width, height) = stream.size();
        let encoder = Encoder::new(width, height)?;
        Ok(Self {
            stream,
            encoder,
            last: None,
        })
    }
}

impl Source for GpuSource {
    fn describe(&self) -> String {
        let (width, height) = self.stream.size();
        let (screen_w, screen_h) = self.stream.screen_size();
        let size = if (width, height) == (screen_w, screen_h) {
            format!("{width}x{height}")
        } else {
            format!("{width}x{height} from {screen_w}x{screen_h}")
        };
        format!("ScreenCaptureKit capture, VideoToolbox hardware encoder, {size}")
    }

    fn start(&mut self) -> anyhow::Result<()> {
        self.stream.start()
    }

    fn fit_window(&mut self, window: Option<(u32, u32)>) {
        // A failure keeps the old size: the video still works.
        if let Err(err) = self.stream.fit_window(window) {
            eprintln!("{err:#}");
        }
    }

    fn stop(&mut self) {
        self.stream.stop();
    }

    fn next(&mut self, want_keyframe: &AtomicBool, wait: Duration) -> anyhow::Result<Vec<Encoded>> {
        let fresh = match self.stream.next(wait) {
            Some(frame) => {
                self.last = Some(frame);
                true
            }
            None => false,
        };
        // Read, not cleared: the request stays until a keyframe comes out,
        // so one asked for before the first image is not lost.
        let keyframe = want_keyframe.load(Ordering::Relaxed);
        if !fresh && !keyframe {
            return Ok(Vec::new());
        }
        let Some(frame) = &self.last else {
            return Ok(Vec::new());
        };
        let started = Instant::now();
        let (width, height) = frame.size();
        if self.encoder.size() != (width, height) {
            self.encoder = Encoder::new(width, height)?;
        }
        let frames: Vec<Encoded> = self
            .encoder
            .encode(frame, keyframe)?
            .into_iter()
            .map(|data| Encoded {
                keyframe: h264::is_keyframe(&data),
                data,
                width,
                height,
                took: started.elapsed(),
            })
            .collect();
        if frames.iter().any(|f| f.keyframe) {
            want_keyframe.store(false, Ordering::Relaxed);
        } else if keyframe {
            // The encoder did not make the keyframe it was asked for. A new
            // encoder starts with one, on the next call.
            self.encoder = Encoder::new(width, height)?;
        }
        Ok(frames)
    }
}
