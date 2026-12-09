//! Who is connected to this computer's host, for the viewer's list.
//!
//! While a viewer is connected, the host keeps a small file saying who it
//! is, and writes it again every few seconds. The viewer on the same
//! computer reads it to show that someone is connected. A file that has
//! not been written for a while belongs to a host that stopped without
//! cleaning up, and is ignored.
//!
//! The viewer's Disconnect button asks the host to end the session by
//! writing a second file beside it, naming the session it means.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::Context;

/// The file's name, in the host's status folder.
pub const FILE_NAME: &str = "host-session.txt";

/// The file that asks the host to end the session.
pub const END_NAME: &str = "host-session-end.txt";

/// How often the host writes the file again while a viewer is connected.
pub const REFRESH_SECS: u64 = 10;

/// After this long without being written, the file is out of date.
pub const STALE_SECS: u64 = 3 * REFRESH_SECS;

/// One viewer connected to this computer's host.
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

impl LocalSession {
    pub fn to_text(&self) -> String {
        format!(
            "viewer={}\nversion={}\naddr={}\nsince={}\nupdated={}\nview_only={}\n",
            one_line(&self.viewer),
            one_line(self.app_version.as_deref().unwrap_or("")),
            self.addr,
            self.since,
            self.updated,
            u8::from(self.view_only),
        )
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
        })
    }

    /// The host has written it lately, so the session is still going.
    pub fn is_current(&self, now: u64) -> bool {
        now.saturating_sub(self.updated) <= STALE_SECS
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
    write_file(
        dir,
        END_NAME,
        &format!(
            "since={since}
"
        ),
    )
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
    std::fs::create_dir_all(dir).with_context(|| format!("could not make {}", dir.display()))?;
    let temp = dir.join(format!("{name}.new"));
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .with_context(|| format!("could not write {}", temp.display()))?;
    std::io::Write::write_all(&mut file, text.as_bytes())
        .with_context(|| format!("could not write {}", temp.display()))?;
    drop(file);
    let path = dir.join(name);
    std::fs::rename(&temp, &path).with_context(|| format!("could not write {}", path.display()))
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
    fn writing_replaces_a_file_left_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(format!("{FILE_NAME}.new")), "left here").unwrap();
        write(dir.path(), &session()).unwrap();
        let found = read(&[dir.path().to_path_buf()], 1_720).map(|(_, s)| s);
        assert_eq!(found, Some(session()));
        assert!(!dir.path().join(format!("{FILE_NAME}.new")).exists());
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
