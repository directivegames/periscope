//! Other systems have no service.

use std::path::{Path, PathBuf};

use anyhow::bail;

pub fn command(_args: &[String]) -> anyhow::Result<()> {
    bail!("`periscope-host service` is for Windows and macOS")
}

pub fn data_dir() -> PathBuf {
    std::env::temp_dir().join("periscope")
}

pub fn prepare_helper(_dir: &Path) -> anyhow::Result<bool> {
    bail!("--service-helper is only for the service, on Windows and macOS")
}

pub fn clipboard_folder() -> PathBuf {
    std::env::temp_dir().join("periscope-clipboard")
}

pub fn request_ctrl_alt_del(_service_helper: bool) -> anyhow::Result<()> {
    bail!("Ctrl+Alt+Del is only for Windows hosts")
}
