//! The viewer's updates, as in grit. The host list asks GitHub for a newer
//! release when it opens and when you click Check for updates. Update
//! downloads it, and Restart to update installs it and starts periscope
//! again. On Windows that runs the setup, which asks for administrator
//! rights, and stops and starts the service if it is installed.
//!
//! Everything here blocks, so the window runs it on threads of its own.

use std::sync::Mutex;

use anyhow::Context;
use dg_update::{Release, Setup, Staged};

/// Periscope as the updater knows it (`app-spec.rs`, shared with the host
/// and `cargo xtask dist`).
pub const SPEC: dg_update::AppSpec = include!("../../../app-spec.rs");

/// The checked download that [`restart`] installs, with its checksum, which
/// is checked again then.
static STAGED: Mutex<Option<Staged>> = Mutex::new(None);

/// What the list's footer says about updates.
#[derive(Clone, Debug, Default)]
pub enum State {
    /// Nothing to say: the version is shown.
    #[default]
    Idle,
    Checking,
    /// Only after the user asked.
    Latest,
    /// A newer release this copy can install.
    Available(Release),
    /// A newer release, but this copy was not put in place by the installer,
    /// so the release page is the way to get it.
    Elsewhere(Release),
    Downloading {
        version: String,
        done: u64,
        total: u64,
    },
    /// Downloaded and checked; a restart installs it.
    Ready(String),
    Failed {
        text: String,
        page: Option<String>,
    },
}

/// Asks GitHub. When the user did not ask, no newer release and a failed
/// check both stay quiet: no network is normal.
pub fn check(asked: bool) -> State {
    match dg_update::check(&SPEC) {
        Ok(Some(release)) if dg_update::locate(&SPEC).is_ok() => State::Available(release),
        Ok(Some(release)) => State::Elsewhere(release),
        Ok(None) if asked => State::Latest,
        Err(err) if asked => State::Failed {
            text: format!("Could not check for updates: {err:#}"),
            page: None,
        },
        Ok(None) | Err(_) => State::Idle,
    }
}

/// Downloads `release` and gets it ready for [`restart`]. `progress` gets
/// the bytes so far and the total.
pub fn download(release: &Release, progress: impl FnMut(u64, u64)) -> anyhow::Result<()> {
    let target = dg_update::locate(&SPEC)?;
    let downloads = dg_update::user_downloads();
    dg_update::cleanup(&SPEC, &target, &downloads);
    let staged = dg_update::download(&SPEC, release, &target, &downloads, progress)?;
    *STAGED.lock().unwrap_or_else(|e| e.into_inner()) = Some(staged);
    Ok(())
}

/// Installs the downloaded `version` and starts it. The caller then quits.
pub fn restart(version: &str) -> anyhow::Result<()> {
    let target = dg_update::locate(&SPEC)?;
    let staged = STAGED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|s| s.version == version)
        .with_context(|| format!("Periscope {version} has not been downloaded"))?;
    Ok(dg_update::relaunch(
        &SPEC,
        &target,
        &staged,
        &Setup::default(),
        &[],
    )?)
}

/// For a session started from the command line: says so if there is a newer
/// release, on a thread of its own.
pub fn mention() {
    if !SPEC.checks_enabled() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("updates".into())
        .spawn(|| {
            if let Ok(Some(release)) = dg_update::check(&SPEC) {
                println!(
                    "periscope {} is out. `periscope --update` installs it.",
                    release.version
                );
            }
        });
}
