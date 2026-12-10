//! Protocol and shared types for periscope.
//!
//! Both the host and the viewer depend on this crate, so it holds what they
//! must agree on: the wire messages, how video frames are cut into datagrams,
//! the key table and the names used for discovery. It has no OS or UI code,
//! so it can be tested anywhere.

pub mod clipboard;
pub mod cursor;
pub mod files;
pub mod h264;
pub mod hosts;
pub mod identity;
pub mod keys;
pub mod launchd;
pub mod local_session;
pub mod pairing;
pub mod permissions;
pub mod scale;
pub mod service;
pub mod stats;
pub mod trust;
pub mod video;
pub mod wire;
pub mod yuv;

/// Bumped whenever a message changes in a way an older peer cannot read.
/// The host refuses a viewer with another version, naming both apps' versions.
pub const PROTOCOL_VERSION: u32 = 6;

/// The ALPN name both ends put in the TLS handshake, so a QUIC peer that is
/// not periscope fails at once.
pub const ALPN: &[u8] = b"periscope/1";

/// The mDNS service type a host announces on the LAN.
pub const SERVICE_TYPE: &str = "_periscope._udp.local.";

/// The UDP port a host listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 47_800;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_type_is_a_valid_mdns_udp_service() {
        assert!(SERVICE_TYPE.starts_with('_'));
        assert!(SERVICE_TYPE.ends_with("._udp.local."));
    }
}
