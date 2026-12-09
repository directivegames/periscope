//! Installing a downloaded release over the running copy.
//!
//! - Windows: the release's setup exe (Inno Setup,
//!   `platform/windows/installer.iss`). Only copies the installer put in
//!   place update themselves. The setup runs without questions after the
//!   program quits; it stops the service while it replaces the files, and
//!   starts it again.
//! - macOS: the release's disk image. It is mounted, `periscope.app` is
//!   copied next to the running bundle with `ditto`, and the running bundle
//!   is renamed aside and replaced in one rename; the old bundle is deleted
//!   on the next start. Any failure puts it back.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use anyhow::{Context, bail};
use sha2::{Digest, Sha256};

/// The installed copy that an update replaces.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// Windows: the folder the installer put the programs in.
    Setup(PathBuf),
    /// macOS: the `.app` bundle.
    Bundle(PathBuf),
}

/// What Inno Setup leaves next to the programs: how an installed copy is
/// told from a bare exe.
const UNINSTALLER: &str = "unins000.exe";

/// Next to the bundle while it is being replaced (macOS).
const STAGING: &str = ".periscope-update";
const OLD_BUNDLE: &str = ".periscope-old.app";

/// Finds the installed copy this process runs from. An error says why it
/// cannot update itself (a development build, a bare exe).
pub fn locate() -> anyhow::Result<Install> {
    let exe = std::env::current_exe().context("could not find this program's path")?;
    let exe = dunce::canonicalize(&exe).unwrap_or(exe);
    locate_from(&exe, |dir| dir.join(UNINSTALLER).is_file())
}

/// `installed(dir)`: the installer put the copy in `dir`.
fn locate_from(exe: &Path, installed: impl Fn(&Path) -> bool) -> anyhow::Result<Install> {
    if cfg!(target_os = "macos") {
        // …/periscope.app/Contents/MacOS/periscope
        let Some(bundle) = exe
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .filter(|b| b.extension().is_some_and(|e| e == "app"))
        else {
            bail!("this copy is not in an app bundle, so it cannot update itself");
        };
        Ok(Install::Bundle(bundle.to_path_buf()))
    } else {
        match exe.parent().filter(|d| installed(d)) {
            Some(dir) => Ok(Install::Setup(dir.to_path_buf())),
            None => {
                bail!("this copy was not put in place by the installer, so it cannot update itself")
            }
        }
    }
}

/// Checks the download against the SHA-256 from `SHA256SUMS.txt`.
pub fn verify(bytes: &[u8], expected_hex: &str) -> anyhow::Result<()> {
    let actual: String = Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !actual.eq_ignore_ascii_case(expected_hex) {
        bail!("the download is damaged (SHA-256 {actual}, expected {expected_hex})");
    }
    Ok(())
}

/// Where the downloaded setup for `version` waits in `downloads`.
fn setup_path(downloads: &Path, version: &str) -> PathBuf {
    downloads.join(format!("periscope-{version}-setup.exe"))
}

/// Installs the release `version` from its downloaded installer. On
/// Windows this saves the setup in `downloads` for [`start_setup`]; on
/// macOS it replaces the bundle from the disk image.
pub fn install(
    target: &Install,
    downloads: &Path,
    version: &str,
    download: &[u8],
) -> anyhow::Result<()> {
    match target {
        Install::Setup(_) => {
            fs::create_dir_all(downloads)
                .with_context(|| format!("could not make {}", downloads.display()))?;
            let path = setup_path(downloads, version);
            fs::write(&path, download).with_context(|| format!("could not save {}", path.display()))
        }
        Install::Bundle(bundle) => install_bundle(bundle, download),
    }
}

/// Deletes what an earlier update left behind. Errors are ignored: the
/// setup that started this process may still be running.
pub fn cleanup(target: &Install, downloads: &Path) {
    match target {
        Install::Setup(_) => {
            for entry in fs::read_dir(downloads).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("periscope-") && name.ends_with("-setup.exe") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
        Install::Bundle(bundle) => {
            if let Some(parent) = bundle.parent() {
                let _ = fs::remove_dir_all(parent.join(OLD_BUNDLE));
                let _ = fs::remove_dir_all(parent.join(STAGING));
            }
        }
    }
}

/// How much of the setup the user sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    /// A progress window, and the administrator prompt.
    Progress,
    /// As `Progress`, and then the setup starts the viewer again.
    Relaunch,
    /// Nothing: for the service, which runs as SYSTEM.
    Nothing,
}

/// Runs the downloaded setup for `version` without waiting for it. It
/// replaces this program, so the caller quits, or waits to be stopped.
pub fn start_setup(downloads: &Path, version: &str, show: Show) -> anyhow::Result<Child> {
    let path = setup_path(downloads, version);
    Command::new(&path)
        .args(setup_args(show))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not start {}", path.display()))
}

/// The setup's command line. It keeps the folder and tasks of the installed
/// copy (Inno Setup reads them from the uninstall entry).
fn setup_args(show: Show) -> Vec<&'static str> {
    let mut args = vec![
        match show {
            Show::Progress | Show::Relaunch => "/SILENT",
            Show::Nothing => "/VERYSILENT",
        },
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/SP-",
    ];
    if show == Show::Relaunch {
        // `Relaunch` in platform/windows/installer.iss.
        args.push("/RELAUNCH=yes");
    }
    args
}

/// Starts the new version of the viewer, after [`install`]; the caller then
/// quits. On Windows this runs the setup, which installs it and then starts
/// the viewer; on macOS the bundle is already replaced.
pub fn relaunch(target: &Install, downloads: &Path, version: &str) -> anyhow::Result<()> {
    match target {
        Install::Setup(_) => start_setup(downloads, version, Show::Relaunch).map(drop),
        Install::Bundle(bundle) => Command::new("open")
            .arg("-n")
            .arg(bundle)
            .spawn()
            .map(drop)
            .context("could not start the new version"),
    }
}

/// Whether the Windows service is installed on this machine. Then it
/// installs updates itself, without asking.
pub fn service_installed() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("sc.exe")
            .args(["query", "periscope"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(windows))]
    false
}

/// Mounts the disk image, copies its app next to `bundle` and swaps it in.
#[cfg(target_os = "macos")]
fn install_bundle(bundle: &Path, dmg: &[u8]) -> anyhow::Result<()> {
    let parent = bundle.parent().context("the app has no parent folder")?;
    let app_name = bundle
        .file_name()
        .context("the app has no name")?
        .to_owned();
    let staging = parent.join(STAGING);
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)
        .with_context(|| format!("could not write to {}", parent.display()))?;
    let result = copy_from_image(dmg, &staging).and_then(|new_app| {
        let old = parent.join(OLD_BUNDLE);
        let _ = fs::remove_dir_all(&old);
        fs::rename(bundle, &old)
            .with_context(|| format!("could not replace {}", bundle.display()))?;
        if let Err(err) = fs::rename(&new_app, parent.join(&app_name)) {
            let _ = fs::rename(&old, bundle);
            return Err(err).with_context(|| format!("could not replace {}", bundle.display()));
        }
        Ok(())
    });
    let _ = fs::remove_dir_all(&staging);
    result
}

/// Copies `periscope.app` from the disk image into `staging`.
#[cfg(target_os = "macos")]
fn copy_from_image(dmg: &[u8], staging: &Path) -> anyhow::Result<PathBuf> {
    let scratch = std::env::temp_dir().join(format!("periscope-update-{}", std::process::id()));
    let _ = fs::remove_dir_all(&scratch);
    let mount = scratch.join("mount");
    fs::create_dir_all(&mount).with_context(|| format!("could not make {}", mount.display()))?;
    let image = scratch.join("update.dmg");
    let result = (|| {
        fs::write(&image, dmg).context("could not save the disk image")?;
        run(Command::new("hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-mountpoint",
            ])
            .arg(&mount)
            .arg(&image))?;
        // ditto keeps permissions, symbolic links and the code signature.
        let copied = run(Command::new("ditto")
            .arg(mount.join("periscope.app"))
            .arg(staging.join("periscope.app")));
        if run(Command::new("hdiutil").arg("detach").arg(&mount)).is_err() {
            let _ = run(Command::new("hdiutil")
                .args(["detach", "-force"])
                .arg(&mount));
        }
        copied
    })();
    let _ = fs::remove_dir_all(&scratch);
    result?;
    let new_app = staging.join("periscope.app");
    if !new_app.join("Contents/Info.plist").is_file() {
        bail!("the disk image has no periscope.app");
    }
    Ok(new_app)
}

#[cfg(not(target_os = "macos"))]
fn install_bundle(_: &Path, _: &[u8]) -> anyhow::Result<()> {
    bail!("app bundles update only on macOS")
}

/// Runs a command; its error output becomes the error.
#[cfg(target_os = "macos")]
fn run(cmd: &mut Command) -> anyhow::Result<()> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd
        .output()
        .with_context(|| format!("could not run {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_must_match_its_sha256() {
        let empty = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert!(verify(b"", empty).is_ok());
        assert!(verify(b"", &empty.to_uppercase()).is_ok());
        assert!(
            verify(b"x", empty)
                .unwrap_err()
                .to_string()
                .contains("damaged")
        );
    }

    #[test]
    fn the_service_runs_the_setup_without_any_window() {
        assert_eq!(
            setup_args(Show::Progress),
            ["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-"]
        );
        assert_eq!(setup_args(Show::Nothing)[0], "/VERYSILENT");
        assert_eq!(setup_args(Show::Relaunch).last(), Some(&"/RELAUNCH=yes"));
    }

    #[test]
    fn only_an_installed_copy_can_update_itself() {
        if cfg!(target_os = "macos") {
            let exe = Path::new("/Applications/periscope.app/Contents/MacOS/periscope-host");
            assert_eq!(
                locate_from(exe, |_| false).unwrap(),
                Install::Bundle("/Applications/periscope.app".into())
            );
            assert!(locate_from(Path::new("/usr/local/bin/periscope"), |_| false).is_err());
        } else {
            let exe = Path::new(r"C:\Program Files\periscope\periscope.exe");
            assert!(
                locate_from(exe, |_| false)
                    .unwrap_err()
                    .to_string()
                    .contains("not put in place by the installer")
            );
            assert_eq!(
                locate_from(exe, |_| true).unwrap(),
                Install::Setup(r"C:\Program Files\periscope".into())
            );
        }
    }

    #[test]
    fn the_setup_is_saved_and_cleaned_up_later() {
        let downloads = tempfile::tempdir().unwrap();
        let target = Install::Setup(downloads.path().to_path_buf());
        install(&target, downloads.path(), "9.9.9", b"setup").unwrap();
        assert_eq!(
            fs::read(setup_path(downloads.path(), "9.9.9")).unwrap(),
            b"setup"
        );
        cleanup(&target, downloads.path());
        assert!(!setup_path(downloads.path(), "9.9.9").exists());
    }

    /// A disk image like the release's, made with hdiutil.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_bundle_is_replaced_from_a_disk_image() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let bundle = dir.join("periscope.app");
        fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        fs::write(bundle.join("Contents/Info.plist"), b"old").unwrap();
        fs::write(bundle.join("Contents/MacOS/periscope"), b"old bin").unwrap();

        let content = dir.join("image");
        let new_app = content.join("periscope.app/Contents/MacOS");
        fs::create_dir_all(&new_app).unwrap();
        fs::write(content.join("periscope.app/Contents/Info.plist"), b"new").unwrap();
        fs::write(new_app.join("periscope"), b"new bin").unwrap();
        fs::set_permissions(new_app.join("periscope"), fs::Permissions::from_mode(0o755)).unwrap();
        let dmg = dir.join("test.dmg");
        run(Command::new("hdiutil")
            .args([
                "create",
                "-volname",
                "periscope test",
                "-fs",
                "HFS+",
                "-format",
                "UDZO",
                "-srcfolder",
            ])
            .arg(&content)
            .arg(&dmg))
        .unwrap();

        let target = Install::Bundle(bundle.clone());
        assert!(install(&target, dir, "9.9.9", b"not a disk image").is_err());
        assert_eq!(
            fs::read(bundle.join("Contents/Info.plist")).unwrap(),
            b"old"
        );

        install(&target, dir, "9.9.9", &fs::read(&dmg).unwrap()).unwrap();
        let bin = bundle.join("Contents/MacOS/periscope");
        assert_eq!(fs::read(&bin).unwrap(), b"new bin");
        let mode = fs::metadata(&bin).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "executable bit");
        assert!(dir.join(OLD_BUNDLE).is_dir());
        assert!(!dir.join(STAGING).exists());
        cleanup(&target, dir);
        assert!(!dir.join(OLD_BUNDLE).exists());
    }
}
