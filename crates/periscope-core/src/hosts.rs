//! The hosts the viewer's window lists: those found on the network, those
//! this viewer has paired with, and when each was last used.
//!
//! A host announces itself over mDNS with a few TXT properties ([`Txt`]).
//! The viewer keeps its own note of each host it connected to
//! ([`RecentHosts`]), so a paired host that is switched off still shows,
//! with its last address. [`host_list`] puts the three together.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::identity::Fingerprint;
use crate::trust::Peer;

/// The mDNS TXT property names a host announces.
pub mod txt {
    /// The protocol version.
    pub const VERSION: &str = "version";
    /// The host's certificate fingerprint, in hex.
    pub const FINGERPRINT: &str = "fp";
    /// `windows` or `macos`.
    pub const OS: &str = "os";
    /// How many screens it has.
    pub const SCREENS: &str = "screens";
    /// `1` when it runs as a Windows service, which also shows the lock
    /// screen.
    pub const SERVICE: &str = "service";
    /// `1` while a viewer is connected. A host serves one at a time.
    pub const BUSY: &str = "busy";
    /// The host's Periscope version, such as `0.3.0`. Hosts before it
    /// announce only the protocol.
    pub const APP: &str = "app";
}

/// A host seen on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen {
    pub name: String,
    pub addr: SocketAddr,
    pub fingerprint: Option<Fingerprint>,
    pub os: Option<String>,
    pub screens: Option<u32>,
    pub service: bool,
    pub busy: bool,
    /// The protocol it speaks.
    pub protocol: Option<u32>,
    /// Its Periscope version.
    pub app_version: Option<String>,
}

impl Seen {
    /// Reads what a host announced. `property` looks up a TXT property.
    pub fn from_txt(
        name: &str,
        addr: SocketAddr,
        property: impl Fn(&str) -> Option<String>,
    ) -> Self {
        Seen {
            name: name.to_string(),
            addr,
            fingerprint: property(txt::FINGERPRINT)
                .and_then(|hex| Fingerprint::from_hex(&hex).ok()),
            os: property(txt::OS).filter(|os| !os.is_empty()),
            screens: property(txt::SCREENS).and_then(|n| n.parse().ok()),
            service: property(txt::SERVICE).as_deref() == Some("1"),
            busy: property(txt::BUSY).as_deref() == Some("1"),
            protocol: property(txt::VERSION).and_then(|v| v.parse().ok()),
            app_version: property(txt::APP).filter(|v| !v.is_empty()),
        }
    }

    /// Why this viewer cannot connect to it, when the two speak different
    /// protocols.
    pub fn mismatch(&self) -> Option<String> {
        let protocol = self.protocol?;
        let version = self
            .app_version
            .as_deref()
            .map(|v| format!(" ({v})"))
            .unwrap_or_default();
        match protocol.cmp(&crate::PROTOCOL_VERSION) {
            std::cmp::Ordering::Equal => None,
            std::cmp::Ordering::Less => Some(format!(
                "Has an older Periscope{version}. Update it to connect."
            )),
            std::cmp::Ordering::Greater => Some(format!(
                "Has a newer Periscope{version}. Update this viewer to connect."
            )),
        }
    }
}

/// A host this viewer connected to, and when.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recent {
    pub fingerprint: Fingerprint,
    pub addr: SocketAddr,
    /// Seconds since 1970.
    pub used: u64,
    pub screens: u32,
}

/// The hosts this viewer connected to: a text file, one host per line:
/// fingerprint, address, time of the last connection, number of screens.
#[derive(Debug)]
pub struct RecentHosts {
    path: PathBuf,
    hosts: Vec<Recent>,
}

impl RecentHosts {
    /// Loads the file, or starts empty if it is not there. Lines it cannot
    /// read are skipped: this is only a note, and losing one line is fine.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            hosts: read_recent(path)?,
        })
    }

    pub fn hosts(&self) -> &[Recent] {
        &self.hosts
    }

    /// Notes a connection, replacing the host's earlier one, and saves.
    pub fn record(&mut self, recent: Recent) -> anyhow::Result<()> {
        self.change(|hosts| {
            hosts.retain(|h| h.fingerprint != recent.fingerprint);
            hosts.push(recent);
        })
    }

    /// Forgets a host and saves.
    pub fn forget(&mut self, fingerprint: Fingerprint) -> anyhow::Result<()> {
        self.change(|hosts| hosts.retain(|h| h.fingerprint != fingerprint))
    }

    /// Applies `change` to the file as it is now, not as it was loaded, so
    /// a connection another viewer noted is kept.
    fn change(&mut self, change: impl FnOnce(&mut Vec<Recent>)) -> anyhow::Result<()> {
        let _lock = crate::files::lock(&self.path)?;
        let mut hosts = read_recent(&self.path)?;
        change(&mut hosts);
        let text: String = hosts
            .iter()
            .map(|h| {
                format!(
                    "{} {} {} {}\n",
                    h.fingerprint.to_hex(),
                    h.addr,
                    h.used,
                    h.screens
                )
            })
            .collect();
        crate::files::write_atomic(&self.path, text.as_bytes())?;
        self.hosts = hosts;
        Ok(())
    }
}

fn read_recent(path: &Path) -> anyhow::Result<Vec<Recent>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text.lines().filter_map(parse_recent).collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

fn parse_recent(line: &str) -> Option<Recent> {
    let mut parts = line.split_whitespace();
    Some(Recent {
        fingerprint: Fingerprint::from_hex(parts.next()?).ok()?,
        addr: parts.next()?.parse().ok()?,
        used: parts.next()?.parse().ok()?,
        screens: parts.next()?.parse().ok()?,
    })
}

/// Whether a host can take a viewer now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Online,
    /// Another viewer is connected.
    InUse,
    /// Paired, but not seen on the network.
    Offline,
}

/// One host in the window's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    /// Where it was seen, or where it was last used. None for a paired host
    /// that was never connected to from here and is not seen.
    pub addr: Option<SocketAddr>,
    pub fingerprint: Option<Fingerprint>,
    pub os: Option<String>,
    pub screens: Option<u32>,
    pub service: bool,
    pub status: Status,
    /// When this viewer last connected to it, in seconds since 1970.
    pub used: Option<u64>,
    /// Its Periscope version, while it is seen.
    pub app_version: Option<String>,
    /// Why this viewer cannot connect to it (see [`Seen::mismatch`]).
    pub mismatch: Option<String>,
}

/// The window's two lists.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HostList {
    /// Hosts that need no code: online ones first, then the most recently
    /// used.
    pub paired: Vec<Entry>,
    /// Hosts seen on the network that this viewer has not paired with, by
    /// name.
    pub found: Vec<Entry>,
}

/// Puts the hosts seen, the paired ones and the recent ones together, and
/// keeps those whose name or address contains `query`, ignoring case.
///
/// A host named `this_machine` is this computer, such as its own service:
/// connecting to it would only show this screen inside itself, so it is
/// left out.
pub fn host_list(
    seen: &[Seen],
    trusted: &[Peer],
    recent: &[Recent],
    query: &str,
    this_machine: &str,
) -> HostList {
    let others: Vec<Seen> = seen
        .iter()
        .filter(|s| !s.name.eq_ignore_ascii_case(this_machine))
        .cloned()
        .collect();
    let seen = others.as_slice();
    let query = query.trim().to_lowercase();
    let matches = |entry: &Entry| {
        query.is_empty()
            || entry.name.to_lowercase().contains(&query)
            || entry.addr.is_some_and(|a| a.to_string().contains(&query))
    };
    let last_use =
        |fp: Option<Fingerprint>| fp.and_then(|fp| recent.iter().find(|r| r.fingerprint == fp));

    let mut paired: Vec<Entry> = trusted
        .iter()
        .map(|peer| {
            let fp = Some(peer.fingerprint);
            let recent = last_use(fp);
            match seen.iter().find(|s| s.fingerprint == fp) {
                Some(s) => Entry {
                    name: s.name.clone(),
                    addr: Some(s.addr),
                    fingerprint: fp,
                    os: s.os.clone(),
                    screens: s.screens.or(recent.map(|r| r.screens)),
                    service: s.service,
                    status: if s.busy {
                        Status::InUse
                    } else {
                        Status::Online
                    },
                    used: recent.map(|r| r.used),
                    app_version: s.app_version.clone(),
                    mismatch: s.mismatch(),
                },
                None => Entry {
                    name: peer.name.clone(),
                    addr: recent.map(|r| r.addr),
                    fingerprint: fp,
                    os: None,
                    screens: recent.map(|r| r.screens),
                    service: false,
                    status: Status::Offline,
                    used: recent.map(|r| r.used),
                    app_version: None,
                    mismatch: None,
                },
            }
        })
        .filter(|e| matches(e))
        .collect();
    paired.sort_by(|a, b| {
        (a.status == Status::Offline)
            .cmp(&(b.status == Status::Offline))
            .then(b.used.cmp(&a.used))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    let mut found: Vec<Entry> = seen
        .iter()
        .filter(|s| {
            s.fingerprint
                .is_none_or(|fp| !trusted.iter().any(|p| p.fingerprint == fp))
        })
        .map(|s| Entry {
            name: s.name.clone(),
            addr: Some(s.addr),
            fingerprint: s.fingerprint,
            os: s.os.clone(),
            screens: s.screens,
            service: s.service,
            status: if s.busy {
                Status::InUse
            } else {
                Status::Online
            },
            used: None,
            app_version: s.app_version.clone(),
            mismatch: s.mismatch(),
        })
        .filter(|e| matches(e))
        .collect();
    found.sort_by_key(|e| e.name.to_lowercase());
    HostList { paired, found }
}

/// "Used today", "Used 3 days ago" and so on, for a time `used` seen at
/// `now`, both in seconds since 1970.
pub fn last_used(now: u64, used: u64) -> String {
    let days = now.saturating_sub(used) / 86_400;
    match days {
        0 => "Used today".into(),
        1 => "Used yesterday".into(),
        2..=6 => format!("Used {days} days ago"),
        7..=13 => "Used last week".into(),
        14..=59 => format!("Used {} weeks ago", days / 7),
        _ => format!("Used {} months ago", days / 30),
    }
}

/// "1 screen", "2 screens".
pub fn screens_label(n: u32) -> String {
    if n == 1 {
        "1 screen".into()
    } else {
        format!("{n} screens")
    }
}

/// The system's name as people say it, from a host's `os` property.
pub fn os_label(os: &str) -> &str {
    match os {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        other => other,
    }
}

/// Which of a host's addresses to use: lower is better. A host answers
/// on every network it has, and only some reach the viewer. Home and office
/// networks come first; 172.16.0.0/12 is where Docker, WSL and Hyper-V put
/// their virtual networks; link-local and loopback addresses come last, as
/// 127.0.0.1 only works for a host on the same machine.
pub fn address_rank(ip: std::net::Ipv4Addr) -> u8 {
    let [a, b, ..] = ip.octets();
    if ip.is_loopback() {
        5
    } else if ip.is_link_local() {
        4
    } else if a == 172 && (16..32).contains(&b) {
        3
    } else if a == 192 && b == 168 {
        0
    } else if a == 10 {
        1
    } else {
        2
    }
}

/// Whether text typed in the window's search box is an address to connect
/// to (an IP address with or without a port, or a `.local` name) rather
/// than words to find a host by.
pub fn looks_like_address(text: &str) -> bool {
    let text = text.trim();
    text.parse::<std::net::IpAddr>().is_ok()
        || text.parse::<SocketAddr>().is_ok()
        || (!text.contains(char::is_whitespace)
            && text
                .split(':')
                .next()
                .is_some_and(|h| h.len() > ".local".len() && h.ends_with(".local")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fp(n: u8) -> Fingerprint {
        Fingerprint([n; 32])
    }

    fn addr(last: u8) -> SocketAddr {
        SocketAddr::from(([192, 168, 1, last], 47800))
    }

    fn seen(name: &str, last: u8, fingerprint: Option<Fingerprint>) -> Seen {
        Seen {
            name: name.into(),
            addr: addr(last),
            fingerprint,
            os: Some("windows".into()),
            screens: Some(2),
            service: false,
            busy: false,
            protocol: Some(crate::PROTOCOL_VERSION),
            app_version: Some("0.3.0".into()),
        }
    }

    #[test]
    fn a_host_on_another_protocol_says_which_side_to_update() {
        let mut host = seen("pc", 1, None);
        assert_eq!(host.mismatch(), None);
        host.protocol = Some(crate::PROTOCOL_VERSION - 1);
        host.app_version = Some("0.2.4".into());
        assert_eq!(
            host.mismatch().as_deref(),
            Some("Has an older Periscope (0.2.4). Update it to connect.")
        );
        host.protocol = Some(crate::PROTOCOL_VERSION + 1);
        host.app_version = None;
        assert_eq!(
            host.mismatch().as_deref(),
            Some("Has a newer Periscope. Update this viewer to connect.")
        );
        // A host that does not say is given the benefit of the doubt.
        host.protocol = None;
        assert_eq!(host.mismatch(), None);
    }

    fn peer(n: u8, name: &str) -> Peer {
        Peer {
            fingerprint: fp(n),
            name: name.into(),
        }
    }

    #[test]
    fn txt_properties_become_what_the_window_shows() {
        let props = [
            ("fp", fp(7).to_hex()),
            ("os", "macos".to_string()),
            ("screens", "3".to_string()),
            ("service", "1".to_string()),
            ("busy", "0".to_string()),
        ];
        let s = Seen::from_txt("mini", addr(4), |key| {
            props
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.clone())
        });
        assert_eq!(s.fingerprint, Some(fp(7)));
        assert_eq!(s.os.as_deref(), Some("macos"));
        assert_eq!(s.screens, Some(3));
        assert!(s.service);
        assert!(!s.busy);
        // An older host announces only its fingerprint.
        let old = Seen::from_txt("old", addr(5), |_| None);
        assert_eq!(
            (old.fingerprint, old.screens, old.busy),
            (None, None, false)
        );
    }

    #[test]
    fn paired_hosts_come_first_and_unseen_ones_are_offline() {
        let seen = [
            seen("studio", 20, Some(fp(1))),
            seen("meeting", 52, Some(fp(9))),
            Seen {
                busy: true,
                ..seen("render", 31, Some(fp(2)))
            },
        ];
        let trusted = [peer(1, "studio"), peer(2, "render"), peer(3, "mini")];
        let recent = [
            Recent {
                fingerprint: fp(3),
                addr: addr(44),
                used: 500,
                screens: 1,
            },
            Recent {
                fingerprint: fp(2),
                addr: addr(31),
                used: 900,
                screens: 1,
            },
        ];
        let list = host_list(&seen, &trusted, &recent, "", "this-pc");
        let names: Vec<_> = list.paired.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["render", "studio", "mini"]);
        assert_eq!(list.paired[0].status, Status::InUse);
        assert_eq!(list.paired[1].status, Status::Online);
        let mini = &list.paired[2];
        assert_eq!(mini.status, Status::Offline);
        assert_eq!(mini.addr, Some(addr(44)));
        assert_eq!(mini.screens, Some(1));
        assert_eq!(mini.used, Some(500));
        let found: Vec<_> = list.found.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(found, ["meeting"]);
    }

    #[test]
    fn the_search_matches_names_and_addresses() {
        let seen = [seen("Studio-PC", 20, Some(fp(1))), seen("Lab", 60, None)];
        let list = host_list(&seen, &[peer(1, "Studio-PC")], &[], "studio", "this-pc");
        assert_eq!(list.paired.len(), 1);
        assert!(list.found.is_empty());
        let list = host_list(&seen, &[peer(1, "Studio-PC")], &[], "1.60", "this-pc");
        assert!(list.paired.is_empty());
        assert_eq!(list.found[0].name, "Lab");
    }

    #[test]
    fn this_computer_is_left_out() {
        let seen = [seen("Y9000P", 20, Some(fp(1))), seen("studio", 21, None)];
        let list = host_list(&seen, &[], &[], "", "y9000p");
        let found: Vec<_> = list.found.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(found, ["studio"]);
    }

    #[test]
    fn recent_hosts_are_saved_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent-hosts.txt");
        let mut hosts = RecentHosts::load(&path).unwrap();
        let first = Recent {
            fingerprint: fp(1),
            addr: addr(20),
            used: 100,
            screens: 2,
        };
        hosts.record(first.clone()).unwrap();
        hosts
            .record(Recent {
                used: 200,
                ..first.clone()
            })
            .unwrap();
        let again = RecentHosts::load(&path).unwrap();
        assert_eq!(again.hosts().len(), 1);
        assert_eq!(again.hosts()[0].used, 200);
        let mut again = again;
        again.forget(fp(1)).unwrap();
        assert!(RecentHosts::load(&path).unwrap().hosts().is_empty());
        // A damaged line is skipped, not an error.
        std::fs::write(&path, "nonsense\n").unwrap();
        assert!(RecentHosts::load(&path).unwrap().hosts().is_empty());
    }

    #[test]
    fn two_viewers_noting_connections_keep_each_others() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent-hosts.txt");
        let mut first = RecentHosts::load(&path).unwrap();
        let mut second = RecentHosts::load(&path).unwrap();
        let recent = |n| Recent {
            fingerprint: fp(n),
            addr: addr(20),
            used: 100,
            screens: 1,
        };
        first.record(recent(1)).unwrap();
        second.record(recent(2)).unwrap();
        assert_eq!(RecentHosts::load(&path).unwrap().hosts().len(), 2);
        assert_eq!(second.hosts().len(), 2);
    }

    #[test]
    fn last_use_is_said_in_days_and_weeks() {
        let day = 86_400;
        assert_eq!(last_used(10 * day, 10 * day), "Used today");
        assert_eq!(last_used(10 * day, 9 * day), "Used yesterday");
        assert_eq!(last_used(10 * day, 7 * day), "Used 3 days ago");
        assert_eq!(last_used(20 * day, 10 * day), "Used last week");
        assert_eq!(last_used(40 * day, 10 * day), "Used 4 weeks ago");
        assert_eq!(last_used(100 * day, 10 * day), "Used 3 months ago");
        assert_eq!(screens_label(1), "1 screen");
        assert_eq!(screens_label(2), "2 screens");
    }

    #[test]
    fn lan_addresses_win_over_virtual_and_loopback_ones() {
        let best = |ips: &[[u8; 4]]| {
            ips.iter()
                .map(|&ip| std::net::Ipv4Addr::from(ip))
                .min_by_key(|ip| address_rank(*ip))
                .unwrap()
                .octets()
        };
        assert_eq!(
            best(&[[127, 0, 0, 1], [172, 30, 16, 1], [192, 168, 31, 252]]),
            [192, 168, 31, 252]
        );
        assert_eq!(best(&[[169, 254, 3, 4], [10, 0, 0, 7]]), [10, 0, 0, 7]);
        assert_eq!(best(&[[127, 0, 0, 1], [172, 17, 0, 1]]), [172, 17, 0, 1]);
    }

    #[test]
    fn addresses_are_told_from_search_words() {
        assert!(looks_like_address("192.168.1.20"));
        assert!(looks_like_address("192.168.1.20:47801"));
        assert!(looks_like_address("studio-pc.local"));
        assert!(!looks_like_address("studio"));
        assert!(!looks_like_address("192.168"));
        assert!(!looks_like_address(".local"));
    }
}
