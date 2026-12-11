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

use dg_update::{Install, Setup, Show, Staged};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// Periscope as the updater knows it (`app-spec.rs`, shared with the
/// viewer and `cargo xtask dist`).
pub const SPEC: dg_update::AppSpec = include!("../../../app-spec.rs");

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
    if SPEC.checks_enabled() {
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
    let target = dg_update::locate(&SPEC);
    if install && let Ok(target) = &target {
        dg_update::cleanup(&SPEC, target, downloads);
    }
    let mut told = None;
    loop {
        match dg_update::check(&SPEC) {
            Ok(Some(release)) if told.as_ref() != Some(&release.version) => {
                let version = release.version.to_string();
                match (&target, install) {
                    (Ok(target), true) => {
                        match dg_update::download(&SPEC, &release, target, downloads, |_, _| {}) {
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
        std::thread::sleep(SPEC.recheck.unwrap_or(dg_update::DEFAULT_RECHECK));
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
        let result = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            // Nothing on screen: on Windows the service runs as SYSTEM.
            let quiet = Setup {
                show: Show::Nothing,
                params: Vec::new(),
            };
            match dg_update::install(&SPEC, &self.target, &self.staged, &quiet)? {
                Some(mut setup) => Ok(setup.wait()?),
                None => {
                    println!(
                        "Installed periscope {}. Quitting so that it starts again.",
                        self.version
                    );
                    std::process::exit(crate::service::RESTART);
                }
            }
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
