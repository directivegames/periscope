//! The viewer's updates. It asks GitHub for a newer release when it starts.
//! An installed copy downloads it: on macOS it is installed at once and
//! used the next time, on Windows the setup runs when the viewer closes.
//! Where the Windows service is installed, the service installs updates
//! instead, without asking for administrator rights.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use periscope_update::install::{self, Install, Show};
use periscope_update::{Release, check_now, current_version, download_and_install};

pub struct Updates {
    /// The version whose setup is downloaded, once it is.
    ready: Receiver<String>,
    downloads: PathBuf,
}

/// Starts looking for a newer release on a thread of its own.
pub fn start() -> Option<Updates> {
    if !periscope_update::checks_enabled() {
        return None;
    }
    let downloads = periscope_update::user_downloads();
    let (tx, ready) = mpsc::channel();
    let dir = downloads.clone();
    std::thread::Builder::new()
        .name("updates".into())
        .spawn(move || {
            if let Some(version) = look(&dir) {
                let _ = tx.send(version);
            }
        })
        .ok()?;
    Some(Updates { ready, downloads })
}

/// Checks, and downloads a newer release if this copy can install it.
/// Returns the version of a setup that waits to run. A failed check stays
/// quiet: no network is normal.
fn look(downloads: &std::path::Path) -> Option<String> {
    let release: Release = check_now(&current_version()).ok()??;
    let version = release.version.to_string();
    let target = match install::locate() {
        Ok(target) => target,
        Err(err) => {
            println!("periscope {version} is out: {} ({err})", release.page_url);
            return None;
        }
    };
    if install::service_installed() {
        println!("periscope {version} is out; the periscope service installs it.");
        return None;
    }
    install::cleanup(&target, downloads);
    if let Err(err) = download_and_install(&release, &target, downloads) {
        eprintln!("could not update to periscope {version}: {err:#}");
        return None;
    }
    match target {
        Install::Setup(_) => {
            println!("Downloaded periscope {version}. It installs when you close the viewer.");
            Some(version)
        }
        Install::Bundle(_) => {
            println!("Installed periscope {version}. It runs the next time you start periscope.");
            None
        }
    }
}

impl Updates {
    /// Runs a downloaded setup, as the viewer quits.
    pub fn finish(self) {
        let Ok(version) = self.ready.try_recv() else {
            return;
        };
        match install::start_setup(&self.downloads, &version, Show::Progress) {
            Ok(_) => println!("Installing periscope {version}..."),
            Err(err) => eprintln!("could not install periscope {version}: {err:#}"),
        }
    }
}
