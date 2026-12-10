//! ScreenCaptureKit: the screen as NV12 pixel buffers in GPU memory.

use std::ffi::c_void;
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use anyhow::Context;
use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::{CFDictionary, CFNumber, CFRetained};
use objc2_core_graphics::kCGDisplayStreamYCbCrMatrix_ITU_R_601_4;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSArray, NSError, NSObject};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType, SCWindow,
};
use periscope_core::scale;

/// How long to wait for ScreenCaptureKit to answer.
const WAIT: Duration = Duration::from_secs(5);

/// One screen image: NV12, limited range, BT.601, as both ends expect
/// (see `periscope_core::yuv`).
pub struct Frame(CFRetained<CVImageBuffer>);

// SAFETY: ScreenCaptureKit hands the buffer over and does not write to it
// again, and a pixel buffer may be read from any thread.
unsafe impl Send for Frame {}

impl Frame {
    pub fn size(&self) -> (u32, u32) {
        (
            CVPixelBufferGetWidth(&self.0) as u32,
            CVPixelBufferGetHeight(&self.0) as u32,
        )
    }

    pub fn image(&self) -> &CVImageBuffer {
        &self.0
    }
}

/// The newest image, which the encoder takes. A newer one replaces an
/// image not taken yet: frames are never queued.
#[derive(Default)]
struct Latest {
    frame: Mutex<Option<Frame>>,
    ready: Condvar,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "PeriscopeStreamOutput"]
    #[ivars = Arc<Latest>]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        #[allow(non_snake_case)]
        unsafe fn stream_didOutputSampleBuffer_ofType(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            of_type: SCStreamOutputType,
        ) {
            if of_type != SCStreamOutputType::Screen || !is_new_image(sample) {
                return;
            }
            // SAFETY: a screen sample buffer holds a pixel buffer.
            let Some(image) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            let latest = self.ivars();
            if let Ok(mut frame) = latest.frame.lock() {
                *frame = Some(Frame(image));
                latest.ready.notify_one();
            }
        }
    }
);

impl Output {
    fn new(latest: Arc<Latest>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(latest);
        // SAFETY: NSObject's init.
        unsafe { msg_send![super(this), init] }
    }
}

/// ScreenCaptureKit also sends a sample when nothing changed. Only a
/// complete frame has a new image.
fn is_new_image(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the attachments of a screen sample are dictionaries, and the
    // status in them is a number.
    unsafe {
        let Some(attachments) = sample.sample_attachments_array(false) else {
            return false;
        };
        if attachments.count() < 1 {
            return false;
        }
        let info = attachments.value_at_index(0).cast::<CFDictionary>();
        let Some(info) = info.as_ref() else {
            return false;
        };
        let key: *const _ = SCStreamFrameInfoStatus;
        let status = info.value(key.cast::<c_void>()).cast::<CFNumber>();
        status
            .as_ref()
            .and_then(|status| status.as_i64())
            .is_some_and(|status| status == SCFrameStatus::Complete.0 as i64)
    }
}

/// A ScreenCaptureKit stream of one screen, made once and started again for
/// each viewer.
pub struct Stream {
    stream: Retained<SCStream>,
    _output: Retained<Output>,
    _queue: DispatchRetained<DispatchQueue>,
    latest: Arc<Latest>,
    size: (u32, u32),
    screen_size: (u32, u32),
    max_width: Option<u32>,
}

// SAFETY: SCStream's methods may be called from any thread; the source is
// used by one thread at a time.
unsafe impl Send for Stream {}

impl Stream {
    /// Opens the screen the OS calls `name`, scaled to fit `max_width` and
    /// H.264. Fails without Screen Recording permission.
    pub fn open(name: &str, max_width: Option<u32>) -> anyhow::Result<Self> {
        let monitor = xcap::Monitor::all()
            .context("could not list screens")?
            .into_iter()
            .find(|m| m.name().is_ok_and(|n| n == name))
            .with_context(|| format!("screen {name} is gone"))?;
        let id = monitor.id().context("could not read the screen's id")?;
        let scale_factor = monitor.scale_factor().unwrap_or(1.0).max(1.0);
        let pixels = |points: u32| (points as f32 * scale_factor).round() as u32;
        let screen_size = (
            pixels(
                monitor
                    .width()
                    .context("could not read the screen's width")?,
            ),
            pixels(
                monitor
                    .height()
                    .context("could not read the screen's height")?,
            ),
        );
        let size = scale::fit_h264(screen_size.0, screen_size.1, max_width);

        let content = shareable_content()?;
        // SAFETY: plain ScreenCaptureKit calls on objects it gave us.
        unsafe {
            let display = content
                .displays()
                .iter()
                .find(|display| display.displayID() == id)
                .with_context(|| format!("ScreenCaptureKit does not offer screen {name}"))?;
            // Our own windows, such as the pairing code, stay out of the picture.
            let own_pid = std::process::id() as i32;
            let own: Vec<Retained<SCWindow>> = content
                .windows()
                .iter()
                .filter(|window| {
                    window
                        .owningApplication()
                        .is_some_and(|app| app.processID() == own_pid)
                })
                .collect();
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::from_retained_slice(&own),
            );

            let configuration = configuration(size);
            let latest = Arc::new(Latest::default());
            let output = Output::new(latest.clone());
            let queue = DispatchQueue::new("periscope screen", DispatchQueueAttr::SERIAL);
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &configuration,
                None,
            );
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|err| message(&err))
                .context("could not open screen capture")?;
            Ok(Self {
                stream,
                _output: output,
                _queue: queue,
                latest,
                size,
                screen_size,
                max_width,
            })
        }
    }

    /// Makes the images fit a viewer window of `window` pixels, or the
    /// screen if `None`. The window server scales them, so this costs
    /// nothing; images of the new size follow shortly.
    pub fn fit_window(&mut self, window: Option<(u32, u32)>) -> anyhow::Result<()> {
        let (screen_w, screen_h) = self.screen_size;
        let limit = scale::narrowest(
            self.max_width,
            window.and_then(|window| scale::width_for_window(self.screen_size, window)),
        );
        let size = scale::fit_h264(screen_w, screen_h, limit);
        if size == self.size {
            return Ok(());
        }
        let (tx, rx) = sync_channel(1);
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes a valid error or null.
            let _ = tx.send(unsafe { error.as_ref() }.map(message));
        });
        // SAFETY: the handler lives until it is called.
        unsafe {
            self.stream
                .updateConfiguration_completionHandler(&configuration(size), Some(&handler))
        };
        match rx.recv_timeout(WAIT) {
            Ok(None) => {}
            Ok(Some(err)) => return Err(err).context("could not change the capture size"),
            Err(_) => anyhow::bail!("the capture size did not change in time"),
        }
        self.size = size;
        Ok(())
    }

    /// The size of the images.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The screen's own size in pixels.
    pub fn screen_size(&self) -> (u32, u32) {
        self.screen_size
    }

    pub fn start(&self) -> anyhow::Result<()> {
        let (tx, rx) = sync_channel(1);
        let handler = RcBlock::new(move |error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes a valid error or null.
            let _ = tx.send(unsafe { error.as_ref() }.map(message));
        });
        // SAFETY: the handler lives until it is called.
        unsafe {
            self.stream
                .startCaptureWithCompletionHandler(Some(&handler))
        };
        match rx.recv_timeout(WAIT) {
            Ok(None) => Ok(()),
            Ok(Some(err)) => Err(err).context("could not start screen capture"),
            Err(_) => anyhow::bail!("screen capture did not start in time"),
        }
    }

    pub fn stop(&self) {
        let (tx, rx) = sync_channel(1);
        let handler = RcBlock::new(move |_: *mut NSError| {
            let _ = tx.send(());
        });
        // SAFETY: the handler lives until it is called.
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&handler)) };
        let _ = rx.recv_timeout(WAIT);
    }

    /// Waits up to `wait` for a new image.
    pub fn next(&self, wait: Duration) -> Option<Frame> {
        let frame = self.latest.frame.lock().ok()?;
        let (mut frame, _) = self
            .latest
            .ready
            .wait_timeout_while(frame, wait, |frame| frame.is_none())
            .ok()?;
        frame.take()
    }
}

/// How the stream captures: NV12 at `size`, with the pointer, at up to
/// 60 fps.
fn configuration(size: (u32, u32)) -> Retained<SCStreamConfiguration> {
    // SAFETY: plain setters on a new configuration.
    unsafe {
        let configuration = SCStreamConfiguration::new();
        configuration.setWidth(size.0 as usize);
        configuration.setHeight(size.1 as usize);
        configuration.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
        configuration.setColorMatrix(kCGDisplayStreamYCbCrMatrix_ITU_R_601_4);
        configuration.setShowsCursor(true);
        configuration.setQueueDepth(3);
        configuration.setMinimumFrameInterval(CMTime::new(1, 60));
        configuration
    }
}

fn message(error: &NSError) -> anyhow::Error {
    anyhow::anyhow!("{}", error.localizedDescription())
}

/// The screens and windows ScreenCaptureKit may capture. It answers only
/// through a callback, so this waits for it.
fn shareable_content() -> anyhow::Result<Retained<SCShareableContent>> {
    let (tx, rx) = sync_channel(1);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes valid objects or null.
            let result = match unsafe { (Retained::retain(content), error.as_ref()) } {
                (Some(content), None) => Ok(content),
                (_, Some(error)) => Err(message(error)),
                (None, None) => Err(anyhow::anyhow!("no screens")),
            };
            let _ = tx.send(result);
        },
    );
    // SAFETY: the handler lives until it is called.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    rx.recv_timeout(WAIT)
        .context("ScreenCaptureKit did not list the screens in time")?
        .context("ScreenCaptureKit could not list the screens")
}
