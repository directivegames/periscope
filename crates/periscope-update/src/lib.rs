//! Updates from the project's GitHub releases.
//!
//! [`check_now`] asks GitHub for the latest release. If it is newer,
//! [`download`] downloads the installer for this platform (Windows setup
//! exe, macOS disk image), checks it against the release's
//! `SHA256SUMS.txt`, and saves it. It is installed later, when nothing is
//! in the way, after its checksum is checked again (see [`install`]). Only
//! https is used, redirects included.
//!
//! Only copies put in place by the installer update themselves; others only
//! say that there is a new version. Everything here blocks, so callers run
//! it on a thread of its own.

pub mod github;
pub mod install;

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use semver::Version;

pub use github::Release;
pub use install::{Install, Staged};

/// How often a program that keeps running asks again.
pub const RECHECK: Duration = Duration::from_secs(6 * 60 * 60);

/// Largest download accepted (the installers are about 10 MB).
const MAX_DOWNLOAD: u64 = 200 * 1024 * 1024;

/// `owner/name` of the GitHub repository, from the crate's `repository`.
pub fn repo() -> &'static str {
    env!("CARGO_PKG_REPOSITORY")
        .trim_start_matches("https://github.com/")
        .trim_end_matches('/')
}

/// The running version. `PERISCOPE_FAKE_VERSION` overrides it, to test
/// updating against a real release.
pub fn current_version() -> Version {
    std::env::var("PERISCOPE_FAKE_VERSION")
        .ok()
        .and_then(|v| Version::parse(&v).ok())
        .unwrap_or_else(|| Version::parse(env!("CARGO_PKG_VERSION")).expect("crate version"))
}

/// Whether to look for updates on start. Only builds made by `cargo xtask
/// dist`, which sets `PERISCOPE_DIST`, do, unless `PERISCOPE_CHECK_UPDATES`
/// is set. A local `--release` build is still a development build.
pub fn checks_enabled() -> bool {
    IS_DIST || std::env::var_os("PERISCOPE_CHECK_UPDATES").is_some()
}

/// Set at build time by `cargo xtask dist`.
const IS_DIST: bool = option_env!("PERISCOPE_DIST").is_some();

/// Where a downloaded setup waits, for a program a user runs.
pub fn user_downloads() -> PathBuf {
    std::env::temp_dir()
}

fn agent() -> ureq::Agent {
    // The operating system's certificate store, so that company proxies with
    // their own certificate authority work.
    let tls = ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(300)))
        // Redirects too: a download must not fall back to plain http.
        .https_only(true)
        .user_agent(concat!("periscope/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// Asks GitHub for the latest release; `Some` if it is newer than `current`.
pub fn check_now(current: &Version) -> anyhow::Result<Option<Release>> {
    let url = format!("https://api.github.com/repos/{}/releases/latest", repo());
    let mut response = agent()
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| match e {
            // Also what a private repository answers without a token.
            ureq::Error::StatusCode(404) => anyhow!("no release has been published yet"),
            ureq::Error::StatusCode(403 | 429) => {
                anyhow!("GitHub refused the request (rate limit); try again later")
            }
            e => anyhow!("could not reach GitHub: {e}"),
        })?;
    let body = response
        .body_mut()
        .read_to_string()
        .context("could not read GitHub's reply")?;
    github::parse_latest(&body, current, github::asset_suffixes())
}

/// Downloads `release`'s installer and checksums, checks them, and saves
/// the installer in `downloads` until it is installed over `target`.
/// `progress` gets the bytes downloaded so far and the total.
pub fn download(
    release: &Release,
    target: &Install,
    downloads: &Path,
    mut progress: impl FnMut(u64, u64),
) -> anyhow::Result<Staged> {
    let agent = agent();
    let sums = agent
        .get(&release.sums_url)
        .call()
        .and_then(|mut r| r.body_mut().read_to_string())
        .context("could not download SHA256SUMS.txt")?;
    let name = &release.asset.name;
    let expected = github::checksum_for(&sums, name)
        .with_context(|| format!("SHA256SUMS.txt does not list {name}"))?;

    let mut response = agent
        .get(&release.asset.url)
        .call()
        .with_context(|| format!("could not download {name}"))?;
    let total = response
        .body()
        .content_length()
        .unwrap_or(release.asset.size);
    if total > MAX_DOWNLOAD {
        bail!("{name} is too large ({total} bytes)");
    }
    let mut bytes = Vec::with_capacity(total as usize);
    let mut reader = response
        .body_mut()
        .with_config()
        .limit(MAX_DOWNLOAD)
        .reader();
    let mut chunk = vec![0; 64 * 1024];
    loop {
        let read = reader
            .read(&mut chunk)
            .with_context(|| format!("the download of {name} failed"))?;
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..read]);
        progress(bytes.len() as u64, total);
    }

    install::stage(
        target,
        downloads,
        &release.version.to_string(),
        &bytes,
        &expected,
    )
}

/// `--update` on the command line: check, and install if newer. `program`
/// names the program in what it prints.
pub fn update_cli(program: &str) -> anyhow::Result<()> {
    let current = current_version();
    println!(
        "{program} {current}: asking {} for the latest release...",
        repo()
    );
    let Some(release) = check_now(&current)? else {
        println!("Up to date.");
        return Ok(());
    };
    println!("Version {} is out: {}", release.version, release.page_url);
    let target = install::locate()?;
    let downloads = user_downloads();
    install::cleanup(&target, &downloads);
    println!("Downloading {}...", release.asset.name);
    let staged = download(&release, &target, &downloads, |_, _| {})?;
    match &target {
        Install::Setup(_) => {
            // The setup replaces this program, so it runs after we exit.
            install::start_setup(&staged, install::Show::Progress)?;
            println!("The installer is installing {}.", release.version);
        }
        Install::Bundle(bundle) => {
            install::replace_bundle(bundle, &staged)?;
            let _ = std::fs::remove_file(&staged.path);
            println!("Installed {}.", release.version);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_repository_comes_from_the_manifest() {
        assert_eq!(repo(), "directivegames/periscope");
    }
}
