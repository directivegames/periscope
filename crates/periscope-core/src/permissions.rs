//! What this computer's host may do, for the viewer's list on the same
//! computer.
//!
//! On macOS the host needs Screen Recording to show the screen and
//! Accessibility to send input. The viewer cannot read the system's list
//! of permissions, and an entry there can look switched on yet belong to
//! an older build. So the host asks the system about itself, which never
//! shows a dialog, and keeps the answer in a small file beside its session
//! file (see [`crate::local_session`]). The list reads it and says exactly
//! what is missing.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// The file's name, in the host's status folder.
pub const FILE_NAME: &str = "host-permissions.txt";

/// How often the host checks and writes the file again.
pub const REFRESH_SECS: u64 = 10;

/// After this long without being written, the file is out of date: its
/// host has stopped.
pub const STALE_SECS: u64 = 3 * REFRESH_SECS;

/// What the host may do, as the system told it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Permissions {
    /// Screen Recording: the host can capture the screen.
    pub screen: bool,
    /// Accessibility: the host can send the viewer's input.
    pub input: bool,
    /// When the host checked, in seconds since 1970.
    pub checked: u64,
}

/// A permission the host lacks, and where to give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Missing {
    Screen,
    Input,
}

impl Missing {
    /// Its name in System Settings > Privacy & Security.
    pub fn setting(self) -> &'static str {
        match self {
            Missing::Screen => "Screen Recording",
            Missing::Input => "Accessibility",
        }
    }
}

impl Permissions {
    pub fn to_text(&self) -> String {
        let flag = |on: bool| if on { "1" } else { "0" };
        format!(
            "screen={}\ninput={}\nchecked={}\n",
            flag(self.screen),
            flag(self.input),
            self.checked
        )
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let get = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .with_context(|| format!("no {key} in the host's permissions file"))
        };
        let flag = |key: &str| -> anyhow::Result<bool> {
            match get(key)? {
                "1" => Ok(true),
                "0" => Ok(false),
                other => anyhow::bail!("{key}={other} in the host's permissions file"),
            }
        };
        Ok(Self {
            screen: flag("screen")?,
            input: flag("input")?,
            checked: get("checked")?
                .parse()
                .context("checked in the host's permissions file is not a number")?,
        })
    }

    /// The host has checked lately, so it is still running.
    pub fn is_current(&self, now: u64) -> bool {
        now.saturating_sub(self.checked) <= STALE_SECS
            && self.checked <= now.saturating_add(crate::local_session::FUTURE_SECS)
    }

    /// What is missing, screen first.
    pub fn missing(&self) -> Vec<Missing> {
        let mut missing = Vec::new();
        if !self.screen {
            missing.push(Missing::Screen);
        }
        if !self.input {
            missing.push(Missing::Input);
        }
        missing
    }

    /// What the list says when something is missing. `app` is where
    /// Periscope is, such as /Applications/periscope.app: the system gives
    /// the permissions to the app, for the host inside it.
    pub fn warning(&self, app: &str) -> Option<String> {
        let what = match (self.screen, self.input) {
            (true, true) => return None,
            (false, true) => "cannot record this computer's screen, so viewers see nothing",
            (true, false) => "cannot send input, so viewers can only watch",
            (false, false) => "cannot record the screen or send input",
        };
        let settings = self
            .missing()
            .iter()
            .map(|missing| missing.setting())
            .collect::<Vec<_>>()
            .join(" and ");
        Some(format!(
            "The host on this computer {what}. In System Settings > Privacy & Security > {settings}, remove Periscope if it is listed, then add {app} and switch it on. An entry from an older Periscope does not count, even switched on."
        ))
    }
}

/// Writes the file into `dir`, the host's status folder.
pub fn write(dir: &Path, permissions: &Permissions) -> anyhow::Result<()> {
    crate::local_session::write_file(dir, FILE_NAME, &permissions.to_text())
}

/// The latest current answer in any of `folders`, the ones
/// [`crate::local_session::folders`] gives.
pub fn read(folders: &[PathBuf], now: u64) -> Option<Permissions> {
    folders
        .iter()
        .filter_map(|dir| std::fs::read_to_string(dir.join(FILE_NAME)).ok())
        .filter_map(|text| Permissions::parse(&text).ok())
        .filter(|permissions| permissions.is_current(now))
        .max_by_key(|permissions| permissions.checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permissions(screen: bool, input: bool) -> Permissions {
        Permissions {
            screen,
            input,
            checked: 1_000,
        }
    }

    #[test]
    fn permissions_read_back_as_written() {
        let written = permissions(true, false);
        assert_eq!(Permissions::parse(&written.to_text()).unwrap(), written);
    }

    #[test]
    fn a_file_without_a_field_is_refused() {
        assert!(Permissions::parse("screen=1\nchecked=5\n").is_err());
        assert!(Permissions::parse("screen=yes\ninput=1\nchecked=5\n").is_err());
    }

    #[test]
    fn an_old_file_is_out_of_date() {
        let checked = permissions(true, true);
        assert!(checked.is_current(1_000 + STALE_SECS));
        assert!(!checked.is_current(1_000 + STALE_SECS + 1));
    }

    #[test]
    fn a_file_dated_far_in_the_future_is_out_of_date() {
        let checked = permissions(true, true);
        let future = crate::local_session::FUTURE_SECS;
        assert!(checked.is_current(1_000 - future));
        assert!(!checked.is_current(1_000 - future - 1));
    }

    #[test]
    fn nothing_missing_means_no_warning() {
        assert_eq!(
            permissions(true, true).warning("/Applications/periscope.app"),
            None
        );
    }

    #[test]
    fn the_warning_names_each_missing_setting_and_the_app() {
        let app = "/Applications/periscope.app";
        let input = permissions(true, false).warning(app).unwrap();
        assert!(input.contains("can only watch"));
        assert!(input.contains("> Accessibility,"));
        assert!(input.contains(app));
        let both = permissions(false, false).warning(app).unwrap();
        assert!(both.contains("Screen Recording and Accessibility"));
        assert_eq!(
            permissions(false, false).missing(),
            vec![Missing::Screen, Missing::Input]
        );
    }

    #[test]
    fn the_newest_current_file_wins() {
        let dir =
            std::env::temp_dir().join(format!("periscope-permissions-{}", std::process::id()));
        let (old, new) = (dir.join("old"), dir.join("new"));
        write(&old, &permissions(false, false)).unwrap();
        write(
            &new,
            &Permissions {
                checked: 1_010,
                ..permissions(true, true)
            },
        )
        .unwrap();
        let folders = [old, new];
        assert_eq!(read(&folders, 1_015).map(|p| p.screen), Some(true));
        assert_eq!(read(&folders, 1_010 + STALE_SECS + 1), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
