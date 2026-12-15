//! Noticing that the host's own program file was replaced while it runs.
//!
//! On macOS an update or a new install puts a new app bundle in place of the
//! old one and deletes the old one. A host still running from the deleted
//! file can no longer capture the screen: macOS finds the permission for a
//! process by the path of its program, and that path is gone. So the
//! service's host quits for launchd to start the new copy.
//!
//! On Windows a running program cannot be deleted, and the setup stops the
//! service before it replaces files, so there is nothing to notice there.

use std::path::PathBuf;

/// The file this process was started from, as it was then.
pub struct ProgramFile {
    path: PathBuf,
    id: Option<FileId>,
}

impl ProgramFile {
    /// The program file of this process.
    pub fn current() -> Option<Self> {
        std::env::current_exe().ok().map(Self::at)
    }

    fn at(path: PathBuf) -> Self {
        let id = file_id(&path);
        Self { path, id }
    }

    /// Whether the file at the program's path is gone or is another file.
    /// Never true where files cannot be told apart.
    pub fn replaced(&self) -> bool {
        self.id.is_some() && file_id(&self.path) != self.id
    }
}

/// Tells one file from another at the same path. An update can bring a file
/// of the same size and time, so this is the file system's own number.
#[cfg(unix)]
type FileId = (u64, u64);

#[cfg(unix)]
fn file_id(path: &std::path::Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
type FileId = ();

#[cfg(not(unix))]
fn file_id(_: &std::path::Path) -> Option<FileId> {
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("periscope-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn an_unchanged_program_is_not_replaced() {
        let dir = folder("program-same");
        let path = dir.join("periscope-host");
        std::fs::write(&path, b"old").unwrap();
        let program = ProgramFile::at(path.clone());
        // Writing to the same file keeps it the same file.
        std::fs::write(&path, b"old again").unwrap();
        assert!(!program.replaced());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_program_moved_away_and_put_back_new_is_replaced() {
        let dir = folder("program-new");
        let path = dir.join("periscope-host");
        std::fs::write(&path, b"same").unwrap();
        let program = ProgramFile::at(path.clone());
        // As an update does: the old copy moves aside, an identical new one
        // takes its place, and the old one is deleted.
        let new = dir.join("new");
        std::fs::write(&new, b"same").unwrap();
        std::fs::rename(&path, dir.join("old")).unwrap();
        std::fs::rename(&new, &path).unwrap();
        std::fs::remove_file(dir.join("old")).unwrap();
        assert!(program.replaced());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_deleted_program_is_replaced() {
        let dir = folder("program-gone");
        let path = dir.join("periscope-host");
        std::fs::write(&path, b"old").unwrap();
        let program = ProgramFile::at(path.clone());
        std::fs::remove_file(&path).unwrap();
        assert!(program.replaced());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_program_that_was_never_found_is_not_replaced() {
        let dir = folder("program-none");
        let program = ProgramFile::at(dir.join("missing"));
        assert!(!program.replaced());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
