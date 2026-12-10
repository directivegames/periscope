//! Who is connected to this computer's host, for the viewer's list.
//!
//! While a viewer is connected, the host keeps a small file saying who it
//! is, and writes it again every few seconds. The viewer on the same
//! computer reads it to show that someone is connected. A file that has
//! not been written for a while belongs to a host that stopped without
//! cleaning up, and is ignored.
//!
//! The file also carries what the host sends: frame rate, bitrate,
//! encode time and round trip.
//!
//! The viewer's Disconnect button asks the host to end the session by
//! writing a second file beside it, naming the session it means.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::stats;

/// The file's name, in the host's status folder.
pub const FILE_NAME: &str = "host-session.txt";

/// The file that asks the host to end the session.
pub const END_NAME: &str = "host-session-end.txt";

/// How often the host writes the file again while a viewer is connected:
/// often enough for its stats to be fresh.
pub const REFRESH_SECS: u64 = 2;

/// After this long without being written, the file is out of date. Much
/// longer than [`REFRESH_SECS`], so a slow disk does not hide the session.
pub const STALE_SECS: u64 = 30;

/// How far in the future the file may be dated and still count. The host
/// writes the time it reads, so a later date means the clock went back
/// since, and the file would otherwise look current for as long.
pub const FUTURE_SECS: u64 = 60;

/// What the host sends to the viewer, measured over the last second.
#[derive(Debug, Clone, PartialEq)]
pub struct SentStats {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub bits_per_second: u64,
    pub encode_ms: f32,
    pub round_trip_ms: f32,
}

impl SentStats {
    /// The line under the details, such as
    /// "Sending 3840x2160  ·  59.8 fps  ·  14.2 Mbit/s  ·  encode 4.1 ms  ·  0.9 ms round trip".
    pub fn line(&self) -> String {
        let ms = |ms: f32| stats::milliseconds(std::time::Duration::from_secs_f32(ms / 1000.0));
        let mut parts = Vec::new();
        if self.width > 0 {
            parts.push(format!("Sending {}x{}", self.width, self.height));
        } else {
            parts.push("Starting video".into());
        }
        if self.fps > 0.0 {
            parts.push(format!("{:.1} fps", self.fps));
            parts.push(stats::bitrate(self.bits_per_second));
            parts.push(format!("encode {}", ms(self.encode_ms)));
        } else if self.width > 0 {
            parts.push("screen still".into());
        }
        parts.push(format!("{} round trip", ms(self.round_trip_ms)));
        parts.join("  ·  ")
    }

    fn to_text(&self) -> String {
        format!(
            "size={}x{}\nfps={}\nbitrate={}\nencode_ms={}\nround_trip_ms={}\n",
            self.width,
            self.height,
            self.fps,
            self.bits_per_second,
            self.encode_ms,
            self.round_trip_ms,
        )
    }

    /// The stats in `text`, or `None` if they are missing or damaged: a
    /// host before 0.5.1 writes none.
    fn parse(text: &str) -> Option<Self> {
        let get = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
        };
        let float = |key: &str| {
            get(key)?
                .parse::<f32>()
                .ok()
                .filter(|v| v.is_finite() && *v >= 0.0 && *v < 1e6)
        };
        let (width, height) = get("size")?.split_once('x')?;
        Some(Self {
            width: width.parse().ok()?,
            height: height.parse().ok()?,
            fps: float("fps")?,
            bits_per_second: get("bitrate")?.parse().ok()?,
            encode_ms: float("encode_ms")?,
            round_trip_ms: float("round_trip_ms")?,
        })
    }
}

/// One viewer connected to this computer's host.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSession {
    /// The viewer's computer name, as it gave it.
    pub viewer: String,
    /// The viewer's Periscope version, if it said.
    pub app_version: Option<String>,
    /// Where the viewer connects from.
    pub addr: SocketAddr,
    /// When the session started, in seconds since 1970.
    pub since: u64,
    /// When the host last wrote the file.
    pub updated: u64,
    /// The host ignores the viewer's mouse, keyboard and copies.
    pub view_only: bool,
    /// What the host sends, once it has measured it.
    pub stats: Option<SentStats>,
}

impl LocalSession {
    pub fn to_text(&self) -> String {
        let mut text = format!(
            "viewer={}\nversion={}\naddr={}\nsince={}\nupdated={}\nview_only={}\n",
            one_line(&self.viewer),
            one_line(self.app_version.as_deref().unwrap_or("")),
            self.addr,
            self.since,
            self.updated,
            u8::from(self.view_only),
        );
        if let Some(stats) = &self.stats {
            text += &stats.to_text();
        }
        text
    }

    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let get = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
                .with_context(|| format!("no {key} in the host's session file"))
        };
        let number = |key: &str| -> anyhow::Result<u64> {
            get(key)?
                .parse()
                .with_context(|| format!("{key} in the host's session file is not a number"))
        };
        let version = get("version").unwrap_or("");
        Ok(Self {
            viewer: get("viewer")?.to_string(),
            app_version: (!version.is_empty()).then(|| version.to_string()),
            addr: get("addr")?
                .parse()
                .context("addr in the host's session file is not an address")?,
            since: number("since")?,
            updated: number("updated")?,
            view_only: get("view_only").unwrap_or("0") == "1",
            stats: SentStats::parse(text),
        })
    }

    /// The host has written it lately, so the session is still going.
    pub fn is_current(&self, now: u64) -> bool {
        now.saturating_sub(self.updated) <= STALE_SECS
            && self.updated <= now.saturating_add(FUTURE_SECS)
    }

    /// The details under the name, such as
    /// "From 192.168.1.73  ·  Periscope 0.3.0  ·  For 12 min  ·  View only".
    pub fn details(&self, now: u64) -> String {
        let mut parts = vec![format!("From {}", self.addr.ip())];
        if let Some(version) = &self.app_version {
            parts.push(format!("Periscope {version}"));
        }
        parts.push(format!("For {}", duration(now.saturating_sub(self.since))));
        if self.view_only {
            parts.push("View only".into());
        }
        parts.join("  ·  ")
    }
}

/// "less than a minute", "12 min", "2 h 5 min".
fn duration(secs: u64) -> String {
    let minutes = secs / 60;
    match minutes {
        0 => "less than a minute".into(),
        1..60 => format!("{minutes} min"),
        _ if minutes.is_multiple_of(60) => format!("{} h", minutes / 60),
        _ => format!("{} h {} min", minutes / 60, minutes % 60),
    }
}

/// A name with no line breaks, so it cannot add keys of its own.
fn one_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// The folders a host on this computer may keep the file in: a host run by
/// this user keeps it in the data folder, and the Windows service in a
/// folder of its own that every user can read.
pub fn folders() -> Vec<PathBuf> {
    let mut folders = Vec::new();
    if let Ok(dir) = crate::identity::data_dir() {
        folders.push(dir);
    }
    if cfg!(any(windows, target_os = "macos")) {
        folders.push(service_folder());
    }
    folders
}

/// Where the service's host keeps the file. On Windows its own data folder
/// is for administrators only, so this is another one. On macOS it is the
/// service's folder: the service runs only for administrators, who can
/// read and write there.
pub fn service_folder() -> PathBuf {
    if cfg!(target_os = "macos") {
        return PathBuf::from(crate::launchd::DATA_DIR);
    }
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("periscope-status")
}

/// The current session in any of `folders`, if there is one, and the
/// folder it is in.
pub fn read(folders: &[PathBuf], now: u64) -> Option<(PathBuf, LocalSession)> {
    folders
        .iter()
        .filter_map(|dir| Some((dir, std::fs::read_to_string(dir.join(FILE_NAME)).ok()?)))
        .filter_map(|(dir, text)| Some((dir.clone(), LocalSession::parse(&text).ok()?)))
        .filter(|(_, session)| session.is_current(now))
        .max_by_key(|(_, session)| session.updated)
}

/// Writes the session file into `dir`.
pub fn write(dir: &Path, session: &LocalSession) -> anyhow::Result<()> {
    write_file(dir, FILE_NAME, &session.to_text())
}

/// Asks the host whose session file is in `dir` to end the session that
/// started at `since`.
pub fn request_end(dir: &Path, since: u64) -> anyhow::Result<()> {
    write_file(dir, END_NAME, &format!("since={since}\n"))
}

/// Someone asked to end the session that started at `since`. A request for
/// an earlier session does not count.
pub fn end_requested(dir: &Path, since: u64) -> bool {
    std::fs::read_to_string(dir.join(END_NAME))
        .is_ok_and(|text| text.trim() == format!("since={since}"))
}

/// The service writes into a folder that other users can add files to, so
/// it writes a new file and renames it into place: it never writes through
/// a file or link someone else left there.
pub(crate) fn write_file(dir: &Path, name: &str, text: &str) -> anyhow::Result<()> {
    crate::files::write_atomic(&dir.join(name), text.as_bytes())
}

/// Removes the session file and any request to end it from `dir`.
pub fn remove(dir: &Path) {
    let _ = std::fs::remove_file(dir.join(FILE_NAME));
    let _ = std::fs::remove_file(dir.join(END_NAME));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> LocalSession {
        LocalSession {
            viewer: "anna-macbook".into(),
            app_version: Some("0.3.0".into()),
            addr: "192.168.1.73:51234".parse().unwrap(),
            since: 1_000,
            updated: 1_720,
            view_only: true,
            stats: None,
        }
    }

    fn sent() -> SentStats {
        SentStats {
            width: 3840,
            height: 2160,
            fps: 59.8,
            bits_per_second: 14_230_000,
            encode_ms: 4.1,
            round_trip_ms: 0.9,
        }
    }

    #[test]
    fn a_session_reads_back_as_it_was_written() {
        assert_eq!(
            LocalSession::parse(&session().to_text()).unwrap(),
            session()
        );
        let older = LocalSession {
            app_version: None,
            view_only: false,
            ..session()
        };
        assert_eq!(LocalSession::parse(&older.to_text()).unwrap(), older);
        let with_stats = LocalSession {
            stats: Some(sent()),
            ..session()
        };
        assert_eq!(
            LocalSession::parse(&with_stats.to_text()).unwrap(),
            with_stats
        );
    }

    #[test]
    fn damaged_stats_are_left_out_and_the_session_still_reads() {
        let text = LocalSession {
            stats: Some(sent()),
            ..session()
        }
        .to_text()
        .replace("fps=59.8", "fps=NaN");
        let read = LocalSession::parse(&text).unwrap();
        assert_eq!(read.stats, None);
        assert_eq!(read.viewer, session().viewer);
    }

    #[test]
    fn the_stats_line_says_what_the_host_sends() {
        assert_eq!(
            sent().line(),
            "Sending 3840x2160  ·  59.8 fps  ·  14.2 Mbit/s  ·  encode 4.1 ms  ·  0.9 ms round trip"
        );
        let still = SentStats { fps: 0.0, ..sent() };
        assert_eq!(
            still.line(),
            "Sending 3840x2160  ·  screen still  ·  0.9 ms round trip"
        );
        let starting = SentStats {
            width: 0,
            height: 0,
            fps: 0.0,
            ..sent()
        };
        assert_eq!(starting.line(), "Starting video  ·  0.9 ms round trip");
    }

    #[test]
    fn a_viewer_name_with_line_breaks_cannot_add_keys() {
        let sneaky = LocalSession {
            viewer: "pc\nview_only=0\naddr=1.2.3.4:5".into(),
            ..session()
        };
        let read = LocalSession::parse(&sneaky.to_text()).unwrap();
        assert_eq!(read.viewer, "pcview_only=0addr=1.2.3.4:5");
        assert_eq!(read.addr, session().addr);
        assert!(read.view_only);
    }

    #[test]
    fn a_file_the_host_stopped_writing_is_out_of_date() {
        let s = session();
        assert!(s.is_current(s.updated + STALE_SECS));
        assert!(!s.is_current(s.updated + STALE_SECS + 1));
    }

    #[test]
    fn a_file_dated_far_in_the_future_is_not_current() {
        let s = session();
        assert!(s.is_current(s.updated - FUTURE_SECS));
        assert!(!s.is_current(s.updated - FUTURE_SECS - 1));
        let far = LocalSession {
            updated: u64::MAX,
            ..session()
        };
        assert!(!far.is_current(1_720));
    }

    #[test]
    fn the_details_say_where_from_which_version_and_how_long() {
        let s = session();
        assert_eq!(
            s.details(1_000 + 12 * 60 + 30),
            "From 192.168.1.73  ·  Periscope 0.3.0  ·  For 12 min  ·  View only"
        );
        assert_eq!(duration(20), "less than a minute");
        assert_eq!(duration(2 * 3600), "2 h");
        assert_eq!(duration(2 * 3600 + 5 * 60), "2 h 5 min");
    }

    #[test]
    fn the_newest_current_file_wins_and_a_removed_one_is_gone() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let folders = vec![a.path().to_path_buf(), b.path().to_path_buf()];
        assert_eq!(read(&folders, 2_000), None);

        write(a.path(), &session()).unwrap();
        let newer = LocalSession {
            viewer: "studio-pc".into(),
            updated: 1_730,
            ..session()
        };
        write(b.path(), &newer).unwrap();
        assert_eq!(
            read(&folders, 1_740),
            Some((folders[1].clone(), newer.clone()))
        );

        remove(b.path());
        assert_eq!(read(&folders, 1_740), Some((folders[0].clone(), session())));
        assert_eq!(read(&folders, 1_720 + STALE_SECS + 1), None);
    }

    #[test]
    fn writing_leaves_only_the_session_file() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), &session()).unwrap();
        let found = read(&[dir.path().to_path_buf()], 1_720).map(|(_, s)| s);
        assert_eq!(found, Some(session()));
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE_NAME]);
    }

    #[test]
    fn an_end_request_ends_only_the_session_it_names() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!end_requested(dir.path(), 1_000));
        request_end(dir.path(), 1_000).unwrap();
        assert!(end_requested(dir.path(), 1_000));
        // A later session is not ended by a request for this one.
        assert!(!end_requested(dir.path(), 2_000));
        remove(dir.path());
        assert!(!end_requested(dir.path(), 1_000));
    }
}
