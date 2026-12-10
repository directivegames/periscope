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

use anyhow::Context;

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

/// Where a host that runs as the person at the screen keeps copies of files
/// from the viewer: in their own temp folder, apart from the viewer's.
pub fn user_clipboard_folder() -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir().join("periscope-host-clipboard");
    prepare_user_folder(&dir)?;
    Ok(dir)
}

/// Makes `dir` if it is missing. A link there is removed first, so files
/// are not written where it points.
fn prepare_user_folder(dir: &Path) -> anyhow::Result<()> {
    if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        // This removes the link, not what it points to.
        std::fs::remove_dir(dir)
            .or_else(|_| std::fs::remove_file(dir))
            .with_context(|| format!("could not remove the link at {}", dir.display()))?;
    }
    std::fs::create_dir_all(dir).with_context(|| format!("could not make {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_user_folder_is_made() {
        let dir = std::env::temp_dir()
            .join(format!("periscope-test-{}", std::process::id()))
            .join("clipboard");
        prepare_user_folder(&dir).unwrap();
        assert!(dir.is_dir());
        // A second time finds it there.
        prepare_user_folder(&dir).unwrap();
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_the_user_folder_is_replaced() {
        let base = std::env::temp_dir().join(format!("periscope-link-test-{}", std::process::id()));
        let target = base.join("target");
        let dir = base.join("clipboard");
        std::fs::create_dir_all(&target).unwrap();
        std::os::unix::fs::symlink(&target, &dir).unwrap();
        prepare_user_folder(&dir).unwrap();
        assert!(
            !std::fs::symlink_metadata(&dir)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(target.is_dir(), "what the link pointed to stays");
        std::fs::remove_dir_all(base).unwrap();
    }
}
