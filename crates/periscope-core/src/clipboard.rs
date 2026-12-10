//! What to pass between the two clipboards, and rules both ends follow.
//!
//! Each side watches its own clipboard and sends what was copied when it
//! changes: text on the control stream, images and files on a QUIC stream of
//! their own (see the `periscope-clipboard` crate). It puts what the other
//! side sent on its own clipboard. Putting it there is itself a change,
//! which must not be sent back, or the two would echo forever.

use std::path::PathBuf;

use anyhow::{bail, ensure};

/// The longest text passed on, in bytes. Bigger copies stay local.
pub const MAX_TEXT_LEN: usize = 1024 * 1024;

/// The biggest image passed on, as PNG.
pub const MAX_IMAGE_LEN: u64 = 64 * 1024 * 1024;

/// The most files passed on in one copy, folders included, and their total
/// size. Files are sent as soon as they are copied, so a huge copy would
/// keep the network busy for nothing if it is never pasted.
pub const MAX_FILES: u32 = 10_000;
pub const MAX_FILES_LEN: u64 = 512 * 1024 * 1024;

/// The longest file path passed on, in bytes.
pub const MAX_PATH_LEN: usize = 4096;

/// What a clipboard holds, enough to tell whether it changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Snapshot {
    #[default]
    Empty,
    Text(String),
    /// A hash of the image's pixels.
    Image(u64),
    /// The paths of the copied files and folders.
    Files(Vec<PathBuf>),
}

/// What one side knows about what the two clipboards last agreed on.
#[derive(Debug, Default)]
pub struct ClipboardSync {
    last: Snapshot,
}

impl ClipboardSync {
    /// Starts with the clipboard as it is, so what was copied before the
    /// session began is not sent.
    pub fn new(current: Snapshot) -> Self {
        Self { last: current }
    }

    /// The local clipboard holds `now`. Returns whether the other side
    /// should get it.
    pub fn local(&mut self, now: Snapshot) -> bool {
        if self.last == now {
            return false;
        }
        self.last = now;
        self.last != Snapshot::Empty
    }

    /// The local clipboard was just set to what the other side sent, and now
    /// holds `now`: that is not to be sent back.
    pub fn remote(&mut self, now: Snapshot) {
        self.last = now;
    }
}

/// Checks a path the other side sent for a copied file, `/` between its
/// parts, and returns it relative to the folder files are received in.
/// Anything that could reach outside that folder or name a device is
/// refused, as the peer may not be honest.
pub fn safe_path(path: &str) -> anyhow::Result<PathBuf> {
    ensure!(
        !path.is_empty() && path.len() <= MAX_PATH_LEN,
        "a file path is empty or too long"
    );
    let mut out = PathBuf::new();
    for part in path.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != "..",
            "the file path {path:?} is not plain"
        );
        ensure!(
            !part
                .chars()
                .any(|c| c.is_control()
                    || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')),
            "the file path {path:?} has characters a file name cannot have"
        );
        ensure!(
            !part.ends_with(['.', ' ']),
            "the file path {path:?} has a part that ends in a dot or space"
        );
        if is_device(part) {
            bail!("the file path {path:?} names a device");
        }
        out.push(part);
    }
    Ok(out)
}

/// Whether Windows takes the file name `part` as a device, such as `NUL`,
/// `con.txt`, `NUL .txt` or `COM¹`. Windows ignores what follows the
/// first dot, and spaces before it.
fn is_device(part: &str) -> bool {
    let stem = part
        .split('.')
        .next()
        .unwrap_or(part)
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    let numbered = |prefix: &str| {
        stem.strip_prefix(prefix).is_some_and(|number| {
            let mut chars = number.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some(digit), None) if digit.is_ascii_digit() || matches!(digit, '¹' | '²' | '³')
            )
        })
    };
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL") || numbered("COM") || numbered("LPT")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_from_the_other_side_is_not_sent_back() {
        let mut sync = ClipboardSync::new(Snapshot::Empty);
        sync.remote(Snapshot::Text("hello".into()));
        // Setting the clipboard shows up as a local change.
        assert!(!sync.local(Snapshot::Text("hello".into())));
        sync.remote(Snapshot::Image(7));
        assert!(!sync.local(Snapshot::Image(7)));
    }

    #[test]
    fn a_local_copy_is_sent_once() {
        let mut sync = ClipboardSync::new(Snapshot::Text("old".into()));
        assert!(!sync.local(Snapshot::Text("old".into())));
        let files = Snapshot::Files(vec![PathBuf::from("a.txt")]);
        assert!(sync.local(files.clone()));
        assert!(!sync.local(files));
        assert!(sync.local(Snapshot::Image(1)));
        assert!(sync.local(Snapshot::Text("new".into())));
    }

    #[test]
    fn an_emptied_clipboard_is_not_sent() {
        let mut sync = ClipboardSync::new(Snapshot::Text("x".into()));
        assert!(!sync.local(Snapshot::Empty));
        // The same text copied again after that is a new copy.
        assert!(sync.local(Snapshot::Text("x".into())));
    }

    #[test]
    fn plain_relative_paths_are_accepted() {
        assert_eq!(
            safe_path("photos/2024/beach.jpg").unwrap(),
            PathBuf::from("photos").join("2024").join("beach.jpg")
        );
        assert!(safe_path("notes v2.txt").is_ok());
        assert!(safe_path("COM10.txt").is_ok());
        assert!(safe_path("console.log").is_ok());
        assert!(safe_path("NUL x.txt").is_ok());
        assert!(safe_path("COM¹¹").is_ok());
        assert!(safe_path("COM⁴").is_ok());
    }

    #[test]
    fn paths_that_could_leave_the_folder_or_name_a_device_are_refused() {
        for bad in [
            "",
            "../secret",
            "a/../../b",
            "./a",
            "/etc/passwd",
            "a//b",
            "C:/Windows/system.ini",
            "C:evil",
            r"a\..\b",
            "file.txt:stream",
            "NUL",
            "con.txt",
            "lpt1",
            "Com3.log",
            "NUL .txt",
            "con .log",
            "aux  ",
            "dir/prn   .txt",
            "COM¹",
            "lpt²",
            "com³.txt",
            "trailing.",
            "trailing ",
            "bad\u{0}name",
        ] {
            assert!(safe_path(bad).is_err(), "{bad:?} was accepted");
        }
        assert!(safe_path(&"a".repeat(MAX_PATH_LEN + 1)).is_err());
    }
}
