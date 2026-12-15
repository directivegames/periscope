//! The host's screens, and where each is on the desktop.

use std::time::{Duration, Instant};

use anyhow::Context;
use periscope_core::wire::ScreenInfo;

/// A screen and its place on the desktop, in the coordinates mouse input
/// uses: physical pixels on Windows (the host is DPI aware), points on macOS.
#[derive(Debug, Clone)]
pub struct Screen {
    pub info: ScreenInfo,
    pub rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// A point given as fractions of the rectangle, in desktop coordinates.
    pub fn point(&self, fx: f32, fy: f32) -> (i32, i32) {
        let x = self.x + (fx.clamp(0.0, 1.0) * self.width.saturating_sub(1) as f32).round() as i32;
        let y = self.y + (fy.clamp(0.0, 1.0) * self.height.saturating_sub(1) as f32).round() as i32;
        (x, y)
    }

    /// A desktop point as fractions of the rectangle, or `None` outside it.
    pub fn fraction(&self, x: i32, y: i32) -> Option<(f32, f32)> {
        let (dx, dy) = (x - self.x, y - self.y);
        let inside = dx >= 0 && dy >= 0 && (dx as u32) < self.width && (dy as u32) < self.height;
        inside.then(|| {
            (
                dx as f32 / self.width.saturating_sub(1).max(1) as f32,
                dy as f32 / self.height.saturating_sub(1).max(1) as f32,
            )
        })
    }
}

/// Every screen, the primary one first and the rest from left to right.
pub fn list() -> anyhow::Result<Vec<Screen>> {
    let mut screens = Vec::new();
    for monitor in xcap::Monitor::all().context("could not list screens")? {
        let rect = Rect {
            x: monitor.x()?,
            y: monitor.y()?,
            width: monitor.width()?,
            height: monitor.height()?,
        };
        screens.push(Screen {
            info: ScreenInfo {
                name: monitor.name()?,
                width: rect.width,
                height: rect.height,
                primary: monitor.is_primary().unwrap_or(false),
            },
            rect,
        });
    }
    anyhow::ensure!(!screens.is_empty(), "no screen found");
    screens.sort_by_key(|s| (!s.info.primary, s.rect.x, s.rect.y));
    Ok(screens)
}

/// Like [`list`], but tries again for up to `wait` while no screen is found,
/// as while a display that was asleep turns on.
pub fn list_within(wait: Duration) -> anyhow::Result<Vec<Screen>> {
    let started = Instant::now();
    loop {
        match list() {
            Err(_) if started.elapsed() < wait => std::thread::sleep(LIST_AGAIN),
            result => return result,
        }
    }
}

/// How often [`list_within`] tries again.
const LIST_AGAIN: Duration = Duration::from_millis(250);

/// Makes the process see physical pixels on every screen, so the desktop
/// coordinates of capture, cursor and input agree. Must run before any
/// window or screen call.
#[cfg(windows)]
pub fn set_dpi_aware() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    // Fails only if it was set already, which is just as good.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

#[cfg(not(windows))]
pub fn set_dpi_aware() {}

/// Keeps the host out of the Dock and the app switcher. On macOS it sits in
/// Periscope.app, so the system would show it as a second Periscope that
/// bounces each time the service starts it. Must run on the main thread,
/// before anything else uses AppKit.
#[cfg(target_os = "macos")]
pub fn stay_out_of_dock() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let Some(main_thread) = MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(main_thread);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
}

#[cfg(not(target_os = "macos"))]
pub fn stay_out_of_dock() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractions_map_to_the_screen_and_back() {
        let rect = Rect {
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
        };
        assert_eq!(rect.point(0.0, 0.0), (-1920, 0));
        assert_eq!(rect.point(1.0, 1.0), (-1, 1079));
        assert_eq!(rect.point(2.0, -1.0), (-1, 0));
        assert_eq!(rect.fraction(-1, 1079), Some((1.0, 1.0)));
        assert_eq!(rect.fraction(0, 0), None);
        let (fx, fy) = rect.fraction(-960, 540).unwrap();
        assert_eq!(rect.point(fx, fy), (-960, 540));
    }
}
