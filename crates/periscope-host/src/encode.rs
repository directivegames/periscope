//! H.264 encoding in software with OpenH264.
//!
//! Slow at high resolutions, but the same on both platforms. The fallback
//! where the GPU path (`gpu`) does not work, and what macOS uses for now.

use anyhow::Context;
use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};

pub struct H264 {
    encoder: Encoder,
    yuv: YUVBuffer,
    width: u32,
    height: u32,
    /// Only used when the frame has an odd size, which H.264 cannot encode.
    cropped: Vec<u8>,
}

impl H264 {
    pub fn new(frame_width: u32, frame_height: u32) -> anyhow::Result<Self> {
        let width = frame_width & !1;
        let height = frame_height & !1;
        // About 4 bits per pixel per second: 8 Mbit/s at 1080p, plenty on a LAN.
        let bitrate = (width * height).saturating_mul(4);
        // Camera mode at low complexity: two to three times faster than
        // screen-content mode, which matters more than its sharper text.
        let config = EncoderConfig::new()
            .usage_type(UsageType::CameraVideoRealTime)
            .complexity(Complexity::Low)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(60.0))
            .skip_frames(false);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .with_context(|| format!("could not start the H.264 encoder at {width}x{height}"))?;
        Ok(Self {
            encoder,
            yuv: YUVBuffer::new(width as usize, height as usize),
            width,
            height,
            cropped: Vec::new(),
        })
    }

    /// Whether frames of this size can go to this encoder.
    pub fn fits(&self, frame_width: u32, frame_height: u32) -> bool {
        frame_width & !1 == self.width && frame_height & !1 == self.height
    }

    /// Encodes one RGBA frame. Returns the H.264 bytes and whether it is a keyframe.
    pub fn encode(
        &mut self,
        rgba: &[u8],
        frame_width: u32,
        keyframe: bool,
    ) -> anyhow::Result<(Vec<u8>, bool)> {
        let size = (self.width as usize, self.height as usize);
        let pixels = if frame_width == self.width {
            &rgba[..size.0 * size.1 * 4]
        } else {
            let row = frame_width as usize * 4;
            self.cropped.clear();
            for y in 0..size.1 {
                self.cropped
                    .extend_from_slice(&rgba[y * row..y * row + size.0 * 4]);
            }
            &self.cropped
        };
        self.yuv.read_rgba8(RgbaSliceU8::new(pixels, size));
        if keyframe {
            self.encoder.force_intra_frame();
        }
        let stream = self
            .encoder
            .encode(&self.yuv)
            .context("H.264 encoding failed")?;
        let keyframe = matches!(stream.frame_type(), FrameType::IDR | FrameType::I);
        Ok((stream.to_vec(), keyframe))
    }
}
