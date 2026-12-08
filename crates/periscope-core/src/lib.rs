//! Protocol and shared types for periscope.
//!
//! Both the host and the viewer depend on this crate, so it holds what they
//! must agree on: the wire messages, the protocol version and the names used
//! for discovery. It has no OS or UI code, so it can be tested anywhere.

/// Bumped whenever a message changes in a way an older peer cannot read.
pub const PROTOCOL_VERSION: u32 = 1;

/// The mDNS service type a host announces on the LAN.
pub const SERVICE_TYPE: &str = "_periscope._udp.local.";

/// The UDP port a host listens on unless told otherwise.
pub const DEFAULT_PORT: u16 = 47_800;

/// A mouse button, as the viewer reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Input the viewer sends to the host. Positions are in host screen pixels.
#[derive(Debug, Clone, PartialEq)]
pub enum InputEvent {
    MouseMove {
        x: i32,
        y: i32,
    },
    MouseButton {
        button: MouseButton,
        pressed: bool,
    },
    Scroll {
        dx: f32,
        dy: f32,
    },
    /// A key by its USB HID usage code, so layouts on the two machines can differ.
    Key {
        usage: u16,
        pressed: bool,
    },
}

/// Messages on the reliable control stream. Video frames go separately, as datagrams.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    Hello {
        protocol_version: u32,
    },
    Input(InputEvent),
    /// The viewer lost frames and needs a keyframe to recover.
    RequestKeyframe,
    Clipboard(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_type_is_a_valid_mdns_udp_service() {
        assert!(SERVICE_TYPE.starts_with('_'));
        assert!(SERVICE_TYPE.ends_with("._udp.local."));
    }
}
