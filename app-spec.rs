// Periscope as the updater (dg-update) and the packager (dg-dist) know it.
// Included by periscope-host, periscope-viewer and xtask. Installed copies
// look for these names: see "The contract with installed copies" in the
// dg-app-kit README before changing any of them.
dg_update::app_spec! {
    name: "periscope",
    env: "PERISCOPE",
    bundle: "periscope.app",
    inno_app_id: "{6B0E8F43-2C5D-4E1A-9F37-8D2A5C41B7E9}",
    // The installer always installs for all users (PrivilegesRequired=admin).
    install_scopes: false,
    // Releases up to 0.3.0 had one disk image for Apple silicon and Intel.
    legacy_suffixes: &["-macos-universal.dmg"],
}
