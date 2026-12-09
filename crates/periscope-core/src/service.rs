//! Whether this computer's host service is in order, as the viewer's list
//! sees it, and what to tell the user when it is not.
//!
//! The viewer gathers the facts: what the service runs, that program's
//! version, and the version the running host announces on the network.
//! This decides what they mean.

/// What the viewer knows about the installed service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// The program the service runs.
    pub program: String,
    pub program_exists: bool,
    /// What the program says with `--version`, if it said.
    pub program_version: Option<String>,
}

/// The service's state, for the list to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Not installed.
    NotInstalled,
    /// Installed, and its host runs this version.
    Running,
    /// Installed, but its host has not shown up on the network yet. Too
    /// early to say more.
    Starting,
    /// Installed, but the program it runs is gone.
    ProgramMissing { program: String },
    /// Installed, but it runs another version of Periscope than this one.
    OtherVersion { program: String, version: String },
    /// Installed and up to date, but the host that runs is older: it has
    /// not started again since the update.
    NotRestarted { running: String },
    /// Installed, but no host shows up on the network.
    NotRunning,
}

/// Decides the service's state. `installed`: `None` when it is not.
/// `ours`: this viewer's version. `running`: the version this computer's
/// service host announces, if it is on the network. `waited`: whether the
/// list has looked long enough for a running host to show up.
pub fn status(
    installed: Option<&Installed>,
    ours: &str,
    running: Option<&str>,
    waited: bool,
) -> Status {
    let Some(installed) = installed else {
        return Status::NotInstalled;
    };
    if !installed.program_exists {
        return Status::ProgramMissing {
            program: installed.program.clone(),
        };
    }
    if let Some(version) = &installed.program_version
        && version != ours
    {
        return Status::OtherVersion {
            program: installed.program.clone(),
            version: version.clone(),
        };
    }
    match running {
        Some(running) if running != ours => Status::NotRestarted {
            running: running.to_string(),
        },
        Some(_) => Status::Running,
        None if waited => Status::NotRunning,
        None => Status::Starting,
    }
}

impl Status {
    /// What to warn about, or `None` when there is nothing wrong.
    pub fn warning(&self, ours: &str) -> Option<String> {
        match self {
            Status::NotInstalled | Status::Running | Status::Starting => None,
            Status::ProgramMissing { program } => Some(format!(
                "The host service runs {program}, which is gone, so this computer cannot be reached. Reinstall the service."
            )),
            Status::OtherVersion { program, version } => Some(format!(
                "The host service runs Periscope {version}, from {program}, and this app is {ours}. Reinstall the service to run this one."
            )),
            Status::NotRestarted { running } => Some(format!(
                "The host service still runs Periscope {running}. It starts {ours} by itself when no viewer is connected, or restart it now."
            )),
            Status::NotRunning => Some(
                "The host service is installed but is not running. It may be waiting for Screen Recording permission: allow periscope-host in System Settings > Privacy & Security. After an update, remove it there and add it again."
                    .to_string(),
            ),
        }
    }
}

/// The version in what `periscope-host --version` prints.
pub fn parse_version(output: &str) -> Option<String> {
    let mut words = output.split_whitespace();
    (words.next()? == "periscope-host").then_some(())?;
    words.next().map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(version: &str) -> Installed {
        Installed {
            program: "/Applications/periscope.app/Contents/MacOS/periscope-host".into(),
            program_exists: true,
            program_version: Some(version.into()),
        }
    }

    #[test]
    fn no_service_is_not_installed() {
        assert_eq!(status(None, "0.3.0", None, true), Status::NotInstalled);
        assert_eq!(Status::NotInstalled.warning("0.3.0"), None);
    }

    #[test]
    fn a_service_whose_program_is_gone_is_missing() {
        let gone = Installed {
            program_exists: false,
            program_version: None,
            ..installed("0.3.0")
        };
        let status = status(Some(&gone), "0.3.0", None, true);
        assert!(matches!(status, Status::ProgramMissing { .. }));
        assert!(status.warning("0.3.0").unwrap().contains("Reinstall"));
    }

    #[test]
    fn a_service_that_runs_another_version_is_outdated() {
        let status = status(Some(&installed("0.2.4")), "0.3.0", Some("0.2.4"), true);
        assert_eq!(
            status,
            Status::OtherVersion {
                program: "/Applications/periscope.app/Contents/MacOS/periscope-host".into(),
                version: "0.2.4".into(),
            }
        );
        let warning = status.warning("0.3.0").unwrap();
        assert!(warning.contains("0.2.4") && warning.contains("0.3.0"));
    }

    #[test]
    fn an_updated_service_that_has_not_restarted_says_so() {
        let status = status(Some(&installed("0.3.0")), "0.3.0", Some("0.2.4"), true);
        assert_eq!(
            status,
            Status::NotRestarted {
                running: "0.2.4".into()
            }
        );
    }

    #[test]
    fn a_service_on_the_network_with_this_version_is_fine() {
        let status = status(Some(&installed("0.3.0")), "0.3.0", Some("0.3.0"), true);
        assert_eq!(status, Status::Running);
        assert_eq!(status.warning("0.3.0"), None);
    }

    #[test]
    fn a_service_not_on_the_network_is_not_running_only_after_a_wait() {
        let installed = installed("0.3.0");
        assert_eq!(
            status(Some(&installed), "0.3.0", None, false),
            Status::Starting
        );
        assert_eq!(
            status(Some(&installed), "0.3.0", None, true),
            Status::NotRunning
        );
    }

    #[test]
    fn a_program_that_would_not_say_its_version_is_not_called_outdated() {
        let quiet = Installed {
            program_version: None,
            ..installed("0.3.0")
        };
        assert_eq!(
            status(Some(&quiet), "0.3.0", Some("0.3.0"), true),
            Status::Running
        );
    }

    #[test]
    fn the_version_comes_from_the_hosts_version_line() {
        assert_eq!(
            parse_version("periscope-host 0.3.0\n"),
            Some("0.3.0".to_string())
        );
        assert_eq!(parse_version("something else 1.0"), None);
        assert_eq!(parse_version(""), None);
    }
}
