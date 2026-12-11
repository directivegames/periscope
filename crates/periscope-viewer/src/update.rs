//! The viewer's updates. The host list's footer shows the version and the
//! update offer: dg-ui's update line, the same as in grit and winnow. A
//! restart that would close sessions asks first (`hosts_window.rs`). On
//! Windows the setup asks for administrator rights, and stops and starts
//! the service if it is installed.

/// Periscope as the updater knows it (`app-spec.rs`, shared with the host
/// and `cargo xtask dist`).
pub const SPEC: dg_update::AppSpec = include!("../../../app-spec.rs");

/// For a session started from the command line: says so if there is a newer
/// release, on a thread of its own.
pub fn mention() {
    if !SPEC.checks_enabled() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("updates".into())
        .spawn(|| {
            if let Ok(Some(release)) = dg_update::check(&SPEC) {
                println!(
                    "periscope {} is out. `periscope --update` installs it.",
                    release.version
                );
            }
        });
}
