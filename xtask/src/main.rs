//! Packaging commands, run as `cargo xtask <command>` (alias in
//! `.cargo/config.toml`).
//!
//! ```text
//! cargo xtask dist [--no-installer]
//! ```

use std::path::{Path, PathBuf};
use std::process::Command;

const USAGE: &str = "\
Usage:
  cargo xtask dist [--no-installer]
      Build the release installer for this platform in target/dist/ from the
      files staged in target/dist/<name>/:
      Windows: periscope.exe and periscope-host.exe; macOS: periscope.app
      with both programs (via platform/macos/bundle.sh, for Apple
      silicon only). Both with README.txt.
      The installer: Windows <name>-setup.exe (Inno Setup 6,
      platform/windows/installer.iss), macOS <name>.dmg (hdiutil).
      --no-installer stops after staging.

Environment (dist):
  ISCC             Windows: path of Inno Setup's ISCC.exe (default: found in
                   the usual install folders or on PATH)
  PERISCOPE_SIGN   Windows: command that signs one file, run on each exe and
                   on the installer with the file appended, e.g.
                   signtool sign /fd SHA256 /sha1 <thumbprint> /tr <url> /td SHA256
  SIGN_IDENTITY    macOS: codesign identity (default ad hoc), see bundle.sh
  APPLE_ID, APPLE_TEAM_ID, APPLE_APP_SPECIFIC_PASSWORD
                   macOS: with a Developer ID identity, Apple notarizes the
                   app and the disk image, and the ticket is stapled to both";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("dist") => dist(&args[1..]),
        Some("-h" | "--help") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other}\n\n{USAGE}")),
    };
    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

/// What a platform build hands to staging: the package name and the files
/// to copy into it (from, path in the package).
struct Build {
    name: String,
    files: Vec<(PathBuf, PathBuf)>,
}

fn dist(args: &[String]) -> Result<(), String> {
    let mut no_installer = false;
    for a in args {
        match a.as_str() {
            "--no-installer" => no_installer = true,
            other => return Err(format!("unknown option {other}\n\n{USAGE}")),
        }
    }
    let root = root();
    let version = version(&root)?;
    let dist = root.join("target").join("dist");

    let build = if cfg!(windows) {
        build_windows(&root, &version)?
    } else if cfg!(target_os = "macos") {
        build_macos(&root, &version)?
    } else {
        return Err("dist supports Windows and macOS".into());
    };

    // Stage: target/dist/<name>/ holds everything that goes in the installer.
    let stage = dist.join(&build.name);
    if stage.exists() {
        std::fs::remove_dir_all(&stage).map_err(|e| format!("{}: {e}", stage.display()))?;
    }
    std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    for (from, to) in &build.files {
        copy_tree(from, &stage.join(to))?;
    }
    let readme = if cfg!(windows) {
        "platform/windows/README.txt"
    } else {
        "platform/macos/README.txt"
    };
    let text = std::fs::read_to_string(root.join(readme)).map_err(|e| format!("{readme}: {e}"))?;
    let text = text.replace("@VERSION@", &version);
    // Notepad and TextEdit both read either line ending; Windows users expect CRLF.
    let text = if cfg!(windows) {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text
    };
    std::fs::write(stage.join("README.txt"), text).map_err(|e| format!("README.txt: {e}"))?;
    if cfg!(windows) {
        for exe in EXES {
            sign_windows(&stage.join(exe))?;
        }
    }
    list_stage(&stage)?;

    if no_installer {
        return Ok(());
    }
    let installer = if cfg!(windows) {
        windows_installer(&root, &version, &stage, &dist)?
    } else {
        macos_dmg(&version, &stage, &dist)?
    };
    let size = std::fs::metadata(&installer).map(|m| m.len()).unwrap_or(0);
    println!("\n{}: {:.1} MB", installer.display(), size as f64 / 1e6);
    Ok(())
}

fn cargo() -> String {
    std::env::var("CARGO").unwrap_or_else(|_| "cargo".into())
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace root")
        .to_path_buf()
}

/// `version` from `[workspace.package]` in Cargo.toml.
fn version(root: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(root.join("Cargo.toml")).map_err(|e| e.to_string())?;
    text.split("[workspace.package]")
        .nth(1)
        .and_then(|section| {
            section
                .lines()
                .take_while(|l| !l.starts_with('['))
                .find_map(|l| l.strip_prefix("version = \""))
        })
        .and_then(|v| v.strip_suffix('"'))
        .map(str::to_string)
        .ok_or_else(|| "no version in [workspace.package] of Cargo.toml".into())
}

fn run(cmd: &mut Command) -> Result<(), String> {
    println!("> {cmd:?}");
    let status = cmd
        .status()
        .map_err(|e| format!("cannot run {:?}: {e}", cmd.get_program()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{:?} failed: {status}", cmd.get_program()))
    }
}

fn file_name(path: &Path) -> Result<&str, String> {
    path.file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("no file name in {}", path.display()))
}

/// Tells the programs at build time that they are a release: only these
/// look for updates.
const DIST: &str = "PERISCOPE_DIST";

/// The programs in the Windows package.
const EXES: [&str; 2] = ["periscope.exe", "periscope-host.exe"];

/// Release build of the programs, in its own target folder so a running
/// `target/release/periscope-host.exe` does not block it.
fn build_windows(root: &Path, version: &str) -> Result<Build, String> {
    let target_dir = root.join("target").join("dist").join("build");
    run(Command::new(cargo())
        .current_dir(root)
        .env(DIST, "1")
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "periscope-viewer",
            "-p",
            "periscope-host",
            "--target-dir",
            &target_dir.to_string_lossy(),
        ]))?;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    Ok(Build {
        name: format!("periscope-{version}-windows-{arch}"),
        files: EXES
            .iter()
            .map(|exe| (target_dir.join("release").join(exe), PathBuf::from(exe)))
            .collect(),
    })
}

/// periscope.app from platform/macos/bundle.sh.
/// Apple silicon only: periscope does not support Intel Macs.
fn build_macos(root: &Path, version: &str) -> Result<Build, String> {
    run(Command::new(root.join("platform/macos/bundle.sh")).env(DIST, "1"))?;
    let app = root.join("target/macos/periscope.app");
    if notary().is_some() {
        // Apple takes a zip of an app, not the app itself.
        let zip = root.join("target/macos/periscope-notarize.zip");
        run(Command::new("ditto")
            .args(["-c", "-k", "--keepParent"])
            .arg(&app)
            .arg(&zip))?;
        notarize(&zip)?;
        std::fs::remove_file(&zip).map_err(|e| format!("{}: {e}", zip.display()))?;
        staple(&app)?;
    }
    Ok(Build {
        name: format!("periscope-{version}-macos-arm64"),
        files: vec![(
            root.join("target/macos/periscope.app"),
            PathBuf::from("periscope.app"),
        )],
    })
}

/// Runs `$PERISCOPE_SIGN <file>`, if set.
fn sign_windows(file: &Path) -> Result<(), String> {
    let Ok(sign) = std::env::var("PERISCOPE_SIGN") else {
        return Ok(());
    };
    let mut parts = sign.split_whitespace();
    let program = parts.next().ok_or("PERISCOPE_SIGN is empty")?;
    run(Command::new(program).args(parts).arg(file))
}

/// Compiles the Inno Setup installer from the staged (and signed) files:
/// `target/dist/<name>-setup.exe`.
fn windows_installer(
    root: &Path,
    version: &str,
    stage: &Path,
    dist: &Path,
) -> Result<PathBuf, String> {
    let iscc = find_iscc().ok_or(
        "Inno Setup 6 (ISCC.exe) not found: install it (winget install JRSoftware.InnoSetup), \
         set ISCC to its path, or pass --no-installer",
    )?;
    let name = format!("{}-setup", file_name(stage)?);
    // Windows file versions are numbers only: 0.3.0-beta.1 -> 0.3.0.
    let file_version = version.split(['-', '+']).next().unwrap_or(version);
    run(Command::new(&iscc)
        .arg("/Q")
        .arg(format!("/DVersion={version}"))
        .arg(format!("/DFileVersion={file_version}"))
        .arg(format!("/DSource={}", stage.display()))
        .arg(format!("/DOutputDir={}", dist.display()))
        .arg(format!("/DOutputName={name}"))
        .arg(root.join("platform/windows/installer.iss")))?;
    let setup = dist.join(format!("{name}.exe"));
    sign_windows(&setup)?;
    Ok(setup)
}

/// `ISCC.exe` from `$ISCC`, the usual install folders or `PATH`.
fn find_iscc() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("ISCC") {
        return Some(p.into());
    }
    let installed = ["ProgramFiles(x86)", "ProgramFiles"]
        .into_iter()
        .filter_map(|v| std::env::var_os(v).map(PathBuf::from))
        .chain(std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs")))
        .map(|d| d.join("Inno Setup 6"));
    let on_path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default();
    installed
        .chain(on_path)
        .map(|d| d.join("ISCC.exe"))
        .find(|p| p.is_file())
}

/// Makes `target/dist/<name>.dmg`: the staged files plus a link to
/// /Applications to drag the app onto.
#[cfg(unix)]
fn macos_dmg(version: &str, stage: &Path, dist: &Path) -> Result<PathBuf, String> {
    let name = file_name(stage)?;
    let folder = dist.join(format!("{name}-dmg"));
    if folder.exists() {
        std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    }
    copy_tree(stage, &folder)?;
    std::os::unix::fs::symlink("/Applications", folder.join("Applications"))
        .map_err(|e| format!("Applications link: {e}"))?;
    let dmg = dist.join(format!("{name}.dmg"));
    run(Command::new("hdiutil")
        .args(["create", "-volname"])
        .arg(format!("periscope {version}"))
        .arg("-srcfolder")
        .arg(&folder)
        .args(["-fs", "HFS+", "-format", "UDZO", "-ov"])
        .arg(&dmg))?;
    // Only a Developer ID signs the disk image: Gatekeeper checks it for
    // notarization. The app inside is signed either way (bundle.sh).
    if let Ok(identity) = std::env::var("SIGN_IDENTITY")
        && identity.starts_with("Developer ID")
    {
        run(Command::new("codesign")
            .args(["--sign", &identity, "--timestamp"])
            .arg(&dmg))?;
    }
    run(Command::new("hdiutil").arg("verify").arg(&dmg))?;
    if notary().is_some() {
        notarize(&dmg)?;
        staple(&dmg)?;
    }
    std::fs::remove_dir_all(&folder).map_err(|e| format!("{}: {e}", folder.display()))?;
    Ok(dmg)
}

/// Apple's notary service account, from the environment, when the app is
/// signed with a Developer ID: Apple notarizes nothing else.
fn notary() -> Option<[String; 3]> {
    let developer_id = std::env::var("SIGN_IDENTITY").is_ok_and(|i| i.starts_with("Developer ID"));
    let var = |name| {
        std::env::var(name)
            .ok()
            .filter(|value: &String| !value.is_empty())
    };
    match (
        developer_id,
        var("APPLE_ID"),
        var("APPLE_TEAM_ID"),
        var("APPLE_APP_SPECIFIC_PASSWORD"),
    ) {
        (true, Some(id), Some(team), Some(password)) => Some([id, team, password]),
        _ => None,
    }
}

/// Sends `file` to Apple's notary service and waits for its verdict,
/// usually a few minutes. On a refusal, prints Apple's log of why.
fn notarize(file: &Path) -> Result<(), String> {
    let [id, team, password] = notary().ok_or("no notary account")?;
    let account = |cmd: &mut Command| {
        cmd.args([
            "--apple-id",
            &id,
            "--team-id",
            &team,
            "--password",
            &password,
        ]);
    };
    println!("> notarytool submit {} --wait", file.display());
    let mut submit = Command::new("xcrun");
    submit.args(["notarytool", "submit"]).arg(file);
    account(&mut submit);
    let output = submit
        .args(["--wait", "--output-format", "plist"])
        .output()
        .map_err(|e| format!("cannot run notarytool: {e}"))?;
    let report = String::from_utf8_lossy(&output.stdout);
    let field = |key: &str| {
        let after = report.split(&format!("<key>{key}</key>")).nth(1)?;
        let value = after.split("<string>").nth(1)?.split("</string>").next()?;
        Some(value.to_string())
    };
    let status = field("status").unwrap_or_default();
    println!("{}: {status}", file.display());
    if output.status.success() && status == "Accepted" {
        return Ok(());
    }
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    if let Some(submission) = field("id") {
        let mut log = Command::new("xcrun");
        log.args(["notarytool", "log", &submission]);
        account(&mut log);
        let _ = log.status();
    }
    Err(format!(
        "Apple did not notarize {}: {status}",
        file.display()
    ))
}

/// Attaches the notarization ticket, so Gatekeeper accepts the file
/// without asking Apple.
fn staple(file: &Path) -> Result<(), String> {
    run(Command::new("xcrun").args(["stapler", "staple"]).arg(file))?;
    run(Command::new("xcrun")
        .args(["stapler", "validate"])
        .arg(file))
}

#[cfg(not(unix))]
fn macos_dmg(_: &str, _: &Path, _: &Path) -> Result<PathBuf, String> {
    Err("a disk image needs macOS".into())
}

/// Copies a file, or a folder with everything in it. Symlinks (inside an app
/// bundle) are copied as links.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(from).map_err(|e| format!("{}: {e}", from.display()))?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        {
            let target = std::fs::read_link(from).map_err(|e| e.to_string())?;
            return std::os::unix::fs::symlink(target, to).map_err(|e| e.to_string());
        }
    }
    if meta.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        for entry in std::fs::read_dir(from).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        std::fs::copy(from, to)
            .map(|_| ())
            .map_err(|e| format!("{} -> {}: {e}", from.display(), to.display()))
    }
}

/// Prints the staged files and their sizes.
fn list_stage(stage: &Path) -> Result<(), String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, u64)>) -> Result<(), String> {
        for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.is_dir() {
                walk(base, &path, out)?;
            } else {
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                let rel = path.strip_prefix(base).unwrap_or(&path);
                out.push((rel.display().to_string(), size));
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(stage, stage, &mut files)?;
    files.sort();
    println!("\n{}:", stage.display());
    for (name, size) in files {
        println!("  {name:<60} {:>10.1} KB", size as f64 / 1e3);
    }
    Ok(())
}
