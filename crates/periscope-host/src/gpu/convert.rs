//! Scales the screen image and turns it into NV12 with the D3D11 video
//! processor, which runs on the GPU's fixed-function video hardware.

use std::mem::ManuallyDrop;

use anyhow::Context;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, ID3D11Device, ID3D11Texture2D, ID3D11VideoContext,
    ID3D11VideoDevice, ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator,
    ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::core::Interface;

/// How many NV12 textures to rotate through. The encoder reads a texture
/// after `encode` returns, so the next frame must go to another one.
const RING: usize = 4;

/// RGB with the full 0 to 255 range, as the desktop is.
const RGB_FULL: u32 = 0;
/// YCbCr with the BT.601 matrix (bit 2 clear) and the 16 to 235 range
/// (`D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235` in bits 4 and 5). This
/// matches OpenH264 and what the viewer assumes; see `periscope_core::yuv`.
const YCBCR_601_LIMITED: u32 = 1 << 4;

pub struct Converter {
    context: ID3D11VideoContext,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
    outputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
    generation: u64,
    output_size: (u32, u32),
}

impl Converter {
    /// A converter from `image` (BGRA, `input_size`) to NV12 at `output_size`.
    pub fn new(
        device: &ID3D11Device,
        image: &ID3D11Texture2D,
        generation: u64,
        input_size: (u32, u32),
        output_size: (u32, u32),
    ) -> anyhow::Result<Self> {
        let video_device: ID3D11VideoDevice = device.cast().context("no video device")?;
        let context: ID3D11VideoContext = unsafe { device.GetImmediateContext()? }
            .cast()
            .context("no video context")?;
        let rate = DXGI_RATIONAL {
            Numerator: 60,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input_size.0,
            InputHeight: input_size.1,
            OutputFrameRate: rate,
            OutputWidth: output_size.0,
            OutputHeight: output_size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        let enumerator: ID3D11VideoProcessorEnumerator =
            unsafe { video_device.CreateVideoProcessorEnumerator(&content) }
                .context("the GPU cannot convert this screen to video")?;
        let processor = unsafe { video_device.CreateVideoProcessor(&enumerator, 0)? };

        let input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV {
                    MipSlice: 0,
                    ArraySlice: 0,
                },
            },
        };
        let mut input = None;
        unsafe {
            video_device.CreateVideoProcessorInputView(
                image,
                &enumerator,
                &input_desc,
                Some(&mut input),
            )
        }
        .context("could not read the screen image as video")?;
        let input = input.context("no input view")?;

        let mut outputs = Vec::with_capacity(RING);
        for _ in 0..RING {
            let texture = nv12_texture(device, output_size)?;
            let output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                    Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                },
            };
            let mut view = None;
            unsafe {
                video_device.CreateVideoProcessorOutputView(
                    &texture,
                    &enumerator,
                    &output_desc,
                    Some(&mut view),
                )
            }
            .context("could not write video to an NV12 texture")?;
            outputs.push((texture, view.context("no output view")?));
        }

        unsafe {
            let source = RECT {
                left: 0,
                top: 0,
                right: input_size.0 as i32,
                bottom: input_size.1 as i32,
            };
            let target = RECT {
                left: 0,
                top: 0,
                right: output_size.0 as i32,
                bottom: output_size.1 as i32,
            };
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            // Drivers may sharpen or denoise unless told not to; text
            // suffers from both.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&source));
            context.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&target));
            context.VideoProcessorSetOutputTargetRect(&processor, true, Some(&target));
            context.VideoProcessorSetStreamColorSpace(
                &processor,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: RGB_FULL,
                },
            );
            context.VideoProcessorSetOutputColorSpace(
                &processor,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: YCBCR_601_LIMITED,
                },
            );
        }

        Ok(Self {
            context,
            processor,
            input,
            outputs,
            next: 0,
            generation,
            output_size,
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn output_size(&self) -> (u32, u32) {
        self.output_size
    }

    /// Converts the current screen image into the next NV12 texture.
    pub fn convert(&mut self) -> anyhow::Result<&ID3D11Texture2D> {
        let (texture, view) = &self.outputs[self.next];
        self.next = (self.next + 1) % self.outputs.len();
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(self.input.clone())),
            ..Default::default()
        };
        let result = unsafe {
            self.context
                .VideoProcessorBlt(&self.processor, view, 0, std::slice::from_ref(&stream))
        };
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result.context("the GPU could not convert the screen image")?;
        Ok(texture)
    }
}

/// An NV12 texture the video processor writes and the encoder reads.
fn nv12_texture(
    device: &ID3D11Device,
    (width, height): (u32, u32),
) -> anyhow::Result<ID3D11Texture2D> {
    let mut desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // Some drivers do not allow the encoder flag; encoders work without it.
    if unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.is_err() {
        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .context("could not make an NV12 texture")?;
    }
    texture.context("no NV12 texture")
}
