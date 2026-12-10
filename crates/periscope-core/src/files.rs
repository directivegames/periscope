//! Writing periscope's small files safely.
//!
//! A file is written to a new file beside it and then renamed into place,
//! so a reader never sees half of it and a crash leaves the old one. The
//! new file is always made fresh, so it never writes through a file or link
//! someone else left there. Files that two processes change, such as the
//! paired peers, are changed under a lock (see [`lock`]).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::Context;

/// Writes `bytes` to `path` in one step, making its folder if needed.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    write(path, bytes, false)
}

/// Like [`write_atomic`], for a secret such as a private key: on Unix only
/// the owner can read the file. On Windows the file is as private as the
/// folder it is in.
pub fn write_atomic_private(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    write(path, bytes, true)
}

fn write(path: &Path, bytes: &[u8], private: bool) -> anyhow::Result<()> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not make {}", dir.display()))?;
    }
    write_via(&temp_path(path), path, bytes, private)
}

/// A name for the new file that no other writer uses at the same time.
fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(
        ".{}-{}.new",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    path.with_file_name(name)
}

fn write_via(temp: &Path, path: &Path, bytes: &[u8], private: bool) -> anyhow::Result<()> {
    // Whatever is in the way goes: a file left by a crash, or a link.
    let _ = std::fs::remove_file(temp);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let result = options
        .open(temp)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .with_context(|| format!("could not write {}", temp.display()))
        .and_then(|()| {
            std::fs::rename(temp, path)
                .with_context(|| format!("could not write {}", path.display()))
        });
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

/// Held while a process reads, changes and writes a file that another
/// process may change too. The lock is released when it is dropped.
#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

/// Waits until no other process holds the lock for `path`, and takes it.
/// The lock is a file of its own beside `path`, ending in `.lock`, so
/// `path` itself can still be replaced by [`write_atomic`].
pub fn lock(path: &Path) -> anyhow::Result<FileLock> {
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not make {}", dir.display()))?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("could not open {}", lock_path.display()))?;
    file.lock()
        .with_context(|| format!("could not lock {}", lock_path.display()))?;
    Ok(FileLock { _file: file })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_and_then_replaced_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("file.txt");
        write_atomic(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        write_atomic(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        // Only the file is left: no new file beside it.
        let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, ["file.txt"]);
    }

    #[test]
    fn a_file_left_where_the_new_file_goes_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        let temp = temp_path(&path);
        std::fs::write(&temp, "left here").unwrap();
        write_via(&temp, &path, b"mine", false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
        assert!(!temp.exists());
    }

    #[test]
    fn writers_at_the_same_time_use_different_new_files() {
        let path = Path::new("dir").join("file.txt");
        assert_ne!(temp_path(&path), temp_path(&path));
        assert_eq!(temp_path(&path).parent(), path.parent());
    }

    #[cfg(unix)]
    #[test]
    fn a_private_file_is_for_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("key.der");
        write_atomic_private(&path, b"secret").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_lock_waits_for_the_one_before_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.txt");
        let first = lock(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let waiter = {
            let path = path.clone();
            std::thread::spawn(move || {
                let _second = lock(&path).unwrap();
                tx.send(()).unwrap();
            })
        };
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "the second lock did not wait"
        );
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        waiter.join().unwrap();
    }
}
