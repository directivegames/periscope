//! The software path: the screen in CPU memory, encoded by OpenH264.
//!
//! On Windows the screen comes from DXGI Desktop Duplication, the same as
//! the GPU path, and is read back to memory. On macOS it comes from xcap,
//! which uses ScreenCaptureKit. Works everywhere, but a 4K screen must be
//! shrunk first to keep a usable frame rate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use periscope_core::scale;

use crate::capture::{Encoded, Source};
use crate::encode::H264;

pub struct SoftwareSource {
    grabber: grab::Grabber,
    /// The newest screen image, kept across sessions: a still screen sends
    /// no new images, and a new viewer still needs one.
    last: Option<grab::Image>,
    encoder: Option<H264>,
    max_width: u32,
    /// The viewer's window, which may make the video narrower still.
    window: Option<(u32, u32)>,
}

impl SoftwareSource {
    /// Opens the screen the OS calls `name`.
    pub fn open(name: &str, max_width: u32) -> anyhow::Result<Self> {
        Ok(Self {
            grabber: grab::Grabber::open(name)?,
            last: None,
            encoder: None,
            max_width,
            window: None,
        })
    }
}

impl Source for SoftwareSource {
    fn describe(&self) -> String {
        format!(
            "{}, OpenH264 software encoder, at most {} wide",
            grab::Grabber::NAME,
            self.max_width
        )
    }

    fn start(&mut self) -> anyhow::Result<()> {
        self.grabber.start()
    }

    fn fit_window(&mut self, window: Option<(u32, u32)>) {
        self.window = window;
    }

    fn stop(&mut self) {
        self.grabber.stop();
    }

    fn next(&mut self, want_keyframe: &AtomicBool, wait: Duration) -> anyhow::Result<Vec<Encoded>> {
        let fresh = self.grabber.next(wait, &mut self.last)?;
        // Cleared only once a keyframe is made: there may be no image yet.
        let force_keyframe = want_keyframe.load(Ordering::Relaxed);
        if !fresh && !force_keyframe {
            return Ok(Vec::new());
        }
        let Some(image) = &self.last else {
            return Ok(Vec::new());
        };

        let started = Instant::now();
        let for_window = self
            .window
            .and_then(|window| scale::width_for_window((image.width, image.height), window));
        let limit = scale::narrowest(Some(self.max_width), for_window).unwrap_or(self.max_width);
        let factor = scale::factor_for(image.width, limit);
        let scaled;
        let (pixels, width, height) = if factor > 1 {
            let (mut pixels, width, height) =
                scale::downscale_rgba(&image.pixels, image.width, image.height, factor);
            grab::to_rgba(&mut pixels);
            scaled = pixels;
            (&scaled, width, height)
        } else if grab::BGRA {
            let mut pixels = image.pixels.clone();
            grab::to_rgba(&mut pixels);
            scaled = pixels;
            (&scaled, image.width, image.height)
        } else {
            (&image.pixels, image.width, image.height)
        };
        if self.encoder.as_ref().is_none_or(|e| !e.fits(width, height)) {
            self.encoder = Some(H264::new(width, height)?);
        }
        let encoder = self.encoder.as_mut().expect("set above");
        let (data, keyframe) = encoder.encode(pixels, width, force_keyframe)?;
        if data.is_empty() {
            return Ok(Vec::new());
        }
        if keyframe {
            want_keyframe.store(false, Ordering::Relaxed);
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

/// Windows: our own desktop duplication, read back to memory. xcap's
/// cannot be used here: it duplicates every screen before the one it wants
/// and never lets go of its own, so a second screen fails to open.
#[cfg(windows)]
mod grab {
    use std::time::Duration;

    use crate::gpu::duplication::Duplication;

    /// Images come as BGRA and need [`to_rgba`].
    pub const BGRA: bool = true;

    /// A screen image, four bytes a pixel.
    pub struct Image {
        pub pixels: Vec<u8>,
        pub width: u32,
        pub height: u32,
    }

    pub struct Grabber {
        duplication: Duplication,
    }

    // The D3D11 device is made thread-safe, and the grabber is used by one
    // thread at a time, as with `GpuSource`.
    unsafe impl Send for Grabber {}

    impl Grabber {
        pub const NAME: &str = "DXGI capture";

        pub fn open(name: &str) -> anyhow::Result<Self> {
            Ok(Self {
                duplication: Duplication::open(name, false)?,
            })
        }

        pub fn start(&mut self) -> anyhow::Result<()> {
            Ok(())
        }

        pub fn stop(&mut self) {}

        /// Waits up to `wait` for a new image and puts it in `last`.
        /// Returns whether it did.
        pub fn next(&mut self, wait: Duration, last: &mut Option<Image>) -> anyhow::Result<bool> {
            if !self.duplication.next(wait)? {
                return Ok(false);
            }
            let mut pixels = last.take().map(|i| i.pixels).unwrap_or_default();
            match self.duplication.read(&mut pixels)? {
                Some((width, height)) => {
                    *last = Some(Image {
                        pixels,
                        width,
                        height,
                    });
                    Ok(true)
                }
                None => Ok(false),
            }
        }
    }

    /// Turns BGRA into RGBA in place.
    pub fn to_rgba(pixels: &mut [u8]) {
        for pixel in pixels.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
    }
}

/// macOS: xcap streams frames from ScreenCaptureKit as RGBA.
///
/// xcap's recorder holds a ScreenCaptureKit stream, which may not move
/// between threads. So it lives on a thread of its own, and the grabber
/// only talks to that thread over channels.
#[cfg(not(windows))]
mod grab {
    use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
    use std::thread;
    use std::time::Duration;

    use anyhow::Context;
    use xcap::{Monitor, VideoRecorder, VideoRecorderOptions};

    /// Images come as RGBA already.
    pub const BGRA: bool = false;

    /// A screen image, four bytes a pixel.
    pub struct Image {
        pub pixels: Vec<u8>,
        pub width: u32,
        pub height: u32,
    }

    /// What the grabber asks the recorder's thread to do.
    enum Command {
        Start(Sender<anyhow::Result<()>>),
        Stop,
    }

    /// On macOS xcap's recorder is made once and started again for each
    /// viewer.
    pub struct Grabber {
        commands: Sender<Command>,
        frames: Receiver<xcap::Frame>,
    }

    impl Grabber {
        pub const NAME: &str = "xcap capture";

        pub fn open(name: &str) -> anyhow::Result<Self> {
            let (commands, command_rx) = mpsc::channel();
            let (opened_tx, opened_rx) = mpsc::channel();
            let name = name.to_string();
            thread::Builder::new()
                .name("screen capture".into())
                .spawn(move || match open_recorder(&name) {
                    Ok((recorder, frames)) => {
                        if opened_tx.send(Ok(frames)).is_ok() {
                            run(&recorder, &command_rx);
                        }
                    }
                    Err(err) => {
                        let _ = opened_tx.send(Err(err));
                    }
                })
                .context("could not start the screen capture thread")?;
            let frames = opened_rx
                .recv()
                .context("the screen capture thread stopped")??;
            Ok(Self { commands, frames })
        }

        pub fn start(&mut self) -> anyhow::Result<()> {
            let (reply, started) = mpsc::channel();
            self.commands
                .send(Command::Start(reply))
                .context("the screen capture thread stopped")?;
            started
                .recv()
                .context("the screen capture thread stopped")?
        }

        pub fn stop(&mut self) {
            let _ = self.commands.send(Command::Stop);
        }

        /// Waits up to `wait` for a new image and puts it in `last`.
        /// Returns whether it did.
        pub fn next(&mut self, wait: Duration, last: &mut Option<Image>) -> anyhow::Result<bool> {
            match self.frames.recv_timeout(wait) {
                Ok(frame) => {
                    *last = Some(Image {
                        pixels: frame.raw,
                        width: frame.width,
                        height: frame.height,
                    });
                    Ok(true)
                }
                Err(RecvTimeoutError::Timeout) => Ok(false),
                Err(RecvTimeoutError::Disconnected) => anyhow::bail!("screen capture stopped"),
            }
        }
    }

    /// Opens xcap's recorder for the screen the OS calls `name`.
    fn open_recorder(name: &str) -> anyhow::Result<(VideoRecorder, Receiver<xcap::Frame>)> {
        let monitor = Monitor::all()
            .context("could not list screens")?
            .into_iter()
            .find(|m| m.name().is_ok_and(|n| n == name))
            .with_context(|| format!("screen {name} is gone"))?;
        monitor
            .video_recorder_with_options(VideoRecorderOptions::default().fps(60))
            .context("could not open screen capture")
    }

    /// The recorder's thread: does what the grabber asks until the grabber
    /// is dropped, then drops the recorder here, on its own thread.
    fn run(recorder: &VideoRecorder, commands: &Receiver<Command>) {
        let mut running = false;
        for command in commands {
            match command {
                Command::Start(reply) => {
                    let started = recorder.start().context("could not start screen capture");
                    running = started.is_ok();
                    let _ = reply.send(started);
                }
                Command::Stop => {
                    if running {
                        let _ = recorder.stop();
                        running = false;
                    }
                }
            }
        }
        if running {
            let _ = recorder.stop();
        }
    }

    /// Nothing to do: the image is RGBA already.
    pub fn to_rgba(_pixels: &mut [u8]) {}
}
