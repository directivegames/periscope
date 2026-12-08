//! A machine's long-lived TLS identity, and where periscope keeps its files.
//!
//! Each machine makes one self-signed certificate the first time it runs and
//! keeps it. Peers recognise each other by the certificate's fingerprint after
//! pairing, so the certificate must not change between runs.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// The folder periscope keeps its identity and trusted peers in.
/// `PERISCOPE_HOME` overrides it, so tests do not touch the user's real pairings.
pub fn data_dir() -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os("PERISCOPE_HOME") {
        return Ok(PathBuf::from(dir));
    }
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    };
    Ok(base
        .context("could not find the folder for app data")?
        .join("periscope"))
}

/// A certificate and its private key, both DER.
#[derive(Debug, Clone)]
pub struct Identity {
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl Identity {
    /// Loads `<role>-cert.der` and `<role>-key.der` from `dir`, or makes and
    /// saves them if they are not there. `role` keeps the host's and the
    /// viewer's identities apart when both run on one machine.
    pub fn load_or_create(dir: &Path, role: &str) -> anyhow::Result<Self> {
        let cert_path = dir.join(format!("{role}-cert.der"));
        let key_path = dir.join(format!("{role}-key.der"));
        if cert_path.exists() && key_path.exists() {
            return Ok(Self {
                cert_der: std::fs::read(&cert_path)
                    .with_context(|| format!("could not read {}", cert_path.display()))?,
                key_der: std::fs::read(&key_path)
                    .with_context(|| format!("could not read {}", key_path.display()))?,
            });
        }

        let cert = rcgen::generate_simple_self_signed(vec!["periscope".to_string()])
            .context("could not make a certificate")?;
        let identity = Self {
            cert_der: cert.cert.der().to_vec(),
            key_der: cert.signing_key.serialize_der(),
        };
        std::fs::create_dir_all(dir)
            .with_context(|| format!("could not create {}", dir.display()))?;
        // The key first: a certificate without its key would be useless.
        std::fs::write(&key_path, &identity.key_der)
            .with_context(|| format!("could not write {}", key_path.display()))?;
        std::fs::write(&cert_path, &identity.cert_der)
            .with_context(|| format!("could not write {}", cert_path.display()))?;
        Ok(identity)
    }

    pub fn fingerprint(&self) -> Fingerprint {
        Fingerprint::of(&self.cert_der)
    }
}

/// The SHA-256 of a certificate, which names a peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of(cert_der: &[u8]) -> Self {
        let digest = ring::digest::digest(&ring::digest::SHA256, cert_der);
        Self(digest.as_ref().try_into().expect("SHA-256 is 32 bytes"))
    }

    pub fn to_hex(self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn from_hex(hex: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(hex.len() == 64, "a fingerprint is 64 hex digits");
        let mut bytes = [0u8; 32];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16)
                .with_context(|| format!("{hex} is not hex"))?;
        }
        Ok(Self(bytes))
    }

    /// The first eight bytes, grouped, for people to compare by eye.
    pub fn short(self) -> String {
        self.0[..8]
            .chunks(2)
            .map(|pair| format!("{:02x}{:02x}", pair[0], pair[1]))
            .collect::<Vec<_>>()
            .join("-")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_identity_is_made_once_and_then_loaded_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "host").unwrap();
        let again = Identity::load_or_create(dir.path(), "host").unwrap();
        assert_eq!(first.cert_der, again.cert_der);
        assert_eq!(first.key_der, again.key_der);
        let viewer = Identity::load_or_create(dir.path(), "viewer").unwrap();
        assert_ne!(first.fingerprint(), viewer.fingerprint());
    }

    #[test]
    fn fingerprints_read_back_from_hex() {
        let fp = Fingerprint::of(b"certificate");
        assert_eq!(Fingerprint::from_hex(&fp.to_hex()).unwrap(), fp);
        assert_eq!(fp.short().len(), 19);
        assert!(Fingerprint::from_hex("abc").is_err());
        assert!(Fingerprint::from_hex(&"zz".repeat(32)).is_err());
    }
}
