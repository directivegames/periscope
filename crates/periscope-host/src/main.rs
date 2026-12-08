//! The host: runs on the machine being controlled.
//!
//! It will announce itself over mDNS, capture the screen (Windows.Graphics.Capture
//! or ScreenCaptureKit), encode it as H.264, send frames over QUIC, and apply
//! input the viewer sends back. See docs/design.md.

fn main() {
    println!(
        "periscope-host {} (protocol {}), not implemented yet: would listen on port {}",
        env!("CARGO_PKG_VERSION"),
        periscope_core::PROTOCOL_VERSION,
        periscope_core::DEFAULT_PORT,
    );
}
