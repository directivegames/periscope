//! VideoToolbox: Apple's hardware H.264 encoder.
//!
//! Set up like the other encoders: constrained baseline, which every
//! viewer's decoder takes, no frame reordering, and low-latency rate
//! control, so each frame comes out as soon as it goes in.

use std::ffi::{c_int, c_void};
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use anyhow::Context;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetH264ParameterSetAtIndex, kCMTimeInvalid,
    kCMVideoCodecType_H264,
};
use objc2_core_video::kCVImageBufferYCbCrMatrix_ITU_R_601_4;
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_YCbCrMatrix, kVTEncodeFrameOptionKey_ForceKeyFrame,
    kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel,
    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};
use periscope_core::h264;

use super::stream::Frame;

/// What the encoder's callback hands back.
#[derive(Default)]
struct Output {
    frames: Vec<Vec<u8>>,
    error: Option<String>,
}

pub struct Encoder {
    session: CFRetained<VTCompressionSession>,
    /// Boxed, so its address, which the callback gets, does not move.
    output: Box<Mutex<Output>>,
    size: (u32, u32),
    count: i64,
}

// SAFETY: a compression session may be used from any thread, and the source
// uses it from one thread at a time.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(width: u32, height: u32) -> anyhow::Result<Self> {
        let output = Box::new(Mutex::new(Output::default()));
        // SAFETY: the dictionaries hold the types VideoToolbox expects, and
        // `output` outlives the session, which is invalidated on drop.
        unsafe {
            let yes: &CFType = CFBoolean::new(true).as_ref();
            let specification = CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
                    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                ],
                &[yes, yes],
            );
            let mut session = ptr::null_mut();
            let status = VTCompressionSession::create(
                None,
                width as i32,
                height as i32,
                kCMVideoCodecType_H264,
                Some(specification.as_opaque()),
                None,
                None,
                Some(on_output),
                ptr::from_ref::<Mutex<Output>>(&output).cast_mut().cast(),
                NonNull::from(&mut session),
            );
            check(status).with_context(|| {
                format!("could not start the hardware H.264 encoder at {width}x{height}")
            })?;
            let session = CFRetained::from_raw(
                NonNull::new(session).context("the hardware H.264 encoder did not start")?,
            );
            let encoder = Self {
                session,
                output,
                size: (width, height),
                count: 0,
            };
            // About 4 bits per pixel per second, as the other encoders use.
            let bitrate = (width as i64 * height as i64 * 4).min(i32::MAX as i64);
            encoder.set(kVTCompressionPropertyKey_RealTime, yes)?;
            encoder.set(
                kVTCompressionPropertyKey_AllowFrameReordering,
                CFBoolean::new(false).as_ref(),
            )?;
            encoder.set(
                kVTCompressionPropertyKey_ProfileLevel,
                kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel.as_ref(),
            )?;
            encoder.set(
                kVTCompressionPropertyKey_AverageBitRate,
                CFNumber::new_i64(bitrate).as_ref(),
            )?;
            encoder.set(
                kVTCompressionPropertyKey_ExpectedFrameRate,
                CFNumber::new_i32(60).as_ref(),
            )?;
            // Keyframes come when a viewer asks for one, and now and then.
            encoder.set(
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                CFNumber::new_i32(600).as_ref(),
            )?;
            encoder.set(
                kVTCompressionPropertyKey_YCbCrMatrix,
                kCVImageBufferYCbCrMatrix_ITU_R_601_4.as_ref(),
            )?;
            check(encoder.session.prepare_to_encode_frames())
                .context("the hardware H.264 encoder is not ready")?;
            Ok(encoder)
        }
    }

    /// SAFETY: `value` must be of the type VideoToolbox expects for `key`.
    unsafe fn set(&self, key: &CFString, value: &CFType) -> anyhow::Result<()> {
        // SAFETY: as the caller promised.
        let status = unsafe { VTSessionSetProperty(self.session.as_ref(), key, Some(value)) };
        check(status).with_context(|| format!("the hardware H.264 encoder refused {key}"))
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Encodes `frame` and waits for it: frames are never queued.
    pub fn encode(&mut self, frame: &Frame, keyframe: bool) -> anyhow::Result<Vec<Vec<u8>>> {
        // SAFETY: the frame is a pixel buffer of the session's size, and the
        // options dictionary holds what VideoToolbox expects.
        unsafe {
            let options = keyframe.then(|| {
                CFDictionary::<CFString, CFType>::from_slices(
                    &[kVTEncodeFrameOptionKey_ForceKeyFrame],
                    &[CFBoolean::new(true).as_ref()],
                )
            });
            let time = CMTime::new(self.count, 60);
            self.count += 1;
            let status = self.session.encode_frame(
                frame.image(),
                time,
                kCMTimeInvalid,
                options.as_ref().map(|options| options.as_opaque()),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            check(status).context("the hardware H.264 encoder refused a frame")?;
            check(self.session.complete_frames(kCMTimeInvalid))
                .context("the hardware H.264 encoder did not finish a frame")?;
        }
        let mut output = self
            .output
            .lock()
            .map_err(|_| anyhow::anyhow!("encoder lock"))?;
        if let Some(error) = output.error.take() {
            anyhow::bail!("{error}");
        }
        Ok(std::mem::take(&mut output.frames))
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: no frame is being encoded: `encode` waits for each.
        unsafe { self.session.invalidate() };
    }
}

fn check(status: i32) -> anyhow::Result<()> {
    anyhow::ensure!(status == 0, "error {status}");
    Ok(())
}

/// VideoToolbox calls this for each encoded frame, on its own thread, while
/// `encode` waits.
unsafe extern "C-unwind" fn on_output(
    output: *mut c_void,
    _frame: *mut c_void,
    status: i32,
    _flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: `output` is the encoder's boxed output, which outlives the
    // session, and `sample` is a valid sample buffer or null.
    let (output, sample) = unsafe { (&*output.cast::<Mutex<Output>>(), sample.as_ref()) };
    let Ok(mut output) = output.lock() else {
        return;
    };
    if status != 0 {
        output.error = Some(format!("the hardware H.264 encoder failed: error {status}"));
        return;
    }
    // No sample means the encoder dropped the frame.
    let Some(sample) = sample else {
        return;
    };
    // SAFETY: VideoToolbox's sample buffers hold H.264 with its format.
    match unsafe { annex_b(sample) } {
        Ok(data) if !data.is_empty() => output.frames.push(data),
        Ok(_) => {}
        Err(err) => output.error = Some(format!("{err:#}")),
    }
}

/// The frame in Annex B, with SPS and PPS in front of a keyframe.
///
/// SAFETY: `sample` must hold H.264 from VideoToolbox.
unsafe fn annex_b(sample: &CMSampleBuffer) -> anyhow::Result<Vec<u8>> {
    // SAFETY: as the caller promised.
    unsafe {
        let Some(block) = sample.data_buffer() else {
            return Ok(Vec::new());
        };
        let length = block.data_length();
        let mut data = vec![0u8; length];
        check(block.copy_data_bytes(0, length, NonNull::from(data.as_mut_slice()).cast()))
            .context("could not read an encoded frame")?;
        let format = sample
            .format_description()
            .context("an encoded frame has no format")?;
        let mut count = 0usize;
        let mut length_size: c_int = 0;
        check(CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
            &format,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &mut count,
            &mut length_size,
        ))
        .context("could not read the H.264 parameter sets")?;
        let frame = h264::annex_b_from_lengths(&data, length_size as usize, &[])?;
        if !h264::is_keyframe(&frame) {
            return Ok(frame);
        }
        let mut sets = Vec::with_capacity(count);
        for index in 0..count {
            let (mut set, mut size) = (ptr::null(), 0usize);
            check(CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                &format,
                index,
                &mut set,
                &mut size,
                ptr::null_mut(),
                ptr::null_mut(),
            ))
            .context("could not read the H.264 parameter sets")?;
            sets.push(std::slice::from_raw_parts(set, size));
        }
        h264::annex_b_from_lengths(&data, length_size as usize, &sets)
    }
}
