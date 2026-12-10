//! Running the host as a Windows service, so it can also show and control
//! the lock screen and UAC prompts.
//!
//! A service runs in session 0, which has no screen. So the service only
//! watches which session has the console, and starts the host there as
//! SYSTEM with `--service-helper`: again when the console moves to another
//! session (another user, or the login screen) and when the host stops. As
//! SYSTEM the host may follow input onto the secure desktop (see `desktop`).
//!
//! The service keeps its own identity, paired viewers, pairing code and
//! log in `%ProgramData%\periscope`, which only SYSTEM and administrators
//! can read.
//!
//! Windows takes Ctrl+Alt+Del only from a service, through `SendSAS`, and
//! only if the `SoftwareSASGeneration` policy allows it. So the host asks
//! the service by signalling an event, and `service install` turns the
//! policy on for services.

use std::ffi::c_void;
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use super::code_file;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_CALL_NOT_IMPLEMENTED, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_EXISTS, ERROR_SUCCESS, GetLastError, HANDLE, HANDLE_FLAG_INHERIT, HLOCAL,
    LocalFree, NO_ERROR, SetHandleInformation, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authentication::Identity::SendSAS;
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, DuplicateTokenEx, GetSecurityDescriptorDacl, IsWellKnownSid,
    OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
    SECURITY_ATTRIBUTES, SecurityImpersonation, SetFileSecurityW, SetTokenInformation,
    TOKEN_ALL_ACCESS, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY, TokenPrimary,
    TokenSessionId, WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, REG_DWORD, RRF_RT_REG_DWORD, RegDeleteKeyValueW, RegGetValueW,
    RegSetKeyValueW,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatus, RegisterServiceCtrlHandlerExW, SC_ACTION,
    SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
    SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW, StartServiceW,
};
use windows::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateEventW, CreateProcessAsUserW, EVENT_MODIFY_STATE, GetCurrentProcess,
    OpenEventW, OpenProcessToken, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
    SetEvent, TerminateProcess, WaitForSingleObject,
};
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

const NAME: &str = "periscope";
const DISPLAY_NAME: &str = "Periscope host";
const FIREWALL_RULE: &str = "periscope host";
/// The standard `DELETE` access right, which the service APIs take as a u32.
const DELETE: u32 = 0x0001_0000;
/// The event the host signals to ask the service for Ctrl+Alt+Del.
const CTRL_ALT_DEL_EVENT: PCWSTR = w!("Global\\periscope-ctrl-alt-del");
/// The policy that says who may send Ctrl+Alt+Del: a bit for services (1)
/// and one for Ease of Access programs (2).
const POLICY_KEY: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
const POLICY_VALUE: PCWSTR = w!("SoftwareSASGeneration");
const POLICY_SERVICES: u32 = 1;
/// Who may open the service's data folder: SYSTEM and administrators. The
/// host's private key is there.
const DATA_FOLDER: PCWSTR = w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
/// Who may open the clipboard folder: SYSTEM and administrators, and users
/// may read what is in it, to paste it.
const CLIPBOARD_FOLDER: PCWSTR = w!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)");
/// How deep `untrusted` looks into a folder. Deeper means planted.
const MAX_DEPTH: usize = 8;
/// How long to wait before starting a host that stopped by itself again.
const RESTART_DELAY: Duration = Duration::from_secs(5);
/// The log is started afresh, keeping one old copy, beyond this size.
const MAX_LOG: u64 = 10 << 20;

const USAGE: &str = "Usage: periscope-host service install [HOST OPTIONS] | uninstall | code

install    run the host as a Windows service, which can also show the lock
           screen and UAC prompts. HOST OPTIONS such as --view-only go to
           the host.
uninstall  stop and remove the service. Its pairings stay in
           %ProgramData%\\periscope.
code       print the service's pairing code.

Run these from an administrator prompt.";

/// The service's data folder.
pub fn data_dir() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("periscope")
}

/// Where copies of files from the viewer go, ready to paste, made safe to
/// use. The host runs as SYSTEM, whose temp folder the person at the screen
/// cannot open.
pub fn clipboard_folder() -> anyhow::Result<PathBuf> {
    let dir = std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("periscope-clipboard");
    if let Some(moved) = prepare_folder(&dir, CLIPBOARD_FOLDER)? {
        println!("WARNING: {moved}");
    }
    Ok(dir)
}

/// Nothing to check: the service starts the host only where it can run.
pub fn prepare_helper(_dir: &Path) -> anyhow::Result<bool> {
    Ok(true)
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
        Some("run") => run(&args[1..]),
        Some("--help" | "-h") | None => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => bail!("unknown service command {other}; try `periscope-host service`"),
    }
}

/// A service manager handle, closed when dropped.
struct ScHandle(SC_HANDLE);

impl Drop for ScHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn open_manager(access: u32) -> anyhow::Result<ScHandle> {
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
        .map(ScHandle)
        .context("could not open the service manager; run this from an administrator prompt")
}

fn install(host_args: &[String]) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("could not find this program's path")?;
    let mut args = vec!["service".to_string(), "run".to_string()];
    args.extend(host_args.iter().cloned());
    let command = command_line(&exe, &args);

    let manager = open_manager(SC_MANAGER_ALL_ACCESS)?;
    let service = match unsafe {
        CreateServiceW(
            manager.0,
            &HSTRING::from(NAME),
            &HSTRING::from(DISPLAY_NAME),
            SERVICE_ALL_ACCESS,
            SERVICE_WIN32_OWN_PROCESS,
            SERVICE_AUTO_START,
            SERVICE_ERROR_NORMAL,
            &HSTRING::from(command),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    } {
        Ok(service) => ScHandle(service),
        Err(err) if err.code() == ERROR_SERVICE_EXISTS.to_hresult() => {
            bail!("the service is installed already; run `periscope-host service uninstall` first")
        }
        Err(err) => return Err(err).context("could not install the service"),
    };

    let mut description: Vec<u16> =
        "Lets paired periscope viewers see and control this computer, including the lock screen."
            .encode_utf16()
            .chain([0])
            .collect();
    let description = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(description.as_mut_ptr()),
    };
    // Start again after a crash, five seconds later.
    let mut actions = [SC_ACTION {
        Type: SC_ACTION_RESTART,
        Delay: 5000,
    }; 3];
    let failure = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 24 * 60 * 60,
        lpRebootMsg: PWSTR::null(),
        lpCommand: PWSTR::null(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    unsafe {
        let _ = ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_DESCRIPTION,
            Some((&raw const description).cast()),
        );
        let _ = ChangeServiceConfig2W(
            service.0,
            SERVICE_CONFIG_FAILURE_ACTIONS,
            Some((&raw const failure).cast()),
        );
    }

    let dir = data_dir();
    if let Some(moved) = prepare_folder(&dir, DATA_FOLDER)? {
        println!("WARNING: {moved} Paired viewers start afresh.");
    }
    if let Err(err) = allow_ctrl_alt_del(&dir) {
        eprintln!("Could not let the service send Ctrl+Alt+Del: {err:#}");
    }
    if let Err(err) = allow_through_firewall(&exe) {
        eprintln!("Could not add a firewall rule, so viewers may not reach the host: {err:#}");
    }
    unsafe { StartServiceW(service.0, None) }
        .context("installed the service, but could not start it")?;

    println!("Installed and started the periscope service.");
    println!("Its pairing code: periscope-host service code");
    println!("Its log: {}", log_file(&dir).display());
    println!(
        "Windows runs the service from {}, so keep it there.",
        exe.display()
    );
    Ok(())
}

fn uninstall() -> anyhow::Result<()> {
    let manager = open_manager(SC_MANAGER_CONNECT)?;
    let service = match unsafe {
        OpenServiceW(
            manager.0,
            &HSTRING::from(NAME),
            SERVICE_STOP | SERVICE_QUERY_STATUS | DELETE,
        )
    } {
        Ok(service) => ScHandle(service),
        Err(err) if err.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => {
            bail!("the service is not installed")
        }
        Err(err) => return Err(err).context("could not open the service"),
    };
    let mut status = SERVICE_STATUS::default();
    if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) }.is_ok() {
        let deadline = Instant::now() + Duration::from_secs(15);
        while status.dwCurrentState != SERVICE_STOPPED && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(250));
            if unsafe { QueryServiceStatus(service.0, &mut status) }.is_err() {
                break;
            }
        }
    }
    unsafe { DeleteService(service.0) }.context("could not remove the service")?;
    if let Err(err) = restore_ctrl_alt_del(&data_dir()) {
        eprintln!("Could not put the Ctrl+Alt+Del policy back: {err:#}");
    }
    let _ = netsh(&[
        "advfirewall",
        "firewall",
        "delete",
        "rule",
        &format!("name={FIREWALL_RULE}"),
    ]);
    println!(
        "Removed the periscope service. Its identity and paired viewers stay in {}.",
        data_dir().display()
    );
    Ok(())
}

fn print_code() -> anyhow::Result<()> {
    let path = code_file(&data_dir());
    match std::fs::read_to_string(&path) {
        Ok(code) => {
            println!("Pairing code for new viewers: {}", code.trim());
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            bail!("only administrators can read the code; run this from an administrator prompt")
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => bail!(
            "the service has not made a code yet; is it running? See {}",
            log_file(&data_dir()).display()
        ),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Turns on the policy that lets services send Ctrl+Alt+Del, if it is off,
/// and notes what it was so `uninstall` can put it back.
fn allow_ctrl_alt_del(dir: &Path) -> anyhow::Result<()> {
    let before = read_policy();
    let wanted = with_services(before);
    if wanted == before {
        return Ok(());
    }
    let note = before.map_or("none".to_string(), |v| v.to_string());
    std::fs::write(policy_note(dir), note).context("could not note the old policy")?;
    write_policy(wanted)
}

/// Puts the Ctrl+Alt+Del policy back the way it was before `install`, if
/// `install` changed it.
fn restore_ctrl_alt_del(dir: &Path) -> anyhow::Result<()> {
    let Ok(note) = std::fs::read_to_string(policy_note(dir)) else {
        return Ok(());
    };
    let before = note.trim().parse().ok();
    write_policy(without_services(read_policy(), before))?;
    let _ = std::fs::remove_file(policy_note(dir));
    Ok(())
}

fn policy_note(dir: &Path) -> PathBuf {
    dir.join("ctrl-alt-del-policy-before.txt")
}

/// The policy with services allowed.
fn with_services(value: Option<u32>) -> Option<u32> {
    Some(value.unwrap_or(0) | POLICY_SERVICES)
}

/// The policy without what `install` added, keeping any change made since.
fn without_services(now: Option<u32>, before: Option<u32>) -> Option<u32> {
    let rest = now.unwrap_or(0) & !POLICY_SERVICES;
    match before {
        None if rest == 0 => None,
        _ => Some(rest | (before.unwrap_or(0) & POLICY_SERVICES)),
    }
}

fn read_policy() -> Option<u32> {
    let mut value = 0u32;
    let mut size = size_of::<u32>() as u32;
    let result = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            POLICY_KEY,
            POLICY_VALUE,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    (result == ERROR_SUCCESS).then_some(value)
}

fn write_policy(value: Option<u32>) -> anyhow::Result<()> {
    let result = unsafe {
        match value {
            Some(value) => RegSetKeyValueW(
                HKEY_LOCAL_MACHINE,
                POLICY_KEY,
                POLICY_VALUE,
                REG_DWORD.0,
                Some((&raw const value).cast()),
                size_of::<u32>() as u32,
            ),
            None => RegDeleteKeyValueW(HKEY_LOCAL_MACHINE, POLICY_KEY, POLICY_VALUE),
        }
    };
    result
        .ok()
        .context("could not change the SoftwareSASGeneration policy")
}

/// Asks the service to press Ctrl+Alt+Del. Only a host the service
/// started (`service_helper`) can.
pub fn request_ctrl_alt_del(service_helper: bool) -> anyhow::Result<()> {
    if !service_helper {
        bail!("Ctrl+Alt+Del needs the host to run as a service; see `periscope-host service`");
    }
    unsafe {
        let event = OpenEventW(EVENT_MODIFY_STATE, false, CTRL_ALT_DEL_EVENT)
            .context("could not reach the service")?;
        let result = SetEvent(event).context("could not signal the service");
        let _ = CloseHandle(event);
        result
    }
}

/// The event the host signals for Ctrl+Alt+Del. Only SYSTEM may signal it,
/// so other programs cannot press Ctrl+Alt+Del through the service.
fn ctrl_alt_del_event() -> anyhow::Result<HANDLE> {
    unsafe {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w!("D:P(A;;GA;;;SY)"),
            1,
            &mut descriptor,
            None,
        )
        .context("could not build the event's permissions")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let event = CreateEventW(Some(&attributes), false, false, CTRL_ALT_DEL_EVENT);
        // Read at once, before another call changes it.
        let existed = GetLastError() == ERROR_ALREADY_EXISTS;
        LocalFree(Some(HLOCAL(descriptor.0)));
        let event = event.context("could not make the Ctrl+Alt+Del event")?;
        if existed {
            // Someone else made it, with permissions of their own choosing.
            let _ = CloseHandle(event);
            bail!("another program made the Ctrl+Alt+Del event first");
        }
        Ok(event)
    }
}

/// Lets viewers on private and work networks reach the host. Not public
/// ones: periscope is for a LAN you trust.
fn allow_through_firewall(exe: &Path) -> anyhow::Result<()> {
    let name = format!("name={FIREWALL_RULE}");
    let _ = netsh(&["advfirewall", "firewall", "delete", "rule", &name]);
    netsh(&[
        "advfirewall",
        "firewall",
        "add",
        "rule",
        &name,
        "dir=in",
        "action=allow",
        &format!("program={}", exe.display()),
        "protocol=UDP",
        "profile=private,domain",
        "enable=yes",
    ])
}

fn netsh(args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new("netsh")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .context("could not run netsh")?;
    if !output.status.success() {
        bail!(
            "netsh failed: {}",
            String::from_utf8_lossy(&output.stdout).trim()
        );
    }
    Ok(())
}

/// A security descriptor made from SDDL, freed when dropped.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(sddl: PCWSTR) -> anyhow::Result<Self> {
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, 1, &mut descriptor, None)
        }
        .context("could not build the folder's permissions")?;
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(Some(HLOCAL(self.0.0)));
        }
    }
}

/// Gives `dir` and what is in it the permissions in `sddl`.
fn protect(dir: &Path, sddl: PCWSTR) -> anyhow::Result<()> {
    let descriptor = Descriptor::new(sddl)?;
    unsafe {
        let mut present = Default::default();
        let mut defaulted = Default::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut dacl, &mut defaulted)
            .and_then(|()| {
                SetNamedSecurityInfoW(
                    &HSTRING::from(dir.as_os_str()),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(dacl),
                    None,
                )
                .ok()
            })
            .with_context(|| format!("could not limit who can open {}", dir.display()))
    }
}

/// Gives `dir` alone the permissions in `sddl`. Unlike [`protect`], this
/// does not touch what is inside, so it follows no link that may be there.
fn protect_folder_only(dir: &Path, sddl: PCWSTR) -> anyhow::Result<()> {
    let descriptor = Descriptor::new(sddl)?;
    unsafe {
        SetFileSecurityW(
            &HSTRING::from(dir.as_os_str()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor.0,
        )
    }
    .ok()
    .with_context(|| format!("could not limit who can open {}", dir.display()))
}

/// Makes `dir` with the permissions in `sddl` from the start, so it never
/// has the permissions of ProgramData, where every user may add files.
fn create_folder(dir: &Path, sddl: PCWSTR) -> anyhow::Result<()> {
    // Not in the parts of the `windows` crate this workspace turns on.
    windows_core::link!("kernel32.dll" "system" fn CreateDirectoryW(path: PCWSTR, attributes: *const SECURITY_ATTRIBUTES) -> windows_core::BOOL);
    let descriptor = Descriptor::new(sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor.0.0,
        bInheritHandle: false.into(),
    };
    let path = HSTRING::from(dir.as_os_str());
    unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), &attributes) }
        .ok()
        .with_context(|| format!("could not make {}", dir.display()))
}

/// A folder [`prepare_folder`] found unsafe and moved aside.
struct MovedAside {
    from: PathBuf,
    to: PathBuf,
    why: String,
}

impl std::fmt::Display for MovedAside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} was not safe to use ({}), so it was moved to {} and made again.",
            self.from.display(),
            self.why,
            self.to.display()
        )
    }
}

/// Makes sure `dir` is a folder that only SYSTEM and administrators
/// control, with the permissions in `sddl`. Any user may make folders in
/// ProgramData, so a folder found there may have been planted. A link is
/// removed. A folder that someone else owns, or that holds anything someone
/// else owns or any link, is moved aside, and the folder is made again.
fn prepare_folder(dir: &Path, sddl: PCWSTR) -> anyhow::Result<Option<MovedAside>> {
    let mut moved = None;
    match std::fs::symlink_metadata(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("could not look at {}", dir.display()));
        }
        Ok(meta) if is_link(&meta) => {
            // This removes the link, not what it points to.
            std::fs::remove_dir(dir)
                .or_else(|_| std::fs::remove_file(dir))
                .with_context(|| format!("could not remove the link at {}", dir.display()))?;
            println!("Removed a link at {}", dir.display());
        }
        Ok(meta) => {
            let why = if !meta.is_dir() {
                Some("it is not a folder".to_string())
            } else if !owned_by_system_or_admins(dir) {
                Some("it belongs to someone else".to_string())
            } else {
                // Lock it first, so nothing new can appear while looking.
                protect_folder_only(dir, sddl)?;
                untrusted(dir, 0)
            };
            let Some(why) = why else {
                protect(dir, sddl)?;
                return Ok(None);
            };
            moved = Some(MovedAside {
                from: dir.to_path_buf(),
                to: move_aside(dir)?,
                why,
            });
        }
    }
    create_folder(dir, sddl)?;
    Ok(moved)
}

/// Whether this is a link of any kind: a symbolic link, a junction or
/// another reparse point.
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// What is wrong inside `dir`, if anything: a link, or something owned by
/// someone other than SYSTEM or administrators. Anything that cannot be
/// read counts as wrong.
fn untrusted(dir: &Path, depth: usize) -> Option<String> {
    if depth >= MAX_DEPTH {
        return Some(format!("{} is nested too deep", dir.display()));
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => return Some(format!("could not list {}: {err}", dir.display())),
    };
    for entry in entries {
        let path = match entry {
            Ok(entry) => entry.path(),
            Err(err) => return Some(format!("could not list {}: {err}", dir.display())),
        };
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(err) => return Some(format!("could not look at {}: {err}", path.display())),
        };
        if is_link(&meta) {
            return Some(format!("{} is a link", path.display()));
        }
        if !owned_by_system_or_admins(&path) {
            return Some(format!("{} belongs to someone else", path.display()));
        }
        if meta.is_dir()
            && let Some(why) = untrusted(&path, depth + 1)
        {
            return Some(why);
        }
    }
    None
}

/// Whether SYSTEM or the Administrators group owns `path`. What the
/// service makes is owned by one of them.
fn owned_by_system_or_admins(path: &Path) -> bool {
    let mut owner = PSID::default();
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let result = GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut descriptor,
        );
        if result != ERROR_SUCCESS {
            return false;
        }
        let trusted = IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
            || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool();
        LocalFree(Some(HLOCAL(descriptor.0)));
        trusted
    }
}

/// Renames `dir` to a dated name beside it, and returns that name.
fn move_aside(dir: &Path) -> anyhow::Result<PathBuf> {
    let name = dir.file_name().unwrap_or_default().to_string_lossy();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let mut last = None;
    for n in 0..10 {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let to = dir.with_file_name(format!("{name}.untrusted-{now}{suffix}"));
        match std::fs::rename(dir, &to) {
            Ok(()) => return Ok(to),
            Err(err) => last = Some(err),
        }
    }
    Err(last.expect("tried at least once"))
        .with_context(|| format!("could not move {} aside", dir.display()))
}

/// Builds a Windows command line, quoting arguments the way programs
/// written in C and Rust split them again.
fn command_line(exe: &Path, args: &[String]) -> String {
    let mut line = quote(&exe.display().to_string());
    for arg in args {
        line.push(' ');
        line.push_str(&quote(arg));
    }
    line
}

fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are doubled, and the quote escaped.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    // Backslashes before the closing quote are doubled too.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// Appends a line to the service's log, with the time.
fn log(dir: &Path, message: &str) {
    let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} service: {message}\n",
        now.wYear, now.wMonth, now.wDay, now.wHour, now.wMinute, now.wSecond
    );
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_file(dir))
    {
        let _ = file.write_all(line.as_bytes());
    }
}

static STOP: AtomicBool = AtomicBool::new(false);
static STATUS_HANDLE: AtomicIsize = AtomicIsize::new(0);
static HOST_ARGS: OnceLock<Vec<String>> = OnceLock::new();

/// What Windows runs: hands this thread to the service manager, which calls
/// `service_main` on another one.
fn run(host_args: &[String]) -> anyhow::Result<()> {
    let _ = HOST_ARGS.set(host_args.to_vec());
    let mut name: Vec<u16> = NAME.encode_utf16().chain([0]).collect();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.context(
        "this is for Windows to run; use `periscope-host service install` to set up the service",
    )
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let Ok(handle) =
        (unsafe { RegisterServiceCtrlHandlerExW(&HSTRING::from(NAME), Some(handler), None) })
    else {
        return;
    };
    STATUS_HANDLE.store(handle.0 as isize, Ordering::Relaxed);
    set_status(SERVICE_RUNNING);
    let dir = data_dir();
    let args = HOST_ARGS.get().cloned().unwrap_or_default();
    if let Err(err) = supervise(&dir, &args) {
        log(&dir, &format!("stopped: {err:#}"));
    }
    set_status(SERVICE_STOPPED);
}

unsafe extern "system" fn handler(
    control: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Ordering::Relaxed);
            set_status(SERVICE_STOP_PENDING);
            NO_ERROR.0
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
        _ => ERROR_CALL_NOT_IMPLEMENTED.0,
    }
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE) {
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        },
        dwWaitHint: if state == SERVICE_STOP_PENDING {
            10_000
        } else {
            0
        },
        ..Default::default()
    };
    let handle = SERVICE_STATUS_HANDLE(STATUS_HANDLE.load(Ordering::Relaxed) as *mut c_void);
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}

/// Keeps one host running in the session that has the console, until the
/// service is told to stop.
fn supervise(dir: &Path, host_args: &[String]) -> anyhow::Result<()> {
    let moved = prepare_folder(dir, DATA_FOLDER)?;
    let exe = std::env::current_exe().context("could not find this program's path")?;
    log(dir, "started");
    if let Some(moved) = moved {
        log(
            dir,
            &format!("WARNING: {moved} Paired viewers and the host's identity start afresh."),
        );
    }
    // Without the event the host runs on, but cannot press Ctrl+Alt+Del.
    let ctrl_alt_del = match ctrl_alt_del_event() {
        Ok(event) => Some(event),
        Err(err) => {
            log(dir, &format!("running without Ctrl+Alt+Del: {err:#}"));
            None
        }
    };
    let mut helper: Option<Helper> = None;
    let mut last_start: Option<Instant> = None;
    while !STOP.load(Ordering::Relaxed) {
        // No session has the console for a moment while users switch.
        let session = unsafe { WTSGetActiveConsoleSessionId() };
        if let Some(running) = &helper {
            if running.exited() {
                log(dir, "the host stopped");
                helper = None;
            } else if running.session != session {
                log(dir, &format!("the console moved to session {session}"));
                helper = None;
            }
        }
        if helper.is_none()
            && session != u32::MAX
            && last_start.is_none_or(|t| t.elapsed() >= RESTART_DELAY)
        {
            last_start = Some(Instant::now());
            match Helper::start(&exe, host_args, session, dir) {
                Ok(started) => {
                    log(dir, &format!("started the host in session {session}"));
                    helper = Some(started);
                }
                Err(err) => log(dir, &format!("could not start the host: {err:#}")),
            }
        }
        // Wait for the host to ask for Ctrl+Alt+Del, for half a second.
        let Some(ctrl_alt_del) = ctrl_alt_del else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        if unsafe { WaitForSingleObject(ctrl_alt_del, 500) } == WAIT_OBJECT_0 {
            if read_policy().is_some_and(|v| v & POLICY_SERVICES != 0) {
                unsafe { SendSAS(false) };
                log(dir, "sent Ctrl+Alt+Del");
            } else {
                log(
                    dir,
                    "cannot send Ctrl+Alt+Del: the SoftwareSASGeneration policy does not allow services",
                );
            }
        }
    }
    if let Some(event) = ctrl_alt_del {
        unsafe {
            let _ = CloseHandle(event);
        }
    }
    drop(helper);
    log(dir, "stopped");
    Ok(())
}

/// The host, running as SYSTEM in a user's session. Stopped when dropped.
struct Helper {
    process: HANDLE,
    session: u32,
}

impl Helper {
    fn start(exe: &Path, host_args: &[String], session: u32, dir: &Path) -> anyhow::Result<Self> {
        let log_path = log_file(dir);
        if std::fs::metadata(&log_path).is_ok_and(|m| m.len() > MAX_LOG) {
            let _ = std::fs::rename(&log_path, dir.join("host.old.log"));
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("could not open {}", log_path.display()))?;
        let log_handle = HANDLE(log.as_raw_handle());

        let mut args = vec!["--service-helper".to_string()];
        args.extend(host_args.iter().cloned());
        let mut command: Vec<u16> = command_line(exe, &args).encode_utf16().chain([0]).collect();
        let mut desktop: Vec<u16> = "winsta0\\default".encode_utf16().chain([0]).collect();

        unsafe {
            SetHandleInformation(log_handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAG_INHERIT)
                .context("could not pass the log to the host")?;
            let mut own = HANDLE::default();
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY,
                &mut own,
            )
            .context("could not read the service's token")?;
            let mut token = HANDLE::default();
            let duplicated = DuplicateTokenEx(
                own,
                TOKEN_ALL_ACCESS,
                None,
                SecurityImpersonation,
                TokenPrimary,
                &mut token,
            );
            let _ = CloseHandle(own);
            duplicated.context("could not copy the service's token")?;
            let result = SetTokenInformation(
                token,
                TokenSessionId,
                (&raw const session).cast(),
                size_of::<u32>() as u32,
            )
            .context("could not move the token to the user's session")
            .and_then(|()| {
                let startup = STARTUPINFOW {
                    cb: size_of::<STARTUPINFOW>() as u32,
                    lpDesktop: PWSTR(desktop.as_mut_ptr()),
                    dwFlags: STARTF_USESTDHANDLES,
                    hStdOutput: log_handle,
                    hStdError: log_handle,
                    ..Default::default()
                };
                let mut info = PROCESS_INFORMATION::default();
                CreateProcessAsUserW(
                    Some(token),
                    &HSTRING::from(exe.as_os_str()),
                    Some(PWSTR(command.as_mut_ptr())),
                    None,
                    None,
                    true,
                    CREATE_NO_WINDOW,
                    None,
                    PCWSTR::null(),
                    &startup,
                    &mut info,
                )
                .context("could not start the host")?;
                let _ = CloseHandle(info.hThread);
                Ok(info.hProcess)
            });
            let _ = CloseHandle(token);
            Ok(Self {
                process: result?,
                session,
            })
        }
    }

    fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.process, 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        unsafe {
            let _ = TerminateProcess(self.process, 0);
            let _ = WaitForSingleObject(self.process, 5000);
            let _ = CloseHandle(self.process);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_lines_quote_only_what_needs_it() {
        let exe = Path::new(r"C:\Program Files\periscope\periscope-host.exe");
        let args = ["service", "run", "--view-only"].map(String::from);
        assert_eq!(
            command_line(exe, &args),
            r#""C:\Program Files\periscope\periscope-host.exe" service run --view-only"#
        );
    }

    #[test]
    fn install_allows_services_and_uninstall_puts_the_policy_back() {
        // Not set before: install sets it, uninstall removes it again.
        let installed = with_services(None);
        assert_eq!(installed, Some(1));
        assert_eq!(without_services(installed, None), None);
        // Ease of Access was allowed: it stays allowed.
        let installed = with_services(Some(2));
        assert_eq!(installed, Some(3));
        assert_eq!(without_services(installed, Some(2)), Some(2));
        // Someone allowed Ease of Access after install: that stays.
        assert_eq!(without_services(Some(3), None), Some(2));
    }

    #[test]
    fn quoting_keeps_backslashes_and_quotes_intact() {
        assert_eq!(quote(""), r#""""#);
        assert_eq!(quote(r"C:\a b\"), r#""C:\a b\\""#);
        assert_eq!(quote(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote(r"no\spaces"), r"no\spaces");
    }
}
