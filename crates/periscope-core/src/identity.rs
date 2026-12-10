//! A machine's long-lived TLS identity, and where periscope keeps its files.
//!
//! Each machine makes one self-signed certificate the first time it runs and
//! keeps it. Peers recognise each other by the certificate's fingerprint after
//! pairing, so the certificate must not change between runs.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::files;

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
        if let Some(identity) = Self::load(&cert_path, &key_path)? {
            return Ok(identity);
        }

        // Two processes starting for the first time at once must not each
        // make their own: one makes it, and the other then loads it.
        let _lock = files::lock(&key_path)?;
        if let Some(identity) = Self::load(&cert_path, &key_path)? {
            return Ok(identity);
        }
        let cert = rcgen::generate_simple_self_signed(vec!["periscope".to_string()])
            .context("could not make a certificate")?;
        let identity = Self {
            cert_der: cert.cert.der().to_vec(),
            key_der: cert.signing_key.serialize_der(),
        };
        // The key first: a certificate without its key would be useless.
        files::write_atomic_private(&key_path, &identity.key_der)?;
        files::write_atomic(&cert_path, &identity.cert_der)?;
        Ok(identity)
    }

    /// Both files, or `None` if either is missing. Damaged files are an
    /// error, not a reason to make a new identity: that would quietly undo
    /// every pairing.
    fn load(cert_path: &Path, key_path: &Path) -> anyhow::Result<Option<Self>> {
        if !(cert_path.exists() && key_path.exists()) {
            return Ok(None);
        }
        let identity = Self {
            cert_der: std::fs::read(cert_path)
                .with_context(|| format!("could not read {}", cert_path.display()))?,
            key_der: std::fs::read(key_path)
                .with_context(|| format!("could not read {}", key_path.display()))?,
        };
        identity.check().with_context(|| {
            format!(
                "{} and {} are damaged or do not belong together. Move both \
                 away to make a new identity; paired computers must then pair again",
                cert_path.display(),
                key_path.display()
            )
        })?;
        Ok(Some(identity))
    }

    /// The key must be a private key, and its public key must be the one in
    /// the certificate. The certificate holds the public key as it is, so
    /// finding those bytes in it is enough.
    fn check(&self) -> anyhow::Result<()> {
        use rcgen::PublicKeyData;
        let key = rcgen::KeyPair::try_from(self.key_der.as_slice())
            .context("the key is not a private key")?;
        let public = key.subject_public_key_info();
        anyhow::ensure!(
            self.cert_der
                .windows(public.len())
                .any(|part| part == public.as_slice()),
            "the certificate is not for this key"
        );
        Ok(())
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
        // Checked byte by byte first: slicing text that is not ASCII could
        // panic, and `from_str_radix` would take a leading `+`.
        anyhow::ensure!(
            hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "a fingerprint is 64 hex digits"
        );
        let mut bytes = [0u8; 32];
        for (byte, pair) in bytes.iter_mut().zip(hex.as_bytes().chunks(2)) {
            let pair = std::str::from_utf8(pair).context("a fingerprint is ASCII")?;
            *byte = u8::from_str_radix(pair, 16).with_context(|| format!("{hex} is not hex"))?;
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
    fn a_damaged_key_is_an_error_and_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path(), "host").unwrap();
        let key = dir.path().join("host-key.der");
        std::fs::write(&key, b"not a key").unwrap();
        let err = Identity::load_or_create(dir.path(), "host").unwrap_err();
        assert!(format!("{err:#}").contains("pair again"), "{err:#}");
        assert_eq!(std::fs::read(&key).unwrap(), b"not a key");
    }

    #[test]
    fn a_certificate_for_another_key_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path(), "host").unwrap();
        Identity::load_or_create(dir.path(), "viewer").unwrap();
        std::fs::copy(
            dir.path().join("viewer-cert.der"),
            dir.path().join("host-cert.der"),
        )
        .unwrap();
        assert!(Identity::load_or_create(dir.path(), "host").is_err());
    }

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
    fn processes_starting_at_once_all_use_the_identity_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let made: Vec<Identity> = std::thread::scope(|scope| {
            let starts: Vec<_> = (0..4)
                .map(|_| scope.spawn(|| Identity::load_or_create(dir.path(), "viewer").unwrap()))
                .collect();
            starts.into_iter().map(|s| s.join().unwrap()).collect()
        });
        let on_disk = Identity::load_or_create(dir.path(), "viewer").unwrap();
        for identity in made {
            assert_eq!(identity.cert_der, on_disk.cert_der);
            assert_eq!(identity.key_der, on_disk.key_der);
        }
    }

    #[test]
    fn a_certificate_without_its_key_is_made_again() {
        let dir = tempfile::tempdir().unwrap();
        let first = Identity::load_or_create(dir.path(), "host").unwrap();
        std::fs::remove_file(dir.path().join("host-key.der")).unwrap();
        let again = Identity::load_or_create(dir.path(), "host").unwrap();
        assert_ne!(first.cert_der, again.cert_der);
        assert_eq!(
            std::fs::read(dir.path().join("host-key.der")).unwrap(),
            again.key_der
        );
    }

    #[test]
    fn fingerprints_read_back_from_hex() {
        let fp = Fingerprint::of(b"certificate");
        assert_eq!(Fingerprint::from_hex(&fp.to_hex()).unwrap(), fp);
        assert_eq!(fp.short().len(), 19);
        assert!(Fingerprint::from_hex("abc").is_err());
        assert!(Fingerprint::from_hex(&"zz".repeat(32)).is_err());
    }

    #[test]
    fn a_fingerprint_with_text_that_is_not_ascii_is_an_error() {
        // 64 bytes, but "é" is two of them and would split a character.
        let text = format!("a{}", "é".repeat(31)) + "a";
        assert_eq!(text.len(), 64);
        assert!(Fingerprint::from_hex(&text).is_err());
    }

    #[test]
    fn a_fingerprint_with_a_plus_sign_is_refused() {
        let text = format!("+a{}", "0".repeat(62));
        assert_eq!(text.len(), 64);
        assert!(Fingerprint::from_hex(&text).is_err());
    }
}
