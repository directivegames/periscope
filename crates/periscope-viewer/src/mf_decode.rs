//! H.264 decoding on the GPU through Media Foundation and DXVA.
//!
//! Windows' own H.264 decoder uses the GPU's video decoder when it is given
//! a D3D11 device. It hands back NV12 textures. Each picture is copied to a
//! texture the window can draw (see `zero_copy`), or to memory where it
//! cannot. The window turns NV12 into colour in its shader.
//!
//! The decoder uses the GPU that Windows calls high-performance, as wgpu
//! does, so on a computer with two GPUs both use the same one.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, bail};
use periscope_core::yuv::Nv12;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory6,
};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, IMF2DBuffer2, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFTransform,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
    MF_LOW_LATENCY, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_MINIMUM_DISPLAY_APERTURE,
    MF_MT_SUBTYPE, MF_SA_D3D11_AWARE, MF_VERSION, MF2DBuffer_LockFlags_Read,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_NOSOCKET, MFStartup, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoArea, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::core::Interface;

use crate::decode::{Decoder, Picture};
use crate::zero_copy::{Exporter, Target};

pub struct MfDecoder {
    transform: IMFTransform,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    adapter: String,
    /// A CPU-readable copy of the decoder's texture.
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    /// Shares pictures with the window, where it can take them.
    exporter: Option<Exporter>,
    /// The decoded size (rounded up to whole macroblocks), and the part of
    /// it that is the picture: where it starts and its size.
    coded: (u32, u32),
    offset: (u32, u32),
    picture: (u32, u32),
    started: Instant,
    _manager: IMFDXGIDeviceManager,
}

impl MfDecoder {
    pub fn new(target: Arc<Target>) -> anyhow::Result<Self> {
        unsafe {
            // An error means COM is already set up on this thread.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET)
                .context("could not start Media Foundation")?;
        }
        let (device, context) = video_device()?;
        let adapter = adapter_name(&device).unwrap_or_else(|_| "the GPU".to_string());
        let mut token = 0u32;
        let mut manager = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
        let manager = manager.context("no DXGI device manager")?;
        unsafe { manager.ResetDevice(&device, token)? };

        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER) }
                .context("Windows has no H.264 decoder (an N edition without the media pack?)")?;
        unsafe {
            let attributes = transform.GetAttributes()?;
            // Without this the decoder holds about ten frames back, in case
            // they need reordering, which a stream without B-frames never does.
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
                bail!("the H.264 decoder cannot use D3D11");
            }
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .context("the H.264 decoder cannot use the GPU")?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0)?;
        }

        let exporter = Exporter::new(&device, target);
        let mut decoder = Self {
            transform,
            device,
            context,
            adapter,
            staging: None,
            exporter,
            coded: (0, 0),
            offset: (0, 0),
            picture: (0, 0),
            started: Instant::now(),
            _manager: manager,
        };
        decoder.choose_nv12()?;
        let info = unsafe { decoder.transform.GetOutputStreamInfo(0)? };
        if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0 {
            bail!("the H.264 decoder is not decoding on the GPU");
        }
        unsafe {
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        Ok(decoder)
    }

    pub fn describe(&self) -> String {
        format!("Media Foundation H.264 decoder on {} (DXVA)", self.adapter)
    }

    /// Picks NV12 output and notes the picture size. Called at the start
    /// and whenever the stream changes size.
    fn choose_nv12(&mut self) -> anyhow::Result<()> {
        for i in 0.. {
            let output = unsafe { self.transform.GetOutputAvailableType(0, i) }
                .context("the H.264 decoder cannot give NV12")?;
            if unsafe { output.GetGUID(&MF_MT_SUBTYPE)? } != MFVideoFormat_NV12 {
                continue;
            }
            unsafe { self.transform.SetOutputType(0, &output, 0)? };
            let size = unsafe { output.GetUINT64(&MF_MT_FRAME_SIZE) }
                .context("the H.264 decoder did not say the picture size")?;
            self.coded = ((size >> 32) as u32, size as u32);
            if self.coded.0 == 0 || self.coded.1 == 0 {
                bail!("the H.264 decoder gave an empty picture size");
            }
            let mut area = MFVideoArea::default();
            let aperture = unsafe {
                output.GetBlob(
                    &MF_MT_MINIMUM_DISPLAY_APERTURE,
                    std::slice::from_raw_parts_mut(
                        (&mut area as *mut MFVideoArea).cast::<u8>(),
                        std::mem::size_of::<MFVideoArea>(),
                    ),
                    None,
                )
            };
            (self.offset, self.picture) = if aperture.is_ok() {
                aperture_within(&area, self.coded)
            } else {
                ((0, 0), self.coded)
            };
            return Ok(());
        }
        unreachable!()
    }

    /// Takes one decoded picture if there is one.
    fn take_output(&mut self) -> anyhow::Result<Output> {
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(None),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        let [buffer] = buffers;
        let sample = ManuallyDrop::into_inner(buffer.pSample);
        drop(ManuallyDrop::into_inner(buffer.pEvents));
        match result {
            Ok(()) => {}
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(Output::None),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                self.choose_nv12()?;
                return Ok(Output::Changed);
            }
            Err(err) => return Err(err).context("the H.264 decoder failed"),
        }
        let sample = sample.context("the decoder gave no picture")?;
        let buffer = unsafe { sample.GetBufferByIndex(0)? };
        let frame = match buffer.cast::<IMFDXGIBuffer>() {
            Ok(dxgi) => self.texture_picture(&dxgi)?,
            Err(_) => Picture::Memory(read_memory(
                &buffer
                    .cast()
                    .context("the decoder's picture is in a buffer of an unknown kind")?,
                self.coded,
                self.offset,
                self.picture,
            )?),
        };
        Ok(Output::Frame(frame))
    }

    /// The picture in a decoded NV12 texture: copied to a texture shared
    /// with the window where it can take it, else to memory.
    fn texture_picture(&mut self, buffer: &IMFDXGIBuffer) -> anyhow::Result<Picture> {
        let mut texture: Option<ID3D11Texture2D> = None;
        unsafe {
            buffer.GetResource(
                &ID3D11Texture2D::IID,
                (&mut texture as *mut Option<ID3D11Texture2D>).cast(),
            )?
        };
        let texture = texture.context("the decoder gave no texture")?;
        let index = unsafe { buffer.GetSubresourceIndex()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };

        // An odd offset would split a chroma sample.
        let (x, y) = (
            (self.offset.0 & !1).min(desc.Width),
            (self.offset.1 & !1).min(desc.Height),
        );
        let (width, picture_height) = (
            // Even, so the last chroma sample stays inside the row.
            self.picture.0.min((desc.Width - x) & !1),
            self.picture.1.min(desc.Height - y) & !1,
        );
        if width == 0 || picture_height == 0 {
            bail!("the decoded picture is empty");
        }
        if let Some(exporter) = &mut self.exporter
            && let Some(picture) = exporter.export(&texture, index, (x, y), (width, picture_height))
        {
            return Ok(Picture::Gpu(picture));
        }

        if self
            .staging
            .as_ref()
            .is_none_or(|(_, w, h)| (*w, *h) != (desc.Width, desc.Height))
        {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging = None;
            unsafe {
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            }
            .context("could not make a texture to read pictures from")?;
            self.staging = Some((
                staging.context("no staging texture")?,
                desc.Width,
                desc.Height,
            ));
        }
        let (staging, _, height) = self.staging.as_ref().expect("made above");
        unsafe {
            self.context
                .CopySubresourceRegion(staging, 0, 0, 0, 0, &texture, index, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .context("could not read the decoded picture")?;
            let pitch = mapped.RowPitch as usize;
            let base = mapped.pData as *const u8;
            let rows = *height as usize;
            let luma = std::slice::from_raw_parts(base, pitch * rows);
            let chroma =
                std::slice::from_raw_parts(base.add(pitch * rows), pitch * rows.div_ceil(2));
            let (x, y) = (x as usize, y as usize);
            let frame = Nv12::from_planes(
                width,
                picture_height,
                &luma[y * pitch + x..],
                pitch,
                &chroma[y / 2 * pitch + x..],
                pitch,
            );
            self.context.Unmap(staging, 0);
            Ok(Picture::Memory(frame))
        }
    }
}

enum Output {
    None,
    Changed,
    Frame(Picture),
}

impl Decoder for MfDecoder {
    fn decode(&mut self, data: &[u8]) -> anyhow::Result<Option<Picture>> {
        let sample = unsafe {
            let buffer = MFCreateMemoryBuffer(data.len() as u32)?;
            let mut bytes = std::ptr::null_mut();
            buffer.Lock(&mut bytes, None, None)?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), bytes, data.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(data.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime((self.started.elapsed().as_nanos() / 100) as i64)?;
            sample
        };

        let mut latest = None;
        let mut fed = false;
        for _ in 0..2 {
            match unsafe { self.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {
                    fed = true;
                    break;
                }
                // Full: take the pictures it has, then try again.
                Err(err) if err.code() == MF_E_NOTACCEPTING => self.drain(&mut latest)?,
                Err(err) => return Err(err).context("the H.264 decoder refused a frame"),
            }
        }
        if !fed {
            bail!("the H.264 decoder takes no more frames");
        }
        self.drain(&mut latest)?;
        Ok(latest)
    }
}

impl MfDecoder {
    /// Takes every picture the decoder has ready, keeping the newest.
    fn drain(&mut self, latest: &mut Option<Picture>) -> anyhow::Result<()> {
        loop {
            match self.take_output()? {
                Output::None => return Ok(()),
                Output::Changed => {}
                Output::Frame(frame) => *latest = Some(frame),
            }
        }
    }
}

/// The part of a `coded` picture that `area` says is shown: where it starts
/// and its size. An empty or outlying area means the whole picture.
fn aperture_within(area: &MFVideoArea, coded: (u32, u32)) -> ((u32, u32), (u32, u32)) {
    let (x, y) = (area.OffsetX.value, area.OffsetY.value);
    let (w, h) = (area.Area.cx, area.Area.cy);
    let fits = x >= 0
        && y >= 0
        && w > 0
        && h > 0
        && (x as i64 + w as i64) <= coded.0 as i64
        && (y as i64 + h as i64) <= coded.1 as i64;
    if fits {
        ((x as u32, y as u32), (w as u32, h as u32))
    } else {
        ((0, 0), coded)
    }
}

/// Reads a picture that is in memory rather than a texture, in case the
/// decoder decodes on the CPU after all.
fn read_memory(
    buffer: &IMF2DBuffer2,
    coded: (u32, u32),
    offset: (u32, u32),
    picture: (u32, u32),
) -> anyhow::Result<Nv12> {
    let mut scanline = std::ptr::null_mut();
    let mut pitch = 0i32;
    let mut start = std::ptr::null_mut();
    let mut len = 0u32;
    unsafe {
        buffer
            .Lock2DSize(
                MF2DBuffer_LockFlags_Read,
                &mut scanline,
                &mut pitch,
                &mut start,
                &mut len,
            )
            .context("could not read the decoded picture")?;
    }
    let read = || -> anyhow::Result<Nv12> {
        let rows = coded.1.max(picture.1) as usize;
        let skip = (scanline as usize).checked_sub(start as usize);
        let pitch = nv12_layout(pitch, rows, skip, len as usize)?;
        let (x, y) = ((offset.0 & !1) as usize, (offset.1 & !1) as usize);
        let (width, height) = (
            // Even, so the last chroma sample stays inside the row.
            picture.0.min((pitch.saturating_sub(x) & !1) as u32),
            picture.1.min(rows.saturating_sub(y) as u32),
        );
        anyhow::ensure!(width > 0 && height > 0, "the decoded picture is empty");
        // SAFETY: `nv12_layout` checked that both planes lie inside the
        // locked buffer.
        let (luma, chroma) = unsafe {
            let base = scanline as *const u8;
            (
                std::slice::from_raw_parts(base, pitch * rows),
                std::slice::from_raw_parts(base.add(pitch * rows), pitch * rows.div_ceil(2)),
            )
        };
        Ok(Nv12::from_planes(
            width,
            height,
            &luma[y * pitch + x..],
            pitch,
            &chroma[y / 2 * pitch + x..],
            pitch,
        ))
    };
    let frame = read();
    unsafe { buffer.Unlock2D()? };
    frame
}

/// Checks that an NV12 picture of `rows` rows at `pitch` bytes a row, which
/// starts `skip` bytes into a buffer of `len` bytes, lies inside it.
/// Returns the pitch.
fn nv12_layout(pitch: i32, rows: usize, skip: Option<usize>, len: usize) -> anyhow::Result<usize> {
    anyhow::ensure!(
        pitch > 0,
        "the decoded picture is upside down (pitch {pitch})"
    );
    let pitch = pitch as usize;
    let needed = pitch
        .checked_mul(rows + rows.div_ceil(2))
        .and_then(|size| size.checked_add(skip?));
    match needed {
        Some(needed) if needed <= len => Ok(pitch),
        _ => bail!(
            "the decoded picture does not fit its buffer ({rows} rows of {pitch} bytes in {len} bytes)"
        ),
    }
}

/// The GPU Windows calls high-performance, if it can say.
fn fast_adapter() -> Option<IDXGIAdapter> {
    unsafe {
        CreateDXGIFactory1::<IDXGIFactory6>()
            .ok()?
            .EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
            .ok()
    }
}

fn video_device() -> anyhow::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let mut device = None;
    let mut context = None;
    let adapter = fast_adapter();
    // A device on a given adapter takes no driver type.
    let driver: D3D_DRIVER_TYPE = if adapter.is_some() {
        D3D_DRIVER_TYPE_UNKNOWN
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    unsafe {
        D3D11CreateDevice(
            adapter.as_ref(),
            driver,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .context("could not open the GPU for video")?;
    let device: ID3D11Device = device.context("no D3D11 device")?;
    unsafe {
        let _ = device
            .cast::<ID3D11Multithread>()?
            .SetMultithreadProtected(true);
    }
    Ok((device, context.context("no D3D11 context")?))
}

fn adapter_name(device: &ID3D11Device) -> anyhow::Result<String> {
    let desc = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? };
    Ok(String::from_utf16_lossy(&desc.Description)
        .trim_end_matches('\0')
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Media::MediaFoundation::MFOffset;

    fn area(x: i16, y: i16, w: i32, h: i32) -> MFVideoArea {
        MFVideoArea {
            OffsetX: MFOffset { fract: 0, value: x },
            OffsetY: MFOffset { fract: 0, value: y },
            Area: SIZE { cx: w, cy: h },
        }
    }

    #[test]
    fn a_picture_that_fits_its_buffer_is_read() {
        // 1088 rows of luma and 544 of chroma, 2048 bytes each.
        assert_eq!(nv12_layout(2048, 1088, Some(0), 2048 * 1632).unwrap(), 2048);
        assert!(nv12_layout(2048, 1088, Some(16), 2048 * 1632 + 16).is_ok());
    }

    #[test]
    fn a_buffer_shorter_than_the_picture_is_an_error() {
        assert!(nv12_layout(2048, 1088, Some(0), 2048 * 1632 - 1).is_err());
        assert!(nv12_layout(2048, 1088, Some(16), 2048 * 1632).is_err());
        // The first row before the buffer's start.
        assert!(nv12_layout(2048, 1088, None, usize::MAX).is_err());
    }

    #[test]
    fn an_upside_down_picture_is_an_error() {
        assert!(nv12_layout(-2048, 1088, Some(0), usize::MAX).is_err());
        assert!(nv12_layout(0, 1088, Some(0), usize::MAX).is_err());
    }

    #[test]
    fn the_aperture_picks_the_part_shown() {
        assert_eq!(
            aperture_within(&area(0, 0, 1920, 1080), (1920, 1088)),
            ((0, 0), (1920, 1080))
        );
        assert_eq!(
            aperture_within(&area(8, 4, 1904, 1080), (1920, 1088)),
            ((8, 4), (1904, 1080))
        );
    }

    #[test]
    fn an_aperture_outside_the_picture_is_ignored() {
        let whole = ((0, 0), (1920, 1088));
        assert_eq!(aperture_within(&area(0, 0, 0, 0), (1920, 1088)), whole);
        assert_eq!(
            aperture_within(&area(-2, 0, 1920, 1080), (1920, 1088)),
            whole
        );
        assert_eq!(
            aperture_within(&area(8, 0, 1920, 1080), (1920, 1088)),
            whole
        );
    }
}
