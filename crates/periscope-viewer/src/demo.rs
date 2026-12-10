//! Made-up hosts for screenshots of the host list, such as the one in the
//! README, so they show no real machine names or addresses.
//!
//! `PERISCOPE_DEMO=1` turns it on, but only with `PERISCOPE_HOME` set too:
//! it writes paired hosts into the data folder, which must not be the
//! user's own. `PERISCOPE_DEMO=service` also shows the warning about a host
//! service that is not running, the longest one, to check its layout.
//! `PERISCOPE_DEMO=permissions` shows the warning about a host without
//! Accessibility permission.

use std::net::SocketAddr;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use periscope_core::hosts::{Recent, RecentHosts, Seen};
use periscope_core::identity::Fingerprint;
use periscope_core::local_session::LocalSession;
use periscope_core::trust::TrustStore;

/// The name and fingerprint the demo's footer shows.
pub const NAME: &str = "my-laptop";
pub const FINGERPRINT: &str = "3f2a-91c4-0b7e-d815";

pub fn active() -> bool {
    std::env::var_os("PERISCOPE_DEMO").is_some() && std::env::var_os("PERISCOPE_HOME").is_some()
}

/// The host's permissions the demo shows, if it shows them.
pub fn permissions() -> Option<periscope_core::permissions::Permissions> {
    (active() && std::env::var_os("PERISCOPE_DEMO").is_some_and(|v| v == "permissions")).then_some(
        periscope_core::permissions::Permissions {
            screen: true,
            input: false,
            checked: 0,
        },
    )
}

/// The host service's state the demo shows, if it shows one.
pub fn service_status() -> Option<periscope_core::service::Status> {
    (active() && std::env::var_os("PERISCOPE_DEMO").is_some_and(|v| v == "service"))
        .then_some(periscope_core::service::Status::NotRunning)
}

/// Writes the demo's paired and recent hosts into `dir`, and returns the
/// hosts it pretends to see on the network.
pub fn prepare(dir: &Path) -> anyhow::Result<Vec<Seen>> {
    let fp = |n: u8| Fingerprint([n; 32]);
    let addr = |last: u8| SocketAddr::from(([192, 168, 1, last], periscope_core::DEFAULT_PORT));
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let hours = |h: u64| now.saturating_sub(h * 3600);

    let mut trusted = TrustStore::load(&dir.join("trusted-hosts.txt"))?;
    trusted.clear()?;
    trusted.add(fp(1), "studio-pc")?;
    trusted.add(fp(2), "render-box")?;
    trusted.add(fp(3), "mac-mini")?;

    let mut recent = RecentHosts::load(&dir.join("recent-hosts.txt"))?;
    for (n, last, used, screens) in [
        (1, 20, hours(2), 2),
        (2, 31, hours(30), 1),
        (3, 44, hours(24 * 9), 1),
    ] {
        recent.record(Recent {
            fingerprint: fp(n),
            addr: addr(last),
            used,
            screens,
        })?;
    }

    let seen = |name: &str, last: u8, n: Option<u8>, os: &str, screens: u32| Seen {
        name: name.into(),
        addr: addr(last),
        fingerprint: n.map(fp),
        os: Some(os.into()),
        screens: Some(screens),
        service: false,
        busy: false,
        protocol: Some(periscope_core::PROTOCOL_VERSION),
        app_version: Some(env!("CARGO_PKG_VERSION").into()),
    };
    Ok(vec![
        Seen {
            service: true,
            ..seen("studio-pc", 20, Some(1), "windows", 2)
        },
        Seen {
            busy: true,
            ..seen("render-box", 31, Some(2), "windows", 1)
        },
        seen("meeting-room", 52, Some(9), "windows", 1),
        seen("lab-mac", 60, Some(8), "macos", 1),
    ])
}

/// A made-up viewer connected to this computer's host for 12 minutes.
pub fn local_session() -> LocalSession {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    LocalSession {
        viewer: "anna-laptop".into(),
        app_version: Some(env!("CARGO_PKG_VERSION").into()),
        addr: SocketAddr::from(([192, 168, 1, 73], 51234)),
        since: now.saturating_sub(12 * 60 + 20),
        updated: now,
        view_only: false,
        stats: Some(periscope_core::local_session::SentStats {
            width: 2560,
            height: 1440,
            fps: 59.8,
            bits_per_second: 11_400_000,
            encode_ms: 3.6,
            round_trip_ms: 0.8,
        }),
    }
}
