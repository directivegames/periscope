//! The peers a machine has paired with.
//!
//! A plain text file, one peer per line: the certificate fingerprint in hex,
//! a space, and the name the peer gave when it paired. People can read it,
//! and delete a line to unpair one peer.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::files;
use crate::identity::Fingerprint;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub fingerprint: Fingerprint,
    pub name: String,
}

#[derive(Debug)]
pub struct TrustStore {
    path: PathBuf,
    peers: Vec<Peer>,
}

impl TrustStore {
    /// Loads the store, or starts an empty one if the file is not there.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            peers: read(path)?,
        })
    }

    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    pub fn get(&self, fingerprint: Fingerprint) -> Option<&Peer> {
        self.peers.iter().find(|p| p.fingerprint == fingerprint)
    }

    /// Adds a peer, or renames it if it is already there, and saves.
    pub fn add(&mut self, fingerprint: Fingerprint, name: &str) -> anyhow::Result<()> {
        // A name is one line; anything else would break the file.
        let name: String = name.chars().filter(|c| !c.is_control()).collect();
        self.change(|peers| {
            match peers.iter_mut().find(|p| p.fingerprint == fingerprint) {
                Some(peer) => peer.name = name,
                None => peers.push(Peer { fingerprint, name }),
            }
            true
        })
    }

    /// Forgets one peer and saves. Returns whether it was there.
    pub fn remove(&mut self, fingerprint: Fingerprint) -> anyhow::Result<bool> {
        let mut found = false;
        self.change(|peers| {
            let before = peers.len();
            peers.retain(|p| p.fingerprint != fingerprint);
            found = peers.len() != before;
            found
        })?;
        Ok(found)
    }

    /// Forgets every peer and saves.
    pub fn clear(&mut self) -> anyhow::Result<()> {
        self.change(|peers| {
            peers.clear();
            true
        })
    }

    /// Applies `change` to the peers in the file as it is now, not as it was
    /// loaded, so another process's pairings are kept. `change` returns
    /// whether it changed anything worth saving.
    fn change(&mut self, change: impl FnOnce(&mut Vec<Peer>) -> bool) -> anyhow::Result<()> {
        let _lock = files::lock(&self.path)?;
        let mut peers = read(&self.path)?;
        if change(&mut peers) {
            let text: String = peers
                .iter()
                .map(|p| format!("{} {}\n", p.fingerprint.to_hex(), p.name))
                .collect();
            files::write_atomic(&self.path, text.as_bytes())?;
        }
        self.peers = peers;
        Ok(())
    }
}

/// The peers in the file at `path`, or none if it is not there.
fn read(path: &Path) -> anyhow::Result<Vec<Peer>> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text).with_context(|| format!("could not read {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err).with_context(|| format!("could not read {}", path.display())),
    }
}

fn parse(text: &str) -> anyhow::Result<Vec<Peer>> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let (hex, name) = line.split_once(' ').unwrap_or((line, ""));
            Ok(Peer {
                fingerprint: Fingerprint::from_hex(hex.trim())?,
                name: name.trim().to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_are_saved_and_loaded_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.txt");
        let a = Fingerprint::of(b"a");
        let b = Fingerprint::of(b"b");

        let mut store = TrustStore::load(&path).unwrap();
        assert!(store.peers().is_empty());
        store.add(a, "laptop").unwrap();
        store.add(b, "desk\npc").unwrap();
        store.add(a, "my laptop").unwrap();

        let store = TrustStore::load(&path).unwrap();
        assert_eq!(store.peers().len(), 2);
        assert_eq!(store.get(a).unwrap().name, "my laptop");
        assert_eq!(store.get(b).unwrap().name, "deskpc");
        assert!(store.get(Fingerprint::of(b"c")).is_none());
    }

    #[test]
    fn clear_forgets_every_peer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.txt");
        let mut store = TrustStore::load(&path).unwrap();
        store.add(Fingerprint::of(b"a"), "laptop").unwrap();
        store.clear().unwrap();
        assert!(TrustStore::load(&path).unwrap().peers().is_empty());
    }

    #[test]
    fn remove_forgets_one_peer() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.txt");
        let mut store = TrustStore::load(&path).unwrap();
        let (a, b) = (Fingerprint::of(b"a"), Fingerprint::of(b"b"));
        store.add(a, "laptop").unwrap();
        store.add(b, "desk").unwrap();
        assert!(store.remove(a).unwrap());
        assert!(!store.remove(a).unwrap());
        let store = TrustStore::load(&path).unwrap();
        assert!(store.get(a).is_none());
        assert!(store.get(b).is_some());
    }

    #[test]
    fn two_stores_on_one_file_keep_each_others_peers() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.txt");
        let (a, b) = (Fingerprint::of(b"a"), Fingerprint::of(b"b"));
        let mut first = TrustStore::load(&path).unwrap();
        let mut second = TrustStore::load(&path).unwrap();
        first.add(a, "laptop").unwrap();
        second.add(b, "desk").unwrap();
        // The second store also learns of the first one's peer.
        assert!(second.get(a).is_some());
        let store = TrustStore::load(&path).unwrap();
        assert_eq!(store.get(a).unwrap().name, "laptop");
        assert_eq!(store.get(b).unwrap().name, "desk");

        // Removing through the first store keeps the second one's peer.
        assert!(first.remove(a).unwrap());
        let store = TrustStore::load(&path).unwrap();
        assert!(store.get(a).is_none());
        assert!(store.get(b).is_some());
    }

    #[test]
    fn a_damaged_file_is_an_error_not_an_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("trusted.txt");
        std::fs::write(&path, "not-a-fingerprint laptop\n").unwrap();
        assert!(TrustStore::load(&path).is_err());
    }
}
