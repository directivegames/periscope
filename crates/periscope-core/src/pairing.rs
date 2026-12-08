//! Pairing two machines with the short code the host shows.
//!
//! The TLS certificates are self-signed, so TLS alone cannot tell the real
//! host from someone in the middle. Pairing fixes that: both sides run SPAKE2
//! with the code as the password, and then prove to each other that they
//! know the resulting key *and* saw the same two certificates. Someone in the
//! middle has two separate TLS sessions with different certificates, so the
//! proofs do not match, and SPAKE2 gives them one guess of the code per
//! attempt instead of letting them test codes offline.
//!
//! Once paired, each side keeps the other's fingerprint and later connections
//! need no code.

use anyhow::{Context, ensure};
use ring::hmac;
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::identity::Fingerprint;

/// Which side of the pairing this is. SPAKE2 needs the two sides to differ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Viewer,
    Host,
}

/// A pairing in progress: SPAKE2 started, waiting for the peer's message.
pub struct Pairing {
    role: Role,
    state: Spake2<Ed25519Group>,
}

/// The shared key, once both SPAKE2 messages are in.
pub struct Keyed {
    role: Role,
    key: hmac::Key,
    host: Fingerprint,
    viewer: Fingerprint,
}

impl Pairing {
    /// Starts pairing. Returns the message to send to the peer.
    pub fn start(role: Role, code: &str) -> (Self, Vec<u8>) {
        let password = Password::new(code.trim().as_bytes());
        let viewer = Identity::new(b"periscope viewer");
        let host = Identity::new(b"periscope host");
        let (state, message) = match role {
            Role::Viewer => Spake2::<Ed25519Group>::start_a(&password, &viewer, &host),
            Role::Host => Spake2::<Ed25519Group>::start_b(&password, &viewer, &host),
        };
        (Self { role, state }, message)
    }

    /// Takes the peer's SPAKE2 message. `host` and `viewer` are the
    /// certificate fingerprints as this side saw them in TLS.
    pub fn finish(
        self,
        peer_message: &[u8],
        host: Fingerprint,
        viewer: Fingerprint,
    ) -> anyhow::Result<Keyed> {
        let key = self
            .state
            .finish(peer_message)
            .map_err(|err| anyhow::anyhow!("pairing message is not valid: {err:?}"))?;
        Ok(Keyed {
            role: self.role,
            key: hmac::Key::new(hmac::HMAC_SHA256, &key),
            host,
            viewer,
        })
    }
}

impl Keyed {
    /// The proof this side sends.
    pub fn proof(&self) -> Vec<u8> {
        hmac::sign(&self.key, &self.transcript(self.role))
            .as_ref()
            .to_vec()
    }

    /// Checks the peer's proof. Fails if the codes differ or the two sides
    /// saw different certificates.
    pub fn verify(&self, peer_proof: &[u8]) -> anyhow::Result<()> {
        let peer = match self.role {
            Role::Viewer => Role::Host,
            Role::Host => Role::Viewer,
        };
        hmac::verify(&self.key, &self.transcript(peer), peer_proof)
            .ok()
            .context("pairing failed: wrong code, or someone is in the middle")
    }

    fn transcript(&self, from: Role) -> Vec<u8> {
        let label: &[u8] = match from {
            Role::Viewer => b"periscope pairing proof from viewer",
            Role::Host => b"periscope pairing proof from host",
        };
        [label, &self.host.0, &self.viewer.0].concat()
    }
}

/// Checks that a code looks like one the host shows, so a typo fails early
/// instead of costing one of the host's allowed attempts.
pub fn check_code(code: &str) -> anyhow::Result<()> {
    let code = code.trim();
    ensure!(
        code.len() == 6 && code.chars().all(|c| c.is_ascii_digit()),
        "the pairing code is six digits"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a whole pairing. Each side passes the fingerprints it saw.
    fn pair(
        viewer_code: &str,
        host_code: &str,
        viewer_saw: (Fingerprint, Fingerprint),
        host_saw: (Fingerprint, Fingerprint),
    ) -> (anyhow::Result<()>, anyhow::Result<()>) {
        let (viewer, to_host) = Pairing::start(Role::Viewer, viewer_code);
        let (host, to_viewer) = Pairing::start(Role::Host, host_code);
        let viewer = viewer
            .finish(&to_viewer, viewer_saw.0, viewer_saw.1)
            .unwrap();
        let host = host.finish(&to_host, host_saw.0, host_saw.1).unwrap();
        (host.verify(&viewer.proof()), viewer.verify(&host.proof()))
    }

    fn fps() -> (Fingerprint, Fingerprint) {
        (
            Fingerprint::of(b"host cert"),
            Fingerprint::of(b"viewer cert"),
        )
    }

    #[test]
    fn the_same_code_and_certificates_pair() {
        let (host_ok, viewer_ok) = pair("123456", "123456", fps(), fps());
        host_ok.unwrap();
        viewer_ok.unwrap();
    }

    #[test]
    fn a_wrong_code_fails_on_both_sides() {
        let (host_ok, viewer_ok) = pair("123456", "654321", fps(), fps());
        assert!(host_ok.is_err());
        assert!(viewer_ok.is_err());
    }

    #[test]
    fn someone_in_the_middle_with_the_right_code_still_fails() {
        // The viewer talks TLS to the attacker's certificate, not the host's.
        let attacker = Fingerprint::of(b"attacker cert");
        let viewer_saw = (attacker, fps().1);
        let host_saw = (fps().0, attacker);
        let (host_ok, viewer_ok) = pair("123456", "123456", viewer_saw, host_saw);
        assert!(host_ok.is_err());
        assert!(viewer_ok.is_err());
    }

    #[test]
    fn a_proof_cannot_be_reflected_back() {
        let (viewer, to_host) = Pairing::start(Role::Viewer, "123456");
        let (host, to_viewer) = Pairing::start(Role::Host, "123456");
        let viewer = viewer.finish(&to_viewer, fps().0, fps().1).unwrap();
        let host = host.finish(&to_host, fps().0, fps().1).unwrap();
        // The host's own proof is not a valid viewer proof.
        assert!(host.verify(&host.proof()).is_err());
        assert!(viewer.verify(&viewer.proof()).is_err());
    }

    #[test]
    fn codes_must_be_six_digits() {
        check_code(" 012345 ").unwrap();
        assert!(check_code("12345").is_err());
        assert!(check_code("12345a").is_err());
    }
}
