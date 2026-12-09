//! Running the host as a service on macOS: a launchd agent.
//!
//! `service install` writes an agent to /Library/LaunchAgents. launchd then
//! runs `periscope-host --service-helper` at the login window, as root, and
//! in each user's session, as that user. The login window's copy stops when
//! someone logs in. Apple supports only agents for capturing the login
//! window, so there is no daemon.
//!
//! All copies share one identity, paired viewers, pairing code and log in
//! /Library/Application Support/periscope. The folder belongs to root and
//! the admin group, and the agent's umask lets the group read and write
//! what each copy makes. So the host runs in administrators' sessions only:
//! a standard user's copy cannot open the folder, and quits.
//!
//! With fast user switching, several sessions run at once, each with its
//! own copy, but only one has the screen and only one may listen on the
//! port. So a copy waits until its session has the screen, and quits when
//! the session loses it; launchd starts it again to wait.
//!
//! A copy also waits for Screen Recording permission before it opens the
//! screen. Each copy launchd starts would otherwise ask again as it fails,
//! every few seconds, so each user's copies ask only once.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use periscope_core::launchd::{self, AGENT_FILE, HELPER_FLAG, LABEL};

use super::{RESTART, code_file};

const DATA_DIR: &str = "/Library/Application Support/periscope";
/// The admin group's id, the same on every Mac.
const ADMIN_GID: u32 = 80;
const FIREWALL: &str = "/usr/libexec/ApplicationFirewall/socketfilterfw";
/// When the host starts and finds a bigger log, it sets the log aside.
const MAX_LOG: u64 = 10 << 20;
/// How often a copy checks whether its session has the screen.
const SCREEN_CHECK: Duration = Duration::from_secs(2);
/// How often a copy without Screen Recording permission checks again.
const PERMISSION_CHECK: Duration = Duration::from_secs(5);
/// A copy that has waited this long for permission quits, and launchd
/// starts a fresh one: macOS may not tell a running process that the
/// permission was given.
const PERMISSION_WAIT: Duration = Duration::from_secs(60);

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    /// Whether this process may capture the screen. Never asks.
    fn CGPreflightScreenCaptureAccess() -> bool;
    /// Asks the person at the screen for permission, and returns at once.
    fn CGRequestScreenCaptureAccess() -> bool;
}

const USAGE: &str = "Usage: sudo periscope-host service install [HOST OPTIONS] | uninstall
       periscope-host service code

install    run the host at the login window and in each administrator's
           session, starting by itself. HOST OPTIONS such as --view-only
           go to the host.
uninstall  stop and remove the service. Its pairings stay in
           /Library/Application Support/periscope.
code       print the service's pairing code. For administrators.

install and uninstall need sudo.";

/// The service's data folder.
pub fn data_dir() -> PathBuf {
    PathBuf::from(DATA_DIR)
}

fn plist_path() -> PathBuf {
    PathBuf::from(AGENT_FILE)
}

fn log_file(dir: &Path) -> PathBuf {
    dir.join("host.log")
}

/// Runs `periscope-host service ARGS`.
pub fn command(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("install") => install(&args[1..]),
        Some("uninstall") => uninstall(),
        Some("code") => print_code(),
        Some("--help" | "-h") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown service command {other}; try `periscope-host service`"),
    }
}

fn install(host_args: &[String]) -> anyhow::Result<()> {
    let exe = std::env::current_exe()
        .and_then(fs::canonicalize)
        .context("could not find this program's path")?;
    let plist = plist_path();
    if plist.exists() {
        bail!(
            "the service is installed already; run `sudo periscope-host service uninstall` first"
        );
    }

    let dir = data_dir();
    fs::create_dir_all(&dir)
        .map_err(needs_sudo)
        .with_context(|| format!("could not make {}", dir.display()))?;
    // launchd makes the log without the agent's umask, so readable by all
    // and writable by its first user only. Made here, it is shared too.
    let log = log_file(&dir);
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log)
        .map_err(needs_sudo)
        .with_context(|| format!("could not make {}", log.display()))?;
    share_with_admins(&dir)?;

    let mut args = vec![exe.to_string_lossy().into_owned(), HELPER_FLAG.to_string()];
    args.extend(host_args.iter().cloned());
    let text = launchd::agent_plist(LABEL, &args, &log.to_string_lossy());
    fs::write(&plist, text)
        .map_err(needs_sudo)
        .with_context(|| format!("could not write {}", plist.display()))?;
    // launchd ignores an agent that someone other than root may change.
    std::os::unix::fs::chown(&plist, Some(0), Some(0))
        .and_then(|()| fs::set_permissions(&plist, fs::Permissions::from_mode(0o644)))
        .with_context(|| format!("could not protect {}", plist.display()))?;

    if let Err(err) = allow_through_firewall(&exe) {
        eprintln!(
            "Could not let the host through the firewall, so viewers may not reach it: {err:#}"
        );
    }

    match console_user() {
        Some(uid) => {
            match launchctl(&["bootstrap", &format!("gui/{uid}"), &plist.to_string_lossy()]) {
                Ok(()) => println!("Installed and started the periscope service."),
                Err(err) => {
                    eprintln!("Installed the service, but could not start it now: {err:#}");
                    println!("It starts at the next login.");
                }
            }
        }
        None => println!("Installed the periscope service. It starts at the login window."),
    }
    println!("Its pairing code: periscope-host service code");
    println!("Its log: {}", log.display());
    println!(
        "launchd runs the host from {}, so keep it there.",
        exe.display()
    );
    println!(
        "Allow periscope-host in Screen Recording and Accessibility, in System Settings > Privacy & Security."
    );
    Ok(())
}

fn uninstall() -> anyhow::Result<()> {
    let plist = plist_path();
    if !plist.exists() {
        bail!("the service is not installed");
    }
    fs::remove_file(&plist)
        .map_err(needs_sudo)
        .with_context(|| format!("could not remove {}", plist.display()))?;

    // Stop the copies in users' sessions. launchd forgets the agent there.
    let mut uids = helper_uids();
    uids.extend(console_user());
    uids.sort_unstable();
    uids.dedup();
    for &uid in uids.iter().filter(|&&uid| uid != 0) {
        let _ = launchctl(&["bootout", &format!("gui/{uid}/{LABEL}")]);
    }
    if uids.contains(&0) {
        println!("The copy at the login window stops when someone logs in or the Mac restarts.");
    }

    if let Ok(exe) = std::env::current_exe().and_then(fs::canonicalize) {
        let _ = Command::new(FIREWALL).arg("--remove").arg(&exe).output();
    }
    println!("Removed the periscope service. Its identity and paired viewers stay in {DATA_DIR}.");
    Ok(())
}

fn print_code() -> anyhow::Result<()> {
    let path = code_file(&data_dir());
    match fs::read_to_string(&path) {
        Ok(code) => {
            println!("Pairing code for new viewers: {}", code.trim());
            Ok(())
        }
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            bail!("only administrators can read the service's pairing code")
        }
        Err(err) if err.kind() == ErrorKind::NotFound => bail!(
            "the service has not made a code yet; is it running? See {}",
            log_file(&data_dir()).display()
        ),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

/// For the host the agent starts: whether it can run in this session. Sets
/// a big log aside, and waits until this session has the screen and Screen
/// Recording permission. A standard
/// user's copy cannot open the folder, so it quits without an error, and
/// launchd leaves it stopped.
pub fn prepare_helper(dir: &Path) -> anyhow::Result<bool> {
    match fs::read_dir(dir) {
        Ok(_) => {}
        Err(err) if err.kind() == ErrorKind::PermissionDenied => {
            println!("The periscope service runs only in administrators' sessions.");
            return Ok(false);
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!(
                    "could not open {}; run `sudo periscope-host service install` again",
                    dir.display()
                )
            });
        }
    }
    let log = log_file(dir);
    if fs::metadata(&log).is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = fs::rename(&log, dir.join("host.old.log"));
    }
    if !has_screen() {
        println!("Waiting for this session to have the screen.");
        while !has_screen() {
            std::thread::sleep(SCREEN_CHECK);
        }
    }
    wait_for_permission(dir);
    std::thread::Builder::new()
        .name("screen owner".into())
        .spawn(|| {
            while has_screen() {
                std::thread::sleep(SCREEN_CHECK);
            }
            println!("This session lost the screen, so the host stops here until it is back.");
            std::process::exit(RESTART);
        })
        .context("could not watch who has the screen")?;
    Ok(true)
}

/// Whether this process's session has the screen: then the console belongs
/// to its user. At the login window that is root.
fn has_screen() -> bool {
    fs::metadata("/dev/console").is_ok_and(|m| m.uid() == my_uid())
}

fn my_uid() -> u32 {
    // SAFETY: getuid cannot fail and has no preconditions.
    unsafe { libc::getuid() }
}

/// Waits for Screen Recording permission. Asks once per user, and notes in
/// the service's folder that it did. The note goes once permission is
/// given, so a new build that macOS does not know yet asks once again.
fn wait_for_permission(dir: &Path) {
    let note = dir.join(format!("asked-for-screen-recording-{}.txt", my_uid()));
    if screen_recording_allowed() {
        let _ = fs::remove_file(&note);
        return;
    }
    if !note.exists() {
        let _ = fs::write(&note, "");
        println!(
            "Waiting for Screen Recording permission: allow periscope-host in System Settings > Privacy & Security > Screen Recording."
        );
        // SAFETY: takes no arguments and may be called from any thread.
        unsafe { CGRequestScreenCaptureAccess() };
    }
    let started = Instant::now();
    while started.elapsed() < PERMISSION_WAIT {
        std::thread::sleep(PERMISSION_CHECK);
        if screen_recording_allowed() {
            let _ = fs::remove_file(&note);
            println!("Screen Recording is allowed now.");
            return;
        }
    }
    std::process::exit(RESTART);
}

fn screen_recording_allowed() -> bool {
    // SAFETY: takes no arguments, never asks, and may be called from any
    // thread.
    unsafe { CGPreflightScreenCaptureAccess() }
}

/// Copies of files from the viewer go to the temp folder of whoever the
/// host runs as: the person at the screen.
pub fn clipboard_folder() -> PathBuf {
    std::env::temp_dir().join("periscope-clipboard")
}

pub fn request_ctrl_alt_del(_service_helper: bool) -> anyhow::Result<()> {
    bail!("Ctrl+Alt+Del is only for Windows hosts")
}

/// Gives the folder and what is in it to root and the admin group, so every
/// administrator's copy of the host can use it, and nobody else.
fn share_with_admins(dir: &Path) -> anyhow::Result<()> {
    std::os::unix::fs::chown(dir, Some(0), Some(ADMIN_GID))
        .and_then(|()| fs::set_permissions(dir, fs::Permissions::from_mode(0o770)))
        .map_err(needs_sudo)
        .with_context(|| format!("could not protect {}", dir.display()))?;
    for entry in fs::read_dir(dir).with_context(|| format!("could not read {}", dir.display()))? {
        let path = entry?.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.is_symlink() {
            continue;
        }
        if meta.is_dir() {
            share_with_admins(&path)?;
        } else {
            std::os::unix::fs::chown(&path, None, Some(ADMIN_GID))
                .and_then(|()| fs::set_permissions(&path, fs::Permissions::from_mode(0o660)))
                .with_context(|| format!("could not protect {}", path.display()))?;
        }
    }
    Ok(())
}

/// The user at the screen, unless it is the login window.
fn console_user() -> Option<u32> {
    fs::metadata("/dev/console")
        .ok()
        .map(|m| m.uid())
        .filter(|&uid| uid != 0)
}

/// The users that a copy of the service's host runs as.
fn helper_uids() -> Vec<u32> {
    let Ok(out) = Command::new("/bin/ps")
        .args(["-axo", "uid=,command="])
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("periscope-host") && line.contains(HELPER_FLAG))
        .filter_map(|line| line.split_whitespace().next()?.parse().ok())
        .collect()
}

/// Lets viewers through the macOS firewall, when it is on. Without this it
/// would ask at the screen, which nobody sees at the login window.
fn allow_through_firewall(exe: &Path) -> anyhow::Result<()> {
    for flag in ["--add", "--unblockapp"] {
        let out = Command::new(FIREWALL)
            .arg(flag)
            .arg(exe)
            .output()
            .context("could not run socketfilterfw")?;
        if !out.status.success() {
            bail!(
                "socketfilterfw {flag} failed: {}",
                String::from_utf8_lossy(&out.stdout).trim()
            );
        }
    }
    Ok(())
}

fn launchctl(args: &[&str]) -> anyhow::Result<()> {
    let out = Command::new("/bin/launchctl")
        .args(args)
        .output()
        .context("could not run launchctl")?;
    if !out.status.success() {
        let mut message = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if message.is_empty() {
            message = String::from_utf8_lossy(&out.stdout).trim().to_string();
        }
        bail!("launchctl {} failed: {message}", args[0]);
    }
    Ok(())
}

/// Says to use sudo when permission is denied.
fn needs_sudo(err: std::io::Error) -> anyhow::Error {
    if err.kind() == ErrorKind::PermissionDenied {
        anyhow::Error::new(err).context("run this with sudo")
    } else {
        err.into()
    }
}
