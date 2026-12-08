//! The software path: xcap captures, OpenH264 encodes.
//!
//! xcap streams frames from DXGI Desktop Duplication on Windows and from
//! ScreenCaptureKit on macOS, as RGBA in CPU memory. Works everywhere, but
//! a 4K screen must be shrunk first to keep a usable frame rate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Context;
use periscope_core::scale;
use xcap::{Monitor, VideoRecorder, VideoRecorderOptions};

use crate::capture::{Encoded, Source};
use crate::encode::H264;

pub struct SoftwareSource {
    /// On Windows, xcap's recorder keeps its desktop duplication after
    /// `stop`, so it is made once and started again for each viewer.
    recorder: VideoRecorder,
    frames: Receiver<xcap::Frame>,
    /// The newest frame, kept across sessions: a still screen sends no new
    /// frames, and a new viewer still needs one.
    last: Option<xcap::Frame>,
    encoder: Option<H264>,
    max_width: u32,
    width: u32,
    height: u32,
}

impl SoftwareSource {
    pub fn open(max_width: u32) -> anyhow::Result<Self> {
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
            encoder: None,
            max_width,
            width: monitor.width()?,
            height: monitor.height()?,
        })
    }
}

impl Source for SoftwareSource {
    fn describe(&self) -> String {
        format!(
            "xcap capture, OpenH264 software encoder, at most {} wide",
            self.max_width
        )
    }

    fn screen_size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn start(&mut self) -> anyhow::Result<()> {
        self.recorder
            .start()
            .context("could not start screen capture")
    }

    fn stop(&mut self) {
        let _ = self.recorder.stop();
    }

    fn next(&mut self, want_keyframe: &AtomicBool, wait: Duration) -> anyhow::Result<Vec<Encoded>> {
        let fresh = match self.frames.recv_timeout(wait) {
            Ok(frame) => {
                self.last = Some(frame);
                true
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => anyhow::bail!("screen capture stopped"),
        };
        let force_keyframe = want_keyframe.swap(false, Ordering::Relaxed);
        if !fresh && !force_keyframe {
            return Ok(Vec::new());
        }
        let Some(frame) = &self.last else {
            return Ok(Vec::new());
        };

        let started = Instant::now();
        let factor = scale::factor_for(frame.width, self.max_width);
        let scaled;
        let (pixels, width, height) = if factor > 1 {
            scaled = scale::downscale_rgba(&frame.raw, frame.width, frame.height, factor);
            (&scaled.0, scaled.1, scaled.2)
        } else {
            (&frame.raw, frame.width, frame.height)
        };
        if self.encoder.as_ref().is_none_or(|e| !e.fits(width, height)) {
            self.encoder = Some(H264::new(width, height)?);
        }
        let encoder = self.encoder.as_mut().expect("set above");
        let (data, keyframe) = encoder.encode(pixels, width, force_keyframe)?;
        if data.is_empty() {
            return Ok(Vec::new());
        }
        Ok(vec![Encoded {
            data,
            keyframe,
            width: width & !1,
            height: height & !1,
            took: started.elapsed(),
        }])
    }
}
