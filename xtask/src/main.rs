//! Packaging commands, run as `cargo xtask <command>` (alias in
//! `.cargo/config.toml`). `cargo xtask dist` builds the installer for this
//! platform in `target/dist`; `cargo xtask --help` says more. The work is
//! done by `dg-dist`, shared with grit and model-viewer.

use std::path::Path;
use std::process::ExitCode;

const SPEC: dg_update::AppSpec = include!("../../app-spec.rs");

fn main() -> ExitCode {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace root");
    dg_dist::main(&dg_dist::Dist {
        spec: SPEC,
        title: "periscope",
        root,
        packages: &["periscope-viewer", "periscope-host"],
        // The viewer and the host; bundle.sh puts both in periscope.app.
        windows: &["periscope.exe", "periscope-host.exe"],
        linux: &[],
        linux_files: &[],
        licenses: &[],
        notices: None,
        commands: &[],
    })
}
