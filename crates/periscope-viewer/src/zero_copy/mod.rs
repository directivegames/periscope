//! Decoded pictures that stay on the GPU.
//!
//! The decoder and the window use different graphics APIs (on Windows,
//! D3D11 and wgpu on D3D12), so a picture used to go through memory: about
//! 12 MB each way for a 4K frame. Where both use the same GPU, the decoder
//! copies each picture into a texture both can open, and the two take turns
//! with shared fences on the GPU, without the CPU waiting.
//!
//! The window says it can take such pictures by publishing its GPU in a
//! [`Target`]. Until it does, if it uses another GPU, or if anything fails,
//! pictures go through memory as before.

#[cfg(windows)]
mod d3d;
#[cfg(windows)]
pub use d3d::*;

#[cfg(not(windows))]
mod none;
#[cfg(not(windows))]
pub use none::*;
