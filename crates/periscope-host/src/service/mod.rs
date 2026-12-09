//! Running the host as a service, so it starts by itself and also reaches
//! the lock screen or login window. One module per OS:
//!
//! - Windows: a service that starts the host as SYSTEM in the console
//!   session (`windows`).
//! - macOS: a launchd agent that runs the host at the login window and in
//!   each administrator's session (`macos`).
//!
//! Each has `command` for `periscope-host service`, and these for the host
//! the service starts, which runs with `--service-helper`: `data_dir`,
//! `prepare_helper`, `clipboard_folder` and `request_ctrl_alt_del`.

use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{clipboard_folder, command, data_dir, prepare_helper, request_ctrl_alt_del};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{clipboard_folder, command, data_dir, prepare_helper, request_ctrl_alt_del};

#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;
#[cfg(not(any(windows, target_os = "macos")))]
pub use unsupported::{clipboard_folder, command, data_dir, prepare_helper, request_ctrl_alt_del};

/// The exit code the service's host quits with to be started again: after
/// an update, and on macOS when its session loses the screen. launchd
/// starts it again after any failure; this one says it was on purpose.
pub const RESTART: i32 = 75;

/// Where the service's host writes its pairing code, for `service code`.
pub fn code_file(dir: &Path) -> PathBuf {
    dir.join("pairing-code.txt")
}
