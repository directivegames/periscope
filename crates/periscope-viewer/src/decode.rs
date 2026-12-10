//! Turns H.264 frames into NV12 pictures.
//!
//! On Windows the GPU decodes, through Media Foundation and DXVA (see
//! `mf_decode`), and the picture can stay on the GPU (see `zero_copy`).
//! Elsewhere, or if that fails, OpenH264 decodes on the CPU.

use std::sync::Arc;

use anyhow::Context;
use openh264::formats::YUVSource;
use periscope_core::yuv::Nv12;

use crate::zero_copy::{GpuPicture, Target};

/// A decoded picture: in memory, or in a texture the window can draw.
pub enum Picture {
    Memory(Nv12),
    /// Made only where pictures can stay on the GPU (Windows, for now).
    #[cfg_attr(not(windows), allow(dead_code))]
    Gpu(GpuPicture),
}

impl Picture {
    pub fn size(&self) -> (u32, u32) {
        match self {
            Picture::Memory(nv12) => (nv12.width, nv12.height),
            Picture::Gpu(picture) => picture.size(),
        }
    }

    /// The picture in memory, if it is there.
    pub fn into_memory(self) -> Option<Nv12> {
        match self {
            Picture::Memory(nv12) => Some(nv12),
            Picture::Gpu(_) => None,
        }
    }
}

pub trait Decoder {
    /// Decodes one frame. `None` means the decoder needs more frames first.
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Picture>>;
}

/// The best decoder that starts here, and a line saying which it is.
/// Pictures stay on the GPU once the window publishes its GPU in `target`.
pub fn open(software: bool, target: Arc<Target>) -> anyhow::Result<(Box<dyn Decoder>, String)> {
    #[cfg(windows)]
    if !software {
        match crate::mf_decode::MfDecoder::new(target) {
            Ok(decoder) => {
                let name = decoder.describe();
                return Ok((Box::new(decoder), name));
            }
            Err(err) => say!("The GPU cannot decode here, so decoding in software: {err:#}"),
        }
    }
    #[cfg(not(windows))]
    let _ = (software, target);
    let decoder = openh264::decoder::Decoder::new().context("could not start OpenH264")?;
    Ok((
        Box::new(Software(decoder)),
        "OpenH264 software decoder".to_string(),
    ))
}

struct Software(openh264::decoder::Decoder);

impl Decoder for Software {
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Picture>> {
        let Some(yuv) = self.0.decode(data)? else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        Ok(Some(Picture::Memory(Nv12::from_i420(
            width as u32,
            height as u32,
            (yuv.y(), yuv.u(), yuv.v()),
            yuv.strides(),
        ))))
    }
}
