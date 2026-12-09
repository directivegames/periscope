//! The host's updates. It asks GitHub for a newer release when it starts
//! and every few hours after.
//!
//! A host someone started by hand only says that there is one: it may be in
//! the middle of a session. The service's host downloads it and installs it
//! as soon as no viewer is connected, without asking. On Windows it runs as
//! SYSTEM, so the setup needs no administrator prompt. On macOS the new app
//! bundle is in place once downloaded, and the host quits so that launchd
//! starts the new version.

use std::path::{Path, PathBuf};

use periscope_update::install::{self, Install, Show};
use periscope_update::{RECHECK, check_now, current_version, download_and_install};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

/// A downloaded setup, or an app bundle already replaced, waiting for no
/// viewer to be connected.
pub struct Ready {
    pub version: String,
    downloads: PathBuf,
    /// macOS: the bundle is replaced, so only a restart is left.
    bundle: bool,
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
                        match download_and_install(&release, target, downloads, |_, _| {}) {
                            Ok(()) => {
                                println!(
                                    "Downloaded periscope {version}. It installs when no viewer is connected."
                                );
                                let _ = ready.send(Ready {
                                    version,
                                    downloads: downloads.to_path_buf(),
                                    bundle: matches!(target, Install::Bundle(_)),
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
    /// Runs the setup and waits for it. The setup stops the service, which
    /// ends this process, so returning means the update failed. On macOS
    /// the new bundle is in place already, so the host quits for launchd to
    /// start it again.
    pub async fn install(self) {
        if self.bundle {
            println!(
                "Installed periscope {}. Quitting so that it starts again.",
                self.version
            );
            std::process::exit(crate::service::RESTART);
        }
        println!("Installing periscope {}...", self.version);
        let version = self.version.clone();
        let result = tokio::task::spawn_blocking(move || {
            install::start_setup(&self.downloads, &self.version, Show::Nothing)?
                .wait()
                .map_err(anyhow::Error::from)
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
