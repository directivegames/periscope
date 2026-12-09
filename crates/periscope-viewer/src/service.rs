//! The host service, from the viewer's list: install it, remove it, and see
//! whether it is in order. One module per OS. macOS only for now: on
//! Windows the installer sets up the service.
//!
//! Everything here blocks, so the window runs it on threads of its own.

use periscope_core::service::Installed;

pub use imp::{
    ACCESSIBILITY_SETTINGS, PRIVACY_SETTINGS, app_path, install, offered, read, reinstall, restart,
    uninstall,
};

/// The installed service, as its launchd file says.
#[derive(Clone, Debug)]
pub struct Agent {
    pub installed: Installed,
    /// The host options it was installed with, such as `--view-only`.
    pub host_args: Vec<String>,
}

/// How an action that needs an administrator went.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// The user closed the password dialog. Only macOS asks for one.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Cancelled,
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{Context, bail};
    use periscope_core::launchd::{AGENT_FILE, HELPER_FLAG, LABEL, program_arguments};
    use periscope_core::service::{Installed, parse_version};

    use super::{Agent, Outcome};

    /// System Settings at Privacy & Security > Screen Recording.
    pub const PRIVACY_SETTINGS: &str =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

    /// System Settings at Privacy & Security > Accessibility.
    pub const ACCESSIBILITY_SETTINGS: &str =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

    /// The app this viewer runs from, such as /Applications/periscope.app,
    /// which is what gets the permissions.
    pub fn app_path() -> Option<String> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        exe.ancestors()
            .find(|dir| dir.extension().is_some_and(|ext| ext == "app"))
            .map(|app| app.display().to_string())
    }

    /// The host next to this viewer, which the service would run.
    fn our_host() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
        Some(exe.with_file_name("periscope-host")).filter(|host| host.is_file())
    }

    /// Whether the list offers to install the service: only with the host
    /// next to this viewer, as in the app.
    pub fn offered() -> bool {
        our_host().is_some()
    }

    /// Reads the installed service, or `None` when there is none.
    pub fn read() -> Option<Agent> {
        let text = std::fs::read_to_string(AGENT_FILE).ok()?;
        let Some(args) = program_arguments(&text) else {
            return Some(Agent {
                installed: Installed {
                    program: AGENT_FILE.to_string(),
                    program_exists: false,
                    program_version: None,
                },
                host_args: Vec::new(),
            });
        };
        let program = args[0].clone();
        let program_exists = Path::new(&program).is_file();
        let program_version = program_exists
            .then(|| Command::new(&program).arg("--version").output().ok())
            .flatten()
            .and_then(|out| parse_version(&String::from_utf8_lossy(&out.stdout)));
        let host_args = args
            .into_iter()
            .skip(1)
            .skip_while(|arg| arg == HELPER_FLAG)
            .collect();
        Some(Agent {
            installed: Installed {
                program,
                program_exists,
                program_version,
            },
            host_args,
        })
    }

    pub fn install(host_args: &[String]) -> anyhow::Result<Outcome> {
        let host = host()?;
        let mut install = vec![host, "service".into(), "install".into()];
        install.extend(host_args.iter().cloned());
        as_admin(&[install], "Periscope wants to install the host service.")
    }

    /// Removes the service and installs it again with this viewer's host,
    /// keeping its host options.
    pub fn reinstall(host_args: &[String]) -> anyhow::Result<Outcome> {
        let host = host()?;
        let uninstall = vec![host.clone(), "service".into(), "uninstall".into()];
        let mut install = vec![host, "service".into(), "install".into()];
        install.extend(host_args.iter().cloned());
        as_admin(
            &[uninstall, install],
            "Periscope wants to reinstall the host service.",
        )
    }

    pub fn uninstall() -> anyhow::Result<Outcome> {
        let host = host()?;
        as_admin(
            &[vec![host, "service".into(), "uninstall".into()]],
            "Periscope wants to remove the host service.",
        )
    }

    /// Starts the service's host in this session again, or starts it if
    /// launchd does not run it here. No administrator needed.
    pub fn restart() -> anyhow::Result<()> {
        // SAFETY: getuid cannot fail and has no preconditions.
        let uid = unsafe { libc::getuid() };
        let kicked = Command::new("/bin/launchctl")
            .args(["kickstart", "-k", &format!("gui/{uid}/{LABEL}")])
            .output()
            .context("could not run launchctl")?;
        if kicked.status.success() {
            return Ok(());
        }
        let loaded = Command::new("/bin/launchctl")
            .args(["bootstrap", &format!("gui/{uid}"), AGENT_FILE])
            .output()
            .context("could not run launchctl")?;
        if !loaded.status.success() {
            bail!(
                "could not start the host service: {}",
                String::from_utf8_lossy(&loaded.stderr).trim()
            );
        }
        Ok(())
    }

    fn host() -> anyhow::Result<String> {
        our_host()
            .map(|host| host.to_string_lossy().into_owned())
            .context("periscope-host is not next to this app")
    }

    /// Runs `commands`, one after the other while they work, as root. macOS
    /// asks for an administrator's password in its own dialog.
    fn as_admin(commands: &[Vec<String>], prompt: &str) -> anyhow::Result<Outcome> {
        let script = commands
            .iter()
            .map(|words| words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join(" && ");
        let out = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "do shell script (item 1 of argv) with administrator privileges with prompt (item 2 of argv)",
                "-e",
                "end run",
            ])
            .arg(&script)
            .arg(prompt)
            .output()
            .context("could not run osascript")?;
        if out.status.success() {
            return Ok(Outcome::Done);
        }
        let error = String::from_utf8_lossy(&out.stderr);
        if error.contains("(-128)") {
            return Ok(Outcome::Cancelled);
        }
        bail!("{}", script_error(&error))
    }

    /// Quotes a word for the shell.
    fn quote(word: &str) -> String {
        format!("'{}'", word.replace('\'', r"'\''"))
    }

    /// The error a failed `do shell script` reports, without osascript's
    /// own words around it.
    fn script_error(stderr: &str) -> String {
        let text = stderr.trim();
        let text = text
            .rsplit_once("execution error: ")
            .map_or(text, |(_, rest)| rest);
        let text = text
            .rsplit_once(" (")
            .filter(|(_, code)| code.ends_with(')'))
            .map_or(text, |(message, _)| message);
        text.strip_prefix("periscope-host: ")
            .unwrap_or(text)
            .to_string()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn words_with_quotes_stay_one_word() {
            assert_eq!(quote("plain"), "'plain'");
            assert_eq!(quote("Tom's Mac"), r"'Tom'\''s Mac'");
        }

        #[test]
        fn a_script_error_keeps_only_the_hosts_message() {
            let stderr = "0:120: execution error: periscope-host: the service is installed already; run `sudo periscope-host service uninstall` first (1)\n";
            assert_eq!(
                script_error(stderr),
                "the service is installed already; run `sudo periscope-host service uninstall` first"
            );
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use anyhow::bail;

    use super::{Agent, Outcome};

    pub const PRIVACY_SETTINGS: &str = "";
    pub const ACCESSIBILITY_SETTINGS: &str = "";

    pub fn app_path() -> Option<String> {
        None
    }

    pub fn offered() -> bool {
        false
    }

    pub fn read() -> Option<Agent> {
        None
    }

    pub fn install(_host_args: &[String]) -> anyhow::Result<Outcome> {
        bail!("the installer sets up the service here")
    }

    pub fn reinstall(_host_args: &[String]) -> anyhow::Result<Outcome> {
        bail!("the installer sets up the service here")
    }

    pub fn uninstall() -> anyhow::Result<Outcome> {
        bail!("the installer removes the service here")
    }

    pub fn restart() -> anyhow::Result<()> {
        bail!("the service starts again by itself here")
    }
}
