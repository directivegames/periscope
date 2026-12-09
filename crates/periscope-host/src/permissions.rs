//! Tells the viewer on this computer what the host may do: see
//! [`periscope_core::permissions`]. Only macOS asks for permissions, so
//! elsewhere there is nothing to tell. One module per OS.

use std::path::PathBuf;
use std::time::Duration;

use periscope_core::permissions::{self, Permissions, REFRESH_SECS};

/// Checks now and every few seconds, and writes the answer into `folder`,
/// the host's status folder, for as long as the host runs.
pub fn report(folder: PathBuf) {
    if imp::check(0).is_none() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("permissions".into())
        .spawn(move || {
            loop {
                if let Some(checked) = imp::check(crate::unix_now())
                    && let Err(err) = permissions::write(&folder, &checked)
                {
                    eprintln!("could not write the permissions file: {err:#}");
                }
                std::thread::sleep(Duration::from_secs(REFRESH_SECS));
            }
        });
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Permissions;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPreflightScreenCaptureAccess() -> bool;
    }

    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn AXIsProcessTrusted() -> bool;
    }

    /// Neither call ever asks the user. macOS may tell a running process
    /// about a change only when it starts again.
    pub fn check(now: u64) -> Option<Permissions> {
        // SAFETY: both take no arguments and may be called from any thread.
        let (screen, input) = unsafe { (CGPreflightScreenCaptureAccess(), AXIsProcessTrusted()) };
        Some(Permissions {
            screen,
            input,
            checked: now,
        })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Permissions;

    pub fn check(_now: u64) -> Option<Permissions> {
        None
    }
}
