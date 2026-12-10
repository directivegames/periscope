//! GitHub releases: what the latest release is and which of its files fits
//! this platform.

use anyhow::{Context, anyhow, bail, ensure};
use semver::Version;
use serde_json::Value;

/// A published release newer than the running version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// The release page, for the notes.
    pub page_url: String,
    /// The installer for this platform (setup exe, disk image).
    pub asset: Asset,
    /// `SHA256SUMS.txt` of the release.
    pub sums_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// The suffix of the release installer for the platform this was built for,
/// in order of preference (see `cargo xtask dist`).
pub fn asset_suffixes() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        // Releases up to 0.3.0 had one disk image for Apple silicon and
        // Intel; later ones are for Apple silicon only.
        if cfg!(target_arch = "aarch64") {
            &["-macos-arm64.dmg", "-macos-universal.dmg"]
        } else {
            &["-macos-universal.dmg"]
        }
    } else if cfg!(target_arch = "aarch64") {
        &["-windows-arm64-setup.exe"]
    } else {
        &["-windows-x64-setup.exe"]
    }
}

/// Reads the `releases/latest` response. `None` when the latest release is
/// not newer than `current`; an error when it is newer but has no file for
/// this platform or no checksums.
pub fn parse_latest(
    json: &str,
    current: &Version,
    suffixes: &[&str],
) -> anyhow::Result<Option<Release>> {
    let v: Value = serde_json::from_str(json).context("unexpected reply from GitHub")?;
    if v["draft"].as_bool() == Some(true) || v["prerelease"].as_bool() == Some(true) {
        return Ok(None);
    }
    let tag = v["tag_name"]
        .as_str()
        .context("unexpected reply from GitHub: no tag_name")?;
    let version = Version::parse(tag.trim_start_matches('v'))
        .with_context(|| format!("release tag {tag} is not a version"))?;
    if version <= *current {
        return Ok(None);
    }
    let assets: Vec<Asset> = v["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            Some(Asset {
                name: a["name"].as_str()?.to_string(),
                url: a["browser_download_url"].as_str()?.to_string(),
                size: a["size"].as_u64().unwrap_or(0),
            })
        })
        .collect();
    let Some(asset) = suffixes
        .iter()
        .find_map(|s| assets.iter().find(|a| a.name.ends_with(s)))
        .cloned()
    else {
        bail!("release {version} has no download for this platform");
    };
    let sums_url = assets
        .iter()
        .find(|a| a.name == "SHA256SUMS.txt")
        .map(|a| a.url.clone())
        .ok_or_else(|| anyhow!("release {version} has no SHA256SUMS.txt"))?;
    for url in [&asset.url, &sums_url] {
        ensure!(
            is_https(url),
            "release {version} has a download that is not https: {url}"
        );
    }
    Ok(Some(Release {
        version,
        page_url: v["html_url"].as_str().unwrap_or_default().to_string(),
        asset,
        sums_url,
    }))
}

/// Whether `url` is an https address with a host.
pub fn is_https(url: &str) -> bool {
    url.get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
        && url.len() > 8
}

/// The SHA-256 (lower-case hex) that `SHA256SUMS.txt` lists for `name`.
pub fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.trim().split_once(char::is_whitespace)?;
        // `sha256sum` marks binary mode with a leading `*`.
        let file = file.trim().trim_start_matches('*');
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATEST: &str = r#"{
        "tag_name": "v0.2.0", "draft": false, "prerelease": false,
        "html_url": "https://github.com/o/r/releases/tag/v0.2.0",
        "assets": [
            {"name": "periscope-0.2.0-macos-universal.dmg", "size": 19000000,
             "browser_download_url": "https://example.test/mac.dmg"},
            {"name": "periscope-0.2.0-windows-x64-setup.exe", "size": 8000000,
             "browser_download_url": "https://example.test/setup.exe"},
            {"name": "SHA256SUMS.txt", "size": 204,
             "browser_download_url": "https://example.test/sums"}
        ]
    }"#;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn a_newer_release_brings_the_file_for_this_platform() {
        let r = parse_latest(LATEST, &v("0.1.0"), &["-windows-x64-setup.exe"])
            .unwrap()
            .unwrap();
        assert_eq!(r.version, v("0.2.0"));
        assert_eq!(r.asset.name, "periscope-0.2.0-windows-x64-setup.exe");
        assert_eq!(r.asset.size, 8_000_000);
        assert_eq!(r.sums_url, "https://example.test/sums");
        assert!(r.page_url.ends_with("/v0.2.0"));
        let mac = parse_latest(LATEST, &v("0.1.0"), &["-macos-universal.dmg"])
            .unwrap()
            .unwrap();
        assert_eq!(mac.asset.url, "https://example.test/mac.dmg");
    }

    #[test]
    fn the_same_or_an_older_release_is_not_an_update() {
        let suffix = &["-windows-x64-setup.exe"];
        assert_eq!(parse_latest(LATEST, &v("0.2.0"), suffix).unwrap(), None);
        assert_eq!(parse_latest(LATEST, &v("0.3.0"), suffix).unwrap(), None);
        // A pre-release of 0.2.0 is older than 0.2.0.
        assert!(
            parse_latest(LATEST, &v("0.2.0-beta.1"), suffix)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn a_release_without_a_file_for_this_platform_is_an_error() {
        let e = parse_latest(LATEST, &v("0.1.0"), &["-windows-arm64-setup.exe"]).unwrap_err();
        assert!(
            e.to_string().contains("no download for this platform"),
            "{e}"
        );
    }

    #[test]
    fn drafts_and_prereleases_are_ignored() {
        let pre = LATEST.replace(r#""prerelease": false"#, r#""prerelease": true"#);
        assert_eq!(
            parse_latest(&pre, &v("0.1.0"), &["-windows-x64-setup.exe"]).unwrap(),
            None
        );
    }

    #[test]
    fn downloads_must_use_https() {
        assert!(is_https(
            "https://github.com/o/r/releases/download/v1/a.exe"
        ));
        assert!(is_https("HTTPS://github.com/a"));
        assert!(!is_https("http://github.com/a"));
        assert!(!is_https("https://"));
        assert!(!is_https("file:///C:/a.exe"));
        assert!(!is_https(""));

        let plain = LATEST.replace(
            "https://example.test/setup.exe",
            "http://example.test/setup.exe",
        );
        let e = parse_latest(&plain, &v("0.1.0"), &["-windows-x64-setup.exe"]).unwrap_err();
        assert!(e.to_string().contains("not https"), "{e}");
        let sums = LATEST.replace("https://example.test/sums", "http://example.test/sums");
        assert!(parse_latest(&sums, &v("0.1.0"), &["-windows-x64-setup.exe"]).is_err());
    }

    #[test]
    fn checksums_are_found_by_file_name() {
        let sums = "6970ea381f12530845a7848d3bb5d1d34cbc1dd8ae891be85c89ef3dbb090d3e  periscope-0.1.0-macos-universal.dmg\n\
                    FC694D7C5CDD6B03C76DD9858AC5B7E3F90C41CCE649C6FF490C530BACBBD809 *periscope-0.1.0-windows-x64-setup.exe\n";
        assert_eq!(
            checksum_for(sums, "periscope-0.1.0-windows-x64-setup.exe").as_deref(),
            Some("fc694d7c5cdd6b03c76dd9858ac5b7e3f90c41cce649c6ff490c530bacbbd809")
        );
        assert!(checksum_for(sums, "periscope-0.1.0-macos-universal.dmg").is_some());
        assert_eq!(checksum_for(sums, "other.zip"), None);
        assert_eq!(checksum_for("abc  x.zip", "x.zip"), None);
    }
}
