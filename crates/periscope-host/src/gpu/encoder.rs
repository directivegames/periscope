//! A hardware H.264 encoder through Media Foundation.
//!
//! GPU makers ship their encoders (NVENC, Quick Sync, AMF) as Media
//! Foundation transforms. Hardware transforms are asynchronous: they say
//! when they want input and when output is ready through events, which
//! arrive here on a channel.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use periscope_core::h264;
use windows::Win32::Foundation::{E_NOTIMPL, LUID};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMF2DBuffer,
    IMFActivate, IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFDXGIDeviceManager,
    IMFMediaEventGenerator, IMFShutdown, IMFTransform, METransformHaveOutput, METransformNeedInput,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_LOW_LATENCY,
    MF_MT_AVG_BITRATE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateDXGISurfaceBuffer, MFCreateSample, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_ADAPTER_LUID, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnum2, MFVideoFormat_H264,
    MFVideoFormat_NV12, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{IUnknownImpl, Interface, implement};

use super::mf;

/// How long to wait for the encoder to want a frame before calling it stuck.
const STUCK: Duration = Duration::from_secs(2);
/// How long to wait for a frame's output before returning. Later output is
/// picked up by [`Encoder::collect`] or the next call.
const OUTPUT_WAIT: Duration = Duration::from_millis(50);

pub struct Encoder {
    transform: IMFTransform,
    codec: Option<ICodecAPI>,
    events: Receiver<Event>,
    stopped: Arc<AtomicBool>,
    /// Input the encoder has asked for and not been given yet.
    wanted: u32,
    provides_samples: bool,
    /// Set when the encoder would not make a keyframe on request.
    refused_keyframe: bool,
    /// SPS and PPS, put in front of keyframes that lack them.
    sequence_header: Option<Vec<u8>>,
    started: Instant,
    name: String,
    width: u32,
    height: u32,
    _manager: IMFDXGIDeviceManager,
}

enum Event {
    NeedInput,
    HaveOutput,
    Failed(String),
}

impl Encoder {
    /// Starts the first hardware H.264 encoder on the GPU with `luid`.
    pub fn new(device: &ID3D11Device, luid: LUID, width: u32, height: u32) -> anyhow::Result<Self> {
        mf::com_init();
        let (transform, name) = find_encoder(luid)?;
        Self::start(device, transform.clone(), name, width, height).inspect_err(|_| {
            // Lets the encoder go, and ends any event wait already begun.
            if let Ok(shutdown) = transform.cast::<IMFShutdown>() {
                let _ = unsafe { shutdown.Shutdown() };
            }
        })
    }

    fn start(
        device: &ID3D11Device,
        transform: IMFTransform,
        name: String,
        width: u32,
        height: u32,
    ) -> anyhow::Result<Self> {
        let mut token = 0u32;
        let mut manager = None;
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut manager)? };
        let manager = manager.context("no DXGI device manager")?;
        unsafe { manager.ResetDevice(device, token)? };

        unsafe {
            let attributes = transform.GetAttributes()?;
            if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 1 {
                attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .with_context(|| format!("{name} does not take D3D11 textures"))?;
        }

        // About 4 bits per pixel per second: 8 Mbit/s at 1080p, 33 at 4K.
        let bitrate = (width * height).saturating_mul(4);
        let codec = transform.cast::<ICodecAPI>().ok();
        if let Some(codec) = &codec {
            mf::set_codec_bool(codec, "low latency", &CODECAPI_AVLowLatencyMode, true);
            mf::set_codec_u32(
                codec,
                "constant bitrate",
                &CODECAPI_AVEncCommonRateControlMode,
                eAVEncCommonRateControlMode_CBR.0 as u32,
            );
            mf::set_codec_u32(codec, "bitrate", &CODECAPI_AVEncCommonMeanBitRate, bitrate);
        }

        unsafe {
            // Encoders take the output type first.
            let output = mf::video_type(&MFVideoFormat_H264, width, height)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            // Baseline: OpenH264, which a viewer may decode with, supports
            // only that, and it has no B-frames to wait for.
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32)?;
            transform
                .SetOutputType(0, &output, 0)
                .with_context(|| format!("{name} refused H.264 baseline at {width}x{height}"))?;
            let input = mf::video_type(&MFVideoFormat_NV12, width, height)?;
            transform
                .SetInputType(0, &input, 0)
                .with_context(|| format!("{name} refused NV12 input at {width}x{height}"))?;
        }

        let provides_samples = unsafe { transform.GetOutputStreamInfo(0)? }.dwFlags
            & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
            != 0;
        if !provides_samples {
            bail!("{name} wants output buffers from the caller, which is not done here");
        }

        let generator: IMFMediaEventGenerator = transform
            .cast()
            .with_context(|| format!("{name} is not asynchronous"))?;
        let (sender, events) = std::sync::mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        let pump: IMFAsyncCallback = EventPump {
            generator: generator.clone(),
            sender,
            stopped: stopped.clone(),
        }
        .into();
        unsafe {
            generator.BeginGetEvent(&pump, None)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }

        Ok(Self {
            transform,
            codec,
            events,
            stopped,
            wanted: 0,
            provides_samples,
            refused_keyframe: false,
            sequence_header: None,
            started: Instant::now(),
            name,
            width,
            height,
            _manager: manager,
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Whether the encoder makes a keyframe when asked. One that does not
    /// must be made again: a new encoder starts with a keyframe.
    pub fn makes_keyframes(&self) -> bool {
        self.codec.is_some() && !self.refused_keyframe
    }

    /// Takes output that came after [`encode`](Self::encode) stopped
    /// waiting, without giving the encoder a frame.
    pub fn collect(&mut self) -> anyhow::Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        while self.poll(Duration::ZERO, &mut out)? {}
        Ok(out)
    }

    /// Encodes one NV12 frame. Returns the frames that came out, usually
    /// just this one; a slow encoder's frame comes out of the next call.
    pub fn encode(
        &mut self,
        texture: &ID3D11Texture2D,
        keyframe: bool,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        // Take what already happened, then wait until a frame is wanted.
        while self.poll(Duration::ZERO, &mut out)? {}
        let deadline = Instant::now() + STUCK;
        while self.wanted == 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.poll(left, &mut out)? {
                bail!("{} stopped asking for frames", self.name);
            }
        }

        if keyframe {
            let forced = self.codec.as_ref().is_some_and(|codec| {
                mf::set_codec_u32(codec, "keyframe", &CODECAPI_AVEncVideoForceKeyFrame, 1)
            });
            self.refused_keyframe |= !forced;
        }
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
            let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            // In 100-nanosecond units.
            let now = self.started.elapsed().as_nanos() / 100;
            sample.SetSampleTime(now as i64)?;
            sample.SetSampleDuration(10_000_000 / mf::FRAME_RATE as i64)?;
            self.transform
                .ProcessInput(0, &sample, 0)
                .with_context(|| format!("{} refused a frame", self.name))?;
        }
        self.wanted -= 1;

        let had = out.len();
        let deadline = Instant::now() + OUTPUT_WAIT;
        while out.len() == had {
            let left = deadline.saturating_duration_since(Instant::now());
            if !self.poll(left, &mut out)? {
                break;
            }
        }
        Ok(out)
    }

    /// Handles one event, waiting up to `wait` for it. Returns false if
    /// none came.
    fn poll(&mut self, wait: Duration, out: &mut Vec<Vec<u8>>) -> anyhow::Result<bool> {
        let event = if wait.is_zero() {
            match self.events.try_recv() {
                Ok(event) => event,
                Err(TryRecvError::Empty) => return Ok(false),
                Err(TryRecvError::Disconnected) => bail!("{} stopped sending events", self.name),
            }
        } else {
            match self.events.recv_timeout(wait) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => return Ok(false),
                Err(RecvTimeoutError::Disconnected) => {
                    bail!("{} stopped sending events", self.name)
                }
            }
        };
        match event {
            Event::NeedInput => self.wanted += 1,
            Event::HaveOutput => {
                if let Some(frame) = self.take_output()? {
                    out.push(frame);
                }
            }
            Event::Failed(err) => bail!("{} failed: {err}", self.name),
        }
        Ok(true)
    }

    fn take_output(&mut self) -> anyhow::Result<Option<Vec<u8>>> {
        debug_assert!(self.provides_samples);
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
            Err(err) if err.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
            Err(err) if err.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // The encoder wants its output type confirmed; it then
                // sends another output event.
                unsafe {
                    let output = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &output, 0)?;
                }
                self.sequence_header = None;
                return Ok(None);
            }
            Err(err) => {
                return Err(err).with_context(|| format!("{} gave no output", self.name));
            }
        }
        let sample = sample.context("the encoder gave no sample")?;
        let mut data = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut bytes = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut bytes, None, Some(&mut len))?;
            let data = std::slice::from_raw_parts(bytes, len as usize).to_vec();
            buffer.Unlock()?;
            data
        };
        if h264::is_keyframe(&data) && !h264::has_parameter_sets(&data) {
            let header = self.sequence_header()?;
            data.splice(0..0, header.iter().copied());
        }
        Ok(Some(data))
    }

    /// The SPS and PPS from the output type, for keyframes that lack them.
    fn sequence_header(&mut self) -> anyhow::Result<&[u8]> {
        if self.sequence_header.is_none() {
            let header = unsafe {
                let output = self.transform.GetOutputCurrentType(0)?;
                let size = output
                    .GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)
                    .with_context(|| {
                        format!("{} gives keyframes without SPS and PPS", self.name)
                    })?;
                let mut header = vec![0u8; size as usize];
                output.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)?;
                header
            };
            self.sequence_header = Some(header);
        }
        Ok(self.sequence_header.as_deref().expect("set above"))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Relaxed);
        // Shutting the transform down ends the pending event wait, which
        // lets the event pump go.
        if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
            let _ = unsafe { shutdown.Shutdown() };
        }
    }
}

/// Receives the transform's events and passes them on, then asks for the
/// next one.
#[implement(IMFAsyncCallback)]
struct EventPump {
    generator: IMFMediaEventGenerator,
    sender: Sender<Event>,
    stopped: Arc<AtomicBool>,
}

impl IMFAsyncCallback_Impl for EventPump_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: windows::core::Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        let event = match unsafe { self.generator.EndGetEvent(result.as_ref()) } {
            Ok(event) => event,
            Err(err) => {
                let _ = self.sender.send(Event::Failed(err.to_string()));
                return Ok(());
            }
        };
        let kind = unsafe { event.GetType()? };
        let status = unsafe { event.GetStatus()? };
        let message = if status.is_err() {
            Event::Failed(windows::core::Error::from(status).to_string())
        } else if kind == METransformNeedInput.0 as u32 {
            Event::NeedInput
        } else if kind == METransformHaveOutput.0 as u32 {
            Event::HaveOutput
        } else {
            // Other events (drain and marker) are not used here.
            return self.next();
        };
        if self.sender.send(message).is_err() {
            return Ok(());
        }
        self.next()
    }
}

impl EventPump_Impl {
    fn next(&self) -> windows::core::Result<()> {
        if self.stopped.load(Ordering::Relaxed) {
            return Ok(());
        }
        let callback: IMFAsyncCallback = self.to_interface();
        unsafe { self.generator.BeginGetEvent(&callback, None) }
    }
}

/// The first hardware H.264 encoder for the GPU with `luid`, and its name.
fn find_encoder(luid: LUID) -> anyhow::Result<(IMFTransform, String)> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("no attributes")?;
        let luid_bytes = std::slice::from_raw_parts(
            (&luid as *const LUID).cast::<u8>(),
            std::mem::size_of::<LUID>(),
        );
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid_bytes)?;
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )
        .context("could not list H.264 encoders")?;
    }
    if list.is_null() || count == 0 {
        bail!("this GPU has no hardware H.264 encoder");
    }
    let activates = unsafe { std::slice::from_raw_parts_mut(list, count as usize) };
    let mut found = Err(anyhow::anyhow!("no hardware H.264 encoder would start"));
    for activate in activates.iter_mut() {
        let Some(activate) = activate.take() else {
            continue;
        };
        if found.is_err() {
            // No `?` here: the list must be freed below.
            let name = activate
                .cast()
                .ok()
                .and_then(|a| mf::string_attribute(&a, &MFT_FRIENDLY_NAME_Attribute).ok())
                .unwrap_or_else(|| "hardware H.264 encoder".to_string());
            match unsafe { activate.ActivateObject::<IMFTransform>() } {
                Ok(transform) => found = Ok((transform, name)),
                Err(err) => found = Err(anyhow::anyhow!("{name} would not start: {err}")),
            }
        }
    }
    unsafe { CoTaskMemFree(Some(list as *const _)) };
    found
}
