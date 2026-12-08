//! The GPU path on Windows: the screen never leaves the GPU.
//!
//! DXGI Desktop Duplication gives the screen as a D3D11 texture, the D3D11
//! video processor scales it and turns it into NV12, and a hardware H.264
//! encoder (NVENC, Quick Sync or AMF, through Media Foundation) reads that
//! texture. All three run on the GPU that drives the screen, which on a
//! laptop with two GPUs is usually the built-in one.

mod convert;
mod duplication;
mod encoder;
mod mf;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use periscope_core::{h264, scale};

use crate::capture::{Encoded, Source};
use convert::Converter;
use duplication::Duplication;
use encoder::Encoder;

pub struct GpuSource {
    duplication: Duplication,
    converter: Option<Converter>,
    encoder: Option<Encoder>,
    max_width: Option<u32>,
}

// The D3D11 device is made thread-safe (`SetMultithreadProtected`) and the
// Media Foundation objects are free-threaded. The source is used by one
// thread at a time: the host's main thread opens it, then each session's
// video thread borrows it.
unsafe impl Send for GpuSource {}

impl GpuSource {
    /// Opens the primary screen and checks that the encoder starts, so a
    /// machine without one falls back to software at once, not mid-session.
    pub fn open(max_width: Option<u32>) -> anyhow::Result<Self> {
        mf::startup()?;
        let mut duplication = Duplication::open()?;
        // Wait for the first image so the converter and encoder can be made
        // now. The first frame of a duplication always has an image.
        let deadline = Instant::now() + Duration::from_secs(2);
        while duplication.image().is_none() && Instant::now() < deadline {
            duplication.next(Duration::from_millis(100))?;
        }
        let mut source = Self {
            duplication,
            converter: None,
            encoder: None,
            max_width,
        };
        anyhow::ensure!(source.prepare()?, "the screen sent no image");
        Ok(source)
    }

    /// Makes the converter and encoder fit the current screen image.
    fn prepare(&mut self) -> anyhow::Result<bool> {
        let Some(image) = self.duplication.image() else {
            return Ok(false);
        };
        let (width, height) = self.duplication.image_size();
        let (out_w, out_h) = scale::fit_width(width, height, self.max_width);
        let generation = self.duplication.generation();
        if self
            .converter
            .as_ref()
            .is_none_or(|c| c.generation() != generation || c.output_size() != (out_w, out_h))
        {
            self.converter = Some(Converter::new(
                self.duplication.device(),
                image,
                generation,
                (width, height),
                (out_w, out_h),
            )?);
        }
        if self
            .encoder
            .as_ref()
            .is_none_or(|e| e.size() != (out_w, out_h))
        {
            self.encoder = None;
            self.encoder = Some(Encoder::new(
                self.duplication.device(),
                self.duplication.adapter_luid(),
                out_w,
                out_h,
            )?);
        }
        Ok(true)
    }
}

impl Source for GpuSource {
    fn describe(&self) -> String {
        let (width, height) = self.duplication.screen_size();
        let size = match self.converter.as_ref().map(|c| c.output_size()) {
            Some((w, h)) if (w, h) != (width, height) => format!("{w}x{h} from {width}x{height}"),
            _ => format!("{width}x{height}"),
        };
        let encoder = self.encoder.as_ref().map_or("no encoder yet", |e| e.name());
        format!(
            "GPU capture on {}, {encoder}, {size}",
            self.duplication.adapter_name()
        )
    }

    fn screen_size(&self) -> (u32, u32) {
        self.duplication.screen_size()
    }

    fn next(&mut self, want_keyframe: &AtomicBool, wait: Duration) -> anyhow::Result<Vec<Encoded>> {
        let fresh = self.duplication.next(wait)?;
        let keyframe = want_keyframe.swap(false, Ordering::Relaxed);
        if !fresh && !keyframe {
            return Ok(Vec::new());
        }
        let started = Instant::now();
        if !self.prepare()? {
            return Ok(Vec::new());
        }
        let converter = self.converter.as_mut().expect("made in prepare");
        let encoder = self.encoder.as_mut().expect("made in prepare");
        let nv12 = converter.convert()?;
        let (width, height) = encoder.size();
        let frames = encoder.encode(nv12, keyframe)?;
        let took = started.elapsed();
        Ok(frames
            .into_iter()
            .map(|data| Encoded {
                keyframe: h264::is_keyframe(&data),
                data,
                width,
                height,
                took,
            })
            .collect())
    }
}
