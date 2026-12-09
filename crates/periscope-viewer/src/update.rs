//! The viewer's updates. It asks GitHub for a newer release when it starts,
//! and the host list's Check for updates button asks again. An installed
//! copy downloads it: on macOS it is installed at once and used the next
//! time, on Windows the setup runs when the viewer closes. Where the
//! Windows service is installed, the service installs updates instead,
//! without asking for administrator rights.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use periscope_update::install::{self, Install, Show};
use periscope_update::{Release, check_now, current_version, download_and_install};

/// A line about updates for the user, and the release's page when they
/// have to get it there.
pub struct Note {
    pub text: String,
    pub page: Option<String>,
}

impl Note {
    fn new(text: String) -> Self {
        Self { text, page: None }
    }
}

impl std::fmt::Display for Note {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.page {
            Some(page) => write!(f, "{} {page}", self.text),
            None => f.write_str(&self.text),
        }
    }
}

pub struct Updates {
    /// The version whose setup is downloaded, once it is.
    ready: Arc<Mutex<Option<String>>>,
    /// A check is running.
    busy: Arc<AtomicBool>,
    downloads: PathBuf,
}

/// Starts looking for a newer release, if this build looks by itself (see
/// `periscope_update::checks_enabled`). `tell` gets a line to show the user.
pub fn start(tell: impl Fn(Note) + Send + 'static) -> Option<Updates> {
    if !periscope_update::checks_enabled() {
        return None;
    }
    let updates = Updates::new();
    updates.check(false, tell);
    Some(updates)
}

impl Updates {
    pub fn new() -> Self {
        Self {
            ready: Arc::default(),
            busy: Arc::default(),
            downloads: periscope_update::user_downloads(),
        }
    }

    /// Looks for a newer release on a thread of its own, and downloads it
    /// if this copy can install it. `tell` gets a line about what it found.
    /// When the user asked, it always says something, and a failed check is
    /// an error; otherwise it stays quiet unless there is a new release, as
    /// no network is normal. Returns false if a check is already running.
    pub fn check(&self, asked: bool, tell: impl Fn(Note) + Send + 'static) -> bool {
        if self.busy.swap(true, Ordering::SeqCst) {
            return false;
        }
        let (ready, busy, dir) = (
            self.ready.clone(),
            self.busy.clone(),
            self.downloads.clone(),
        );
        let spawned = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                let waiting = ready.lock().map(|r| r.clone()).unwrap_or_default();
                let note = match waiting {
                    // Downloading it again would change nothing.
                    Some(version) => Some(Note::new(installs_on_close(&version))),
                    None => match look(&dir) {
                        Ok((note, setup)) => {
                            if let Some(version) = setup
                                && let Ok(mut ready) = ready.lock()
                            {
                                *ready = Some(version);
                            }
                            note
                        }
                        Err(err) => {
                            Some(Note::new(format!("Could not check for updates: {err:#}")))
                        }
                    },
                };
                let note = match note {
                    Some(note) if asked || !note.text.starts_with("Could not check") => Some(note),
                    None if asked => Some(Note::new(format!(
                        "periscope {} is the latest version.",
                        current_version()
                    ))),
                    _ => None,
                };
                busy.store(false, Ordering::SeqCst);
                if let Some(note) = note {
                    tell(note);
                }
            });
        if spawned.is_err() {
            self.busy.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// Runs a downloaded setup, as the viewer quits.
    pub fn finish(self) {
        let Some(version) = self.ready.lock().ok().and_then(|r| r.clone()) else {
            return;
        };
        match install::start_setup(&self.downloads, &version, Show::Progress) {
            Ok(_) => println!("Installing periscope {version}..."),
            Err(err) => eprintln!("could not install periscope {version}: {err:#}"),
        }
    }
}

fn installs_on_close(version: &str) -> String {
    format!("periscope {version} is downloaded. It installs when you close periscope.")
}

/// Checks, and downloads a newer release if this copy can install it.
/// Returns what to tell the user (nothing when this is the latest), and the
/// version of a setup that waits to run.
fn look(downloads: &Path) -> anyhow::Result<(Option<Note>, Option<String>)> {
    let Some(release): Option<Release> = check_now(&current_version())? else {
        return Ok((None, None));
    };
    let version = release.version.to_string();
    let target = match install::locate() {
        Ok(target) => target,
        // A copy the setup did not put in place, such as a build from
        // source, cannot update itself.
        Err(_) => {
            let note = Note {
                text: format!("periscope {version} is out."),
                page: Some(release.page_url),
            };
            return Ok((Some(note), None));
        }
    };
    if install::service_installed() {
        let note = format!("periscope {version} is out; the periscope service installs it.");
        return Ok((Some(Note::new(note)), None));
    }
    install::cleanup(&target, downloads);
    if let Err(err) = download_and_install(&release, &target, downloads) {
        let note = Note {
            text: format!("Could not update to periscope {version}: {err:#}"),
            page: Some(release.page_url),
        };
        return Ok((Some(note), None));
    }
    Ok(match target {
        Install::Setup(_) => (Some(Note::new(installs_on_close(&version))), Some(version)),
        Install::Bundle(_) => (
            Some(Note::new(format!(
                "periscope {version} is installed. It runs the next time you start periscope."
            ))),
            None,
        ),
    })
}
