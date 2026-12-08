//! The viewer: runs on the machine you sit at.
//!
//! It will list hosts found over mDNS, connect over QUIC, decode H.264 frames
//! and draw them with wgpu, and send mouse and keyboard input back.
//! See docs/design.md.

fn main() {
    println!(
        "periscope {} (protocol {}), not implemented yet: would browse for {}",
        env!("CARGO_PKG_VERSION"),
        periscope_core::PROTOCOL_VERSION,
        periscope_core::SERVICE_TYPE,
    );
}
