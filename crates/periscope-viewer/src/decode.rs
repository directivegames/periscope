//! Turns H.264 frames into NV12 pictures.
//!
//! On Windows the GPU decodes, through Media Foundation and DXVA (see
//! `mf_decode`). Elsewhere, or if that fails, OpenH264 decodes on the CPU.

use anyhow::Context;
use openh264::formats::YUVSource;
use periscope_core::yuv::Nv12;

pub trait Decoder {
    /// Decodes one frame. `None` means the decoder needs more frames first.
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Nv12>>;
}

/// The best decoder that starts here, and a line saying which it is.
pub fn open(software: bool) -> anyhow::Result<(Box<dyn Decoder>, String)> {
    #[cfg(windows)]
    if !software {
        match crate::mf_decode::MfDecoder::new() {
            Ok(decoder) => {
                let name = decoder.describe();
                return Ok((Box::new(decoder), name));
            }
            Err(err) => println!("The GPU cannot decode here, so decoding in software: {err:#}"),
        }
    }
    #[cfg(not(windows))]
    let _ = software;
    let decoder = openh264::decoder::Decoder::new().context("could not start OpenH264")?;
    Ok((
        Box::new(Software(decoder)),
        "OpenH264 software decoder".to_string(),
    ))
}

struct Software(openh264::decoder::Decoder);

impl Decoder for Software {
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Nv12>> {
        let Some(yuv) = self.0.decode(data)? else {
            return Ok(None);
        };
        let (width, height) = yuv.dimensions();
        Ok(Some(Nv12::from_i420(
            width as u32,
            height as u32,
            (yuv.y(), yuv.u(), yuv.v()),
            yuv.strides(),
        )))
    }
}
