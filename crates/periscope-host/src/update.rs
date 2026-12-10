//! The host's updates. It asks GitHub for a newer release when it starts
//! and every few hours after.
//!
//! A host someone started by hand only says that there is one: it may be in
//! the middle of a session. The service's host downloads it in the
//! background, and installs it as soon as no viewer is connected, without
//! asking. On Windows it runs as SYSTEM, so the setup needs no administrator
//! prompt. On macOS the new app bundle replaces the old one then, and the
//! host quits so that launchd starts the new version.

use std::path::{Path, PathBuf};

use periscope_update::install::{self, Install, Show, Staged};
use periscope_update::{RECHECK, check_now, current_version};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// A downloaded and checked installer, waiting for no viewer to be
/// connected. Its checksum is checked again before it is used.
pub struct Ready {
    pub version: String,
    staged: Staged,
    target: Install,
}

/// Starts watching for releases on a thread of its own. `install`: download
/// and hand over a newer release (the service's host), rather than only
/// saying it is out. `downloads`: where its setup is saved.
pub fn watch(install: bool, downloads: PathBuf) -> UnboundedReceiver<Ready> {
    let (tx, rx) = unbounded_channel();
    if periscope_update::checks_enabled() {
        let spawned = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || run(install, &downloads, &tx));
        if let Err(err) = spawned {
            eprintln!("could not start looking for updates: {err}");
        }
    }
    rx
}

fn run(install: bool, downloads: &Path, ready: &UnboundedSender<Ready>) {
    let target = install::locate();
    if install && let Ok(target) = &target {
        install::cleanup(target, downloads);
    }
    let mut told = None;
    loop {
        match check_now(&current_version()) {
            Ok(Some(release)) if told.as_ref() != Some(&release.version) => {
                let version = release.version.to_string();
                match (&target, install) {
                    (Ok(target), true) => {
                        match periscope_update::download(&release, target, downloads, |_, _| {}) {
                            Ok(staged) => {
                                println!(
                                    "Downloaded periscope {version}. It installs when no viewer is connected."
                                );
                                let _ = ready.send(Ready {
                                    version,
                                    staged,
                                    target: target.clone(),
                                });
                                return;
                            }
                            // Tried again at the next check.
                            Err(err) => {
                                eprintln!("could not download periscope {version}: {err:#}")
                            }
                        }
                    }
                    (Ok(_), false) => {
                        println!(
                            "periscope {version} is out: {}. `periscope-host --update` installs it.",
                            release.page_url
                        );
                        told = Some(release.version);
                    }
                    (Err(err), _) => {
                        println!("periscope {version} is out: {} ({err})", release.page_url);
                        told = Some(release.version);
                    }
                }
            }
            Ok(_) => {}
            // No network is normal; the service's log notes it.
            Err(err) if install => eprintln!("could not look for updates: {err:#}"),
            Err(_) => {}
        }
        std::thread::sleep(RECHECK);
    }
}

impl Ready {
    /// Installs the update; main calls it only between viewers. On Windows
    /// it runs the setup and waits for it. The setup stops the service,
    /// which ends this process, so returning means the update failed. On
    /// macOS it replaces the app bundle, and the host quits for launchd to
    /// start the new version.
    pub async fn install(self) {
        println!("Installing periscope {}...", self.version);
        let version = self.version.clone();
        let result = tokio::task::spawn_blocking(move || match &self.target {
            Install::Bundle(bundle) => {
                install::replace_bundle(bundle, &self.staged)?;
                println!(
                    "Installed periscope {}. Quitting so that it starts again.",
                    self.version
                );
                std::process::exit(crate::service::RESTART);
            }
            Install::Setup(_) => install::start_setup(&self.staged, Show::Nothing)?
                .wait()
                .map_err(anyhow::Error::from),
        })
        .await;
        match result {
            Ok(Ok(status)) => eprintln!(
                "the installer of periscope {version} ended ({status}) without updating this host"
            ),
            Ok(Err(err)) => eprintln!("could not install periscope {version}: {err:#}"),
            Err(err) => eprintln!("could not install periscope {version}: {err}"),
        }
    }
}
