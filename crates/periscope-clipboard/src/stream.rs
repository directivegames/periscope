//! Images and files on a QUIC stream of their own, one stream per copy.
//!
//! A stream starts with a byte that says what it carries. An image is
//! `1`, its length as a little-endian `u64`, and the PNG. Files are `2`,
//! how many entries as a `u32` and their total size as a `u64`, then each
//! entry: `0` for a folder or `1` for a file, its path (`u32` length, UTF-8,
//! `/` between parts, starting with the copied item's name), and for a file
//! its size as a `u64` and its bytes. Folders come before what is in them.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail, ensure};
use periscope_core::clipboard::{MAX_FILES, MAX_FILES_LEN, MAX_IMAGE_LEN, MAX_PATH_LEN, safe_path};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::Clip;

const IMAGE: u8 = 1;
const FILES: u8 = 2;
const FOLDER: u8 = 0;
const FILE: u8 = 1;

/// How many received copies to keep. The one before the newest stays, in
/// case it is being pasted while a new copy arrives.
const KEEP: usize = 2;

/// Sends an image or files to the other side on a new stream.
pub async fn send(conn: &quinn::Connection, clip: Clip) -> anyhow::Result<()> {
    let mut out = conn.open_uni().await?;
    write(&mut out, clip).await?;
    out.finish()?;
    // Wait until the other side has it all, so an error shows here.
    let _ = out.stopped().await;
    Ok(())
}

/// Writes an image or files in the stream's format.
pub async fn write(out: &mut (impl AsyncWrite + Unpin), clip: Clip) -> anyhow::Result<()> {
    match clip {
        Clip::Image(png) => {
            ensure!(png.len() as u64 <= MAX_IMAGE_LEN, "the image is too big");
            out.write_u8(IMAGE).await?;
            out.write_u64_le(png.len() as u64).await?;
            out.write_all(&png).await?;
        }
        Clip::Files(roots) => {
            let entries = tokio::task::spawn_blocking(move || list(&roots)).await??;
            let total: u64 = entries
                .iter()
                .filter_map(|e| e.file.as_ref())
                .map(|f| f.1)
                .sum();
            out.write_u8(FILES).await?;
            out.write_u32_le(entries.len() as u32).await?;
            out.write_u64_le(total).await?;
            for entry in entries {
                match entry.file {
                    None => {
                        out.write_u8(FOLDER).await?;
                        write_str(out, &entry.path).await?;
                    }
                    Some((source, size)) => {
                        out.write_u8(FILE).await?;
                        write_str(out, &entry.path).await?;
                        out.write_u64_le(size).await?;
                        let file = tokio::fs::File::open(&source)
                            .await
                            .with_context(|| format!("could not open {}", source.display()))?;
                        let copied = tokio::io::copy(&mut file.take(size), out).await?;
                        ensure!(
                            copied == size,
                            "{} changed while it was being sent",
                            source.display()
                        );
                    }
                }
            }
        }
        Clip::Text(_) => bail!("text goes on the control stream"),
    }
    out.flush().await?;
    Ok(())
}

/// Reads an image or files. Files go into `folder`, which should be new
/// and empty (see [`new_folder`]); the clip names the copied items there.
pub async fn read(input: &mut (impl AsyncRead + Unpin), folder: &Path) -> anyhow::Result<Clip> {
    match input.read_u8().await? {
        IMAGE => {
            let len = input.read_u64_le().await?;
            ensure!(len <= MAX_IMAGE_LEN, "the image is too big ({len} bytes)");
            let mut png = vec![0; len as usize];
            input.read_exact(&mut png).await?;
            Ok(Clip::Image(png))
        }
        FILES => {
            let count = input.read_u32_le().await?;
            let total = input.read_u64_le().await?;
            ensure!(count <= MAX_FILES, "too many files ({count})");
            ensure!(
                total <= MAX_FILES_LEN,
                "the files are too big ({total} bytes)"
            );
            tokio::fs::create_dir_all(folder)
                .await
                .with_context(|| format!("could not make {}", folder.display()))?;
            let mut roots: Vec<PathBuf> = Vec::new();
            let mut left = total;
            for _ in 0..count {
                let kind = input.read_u8().await?;
                let path = safe_path(&read_str(input).await?)?;
                let full = folder.join(&path);
                if let Some(first) = path.components().next() {
                    let root = folder.join(first);
                    if !roots.contains(&root) {
                        roots.push(root);
                    }
                }
                match kind {
                    FOLDER => tokio::fs::create_dir_all(&full)
                        .await
                        .with_context(|| format!("could not make {}", full.display()))?,
                    FILE => {
                        let size = input.read_u64_le().await?;
                        ensure!(size <= left, "the files are bigger than they said");
                        left -= size;
                        if let Some(parent) = full.parent() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                        let mut file = tokio::fs::File::create(&full)
                            .await
                            .with_context(|| format!("could not write {}", full.display()))?;
                        let copied = tokio::io::copy(&mut input.take(size), &mut file).await?;
                        ensure!(copied == size, "the stream ended in the middle of a file");
                        file.flush().await?;
                    }
                    other => bail!("unknown entry kind {other}"),
                }
            }
            Ok(Clip::Files(roots))
        }
        other => bail!("unknown clipboard stream kind {other}"),
    }
}

/// A new folder under `base` for one received copy. Older copies are
/// deleted, but for the one before it.
pub fn new_folder(base: &Path) -> PathBuf {
    let mut old: Vec<PathBuf> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    old.sort();
    let keep_from = old.len().saturating_sub(KEEP - 1);
    for path in &old[..keep_from] {
        let _ = std::fs::remove_dir_all(path);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    // Zero-padded, so the names sort by time.
    base.join(format!("{now:020}"))
}

/// Deletes every received copy, as a session starts.
pub fn clear(base: &Path) {
    let _ = std::fs::remove_dir_all(base);
}

/// One thing to send: a folder, or a file with where to read it and its size.
struct Entry {
    path: String,
    file: Option<(PathBuf, u64)>,
}

/// Lists the copied items and everything in the copied folders, and checks
/// them against the limits. Links are skipped: they could lead in a circle
/// or outside what was copied.
fn list(roots: &[PathBuf]) -> anyhow::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut total = 0u64;
    for root in roots {
        let name = root
            .file_name()
            .with_context(|| format!("{} has no name", root.display()))?
            .to_string_lossy()
            .into_owned();
        walk(root, name, &mut entries, &mut total)?;
    }
    Ok(entries)
}

fn walk(
    path: &Path,
    name: String,
    entries: &mut Vec<Entry>,
    total: &mut u64,
) -> anyhow::Result<()> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    ensure!(
        entries.len() < MAX_FILES as usize,
        "more than {MAX_FILES} files were copied"
    );
    ensure!(name.len() <= MAX_PATH_LEN, "a copied path is too long");
    if meta.is_dir() {
        entries.push(Entry {
            path: name.clone(),
            file: None,
        });
        let mut children: Vec<_> = std::fs::read_dir(path)
            .with_context(|| format!("could not read {}", path.display()))?
            .flatten()
            .collect();
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let child_name = format!("{name}/{}", child.file_name().to_string_lossy());
            walk(&child.path(), child_name, entries, total)?;
        }
    } else {
        *total += meta.len();
        ensure!(
            *total <= MAX_FILES_LEN,
            "the copied files are more than {} MB",
            MAX_FILES_LEN / (1024 * 1024)
        );
        entries.push(Entry {
            path: name,
            file: Some((path.to_path_buf(), meta.len())),
        });
    }
    Ok(())
}

async fn write_str(out: &mut (impl AsyncWrite + Unpin), s: &str) -> anyhow::Result<()> {
    out.write_u32_le(s.len() as u32).await?;
    out.write_all(s.as_bytes()).await?;
    Ok(())
}

async fn read_str(input: &mut (impl AsyncRead + Unpin)) -> anyhow::Result<String> {
    let len = input.read_u32_le().await? as usize;
    ensure!(len <= MAX_PATH_LEN, "a file path is too long");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes).await?;
    String::from_utf8(bytes).context("a file path is not UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn round_trip(clip: Clip, folder: &Path) -> anyhow::Result<Clip> {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let writer = tokio::spawn(async move { write(&mut a, clip).await });
        let got = read(&mut b, folder).await;
        writer.await??;
        got
    }

    #[tokio::test]
    async fn an_image_arrives_as_it_was_sent() {
        let dir = tempfile::tempdir().unwrap();
        let png = vec![7u8; 100_000];
        let got = round_trip(Clip::Image(png.clone()), dir.path())
            .await
            .unwrap();
        assert_eq!(got, Clip::Image(png));
    }

    #[tokio::test]
    async fn copied_files_and_folders_arrive_with_their_contents() {
        let from = tempfile::tempdir().unwrap();
        let photos = from.path().join("photos");
        std::fs::create_dir_all(photos.join("2024").join("empty")).unwrap();
        std::fs::write(photos.join("2024").join("beach.jpg"), vec![1u8; 200_000]).unwrap();
        std::fs::write(from.path().join("notes.txt"), b"hello").unwrap();

        let to = tempfile::tempdir().unwrap();
        let folder = to.path().join("copy");
        let got = round_trip(
            Clip::Files(vec![photos.clone(), from.path().join("notes.txt")]),
            &folder,
        )
        .await
        .unwrap();
        assert_eq!(
            got,
            Clip::Files(vec![folder.join("photos"), folder.join("notes.txt")])
        );
        assert_eq!(
            std::fs::read(folder.join("photos/2024/beach.jpg")).unwrap(),
            vec![1u8; 200_000]
        );
        assert_eq!(std::fs::read(folder.join("notes.txt")).unwrap(), b"hello");
        assert!(folder.join("photos/2024/empty").is_dir());
    }

    #[tokio::test]
    async fn a_path_that_leaves_the_folder_is_refused() {
        let mut bytes = vec![FILES];
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.push(FILE);
        let path = b"../escaped.txt";
        bytes.extend_from_slice(&(path.len() as u32).to_le_bytes());
        bytes.extend_from_slice(path);
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.push(b'x');

        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("copy");
        assert!(read(&mut bytes.as_slice(), &folder).await.is_err());
        assert!(!dir.path().join("escaped.txt").exists());
    }

    #[tokio::test]
    async fn files_bigger_than_they_said_are_refused() {
        let mut bytes = vec![FILES];
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        bytes.push(FILE);
        bytes.extend_from_slice(&5u32.to_le_bytes());
        bytes.extend_from_slice(b"a.txt");
        bytes.extend_from_slice(&10u64.to_le_bytes());
        bytes.extend_from_slice(&[0; 10]);
        let dir = tempfile::tempdir().unwrap();
        assert!(read(&mut bytes.as_slice(), dir.path()).await.is_err());
    }

    #[test]
    fn old_copies_are_deleted_but_the_one_before_the_newest() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "00000000000000000001",
            "00000000000000000002",
            "00000000000000000003",
        ] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        let new = new_folder(dir.path());
        assert!(!dir.path().join("00000000000000000001").exists());
        assert!(!dir.path().join("00000000000000000002").exists());
        assert!(dir.path().join("00000000000000000003").exists());
        assert!(*new.file_name().unwrap().to_string_lossy() > *"00000000000000000003");
    }
}
