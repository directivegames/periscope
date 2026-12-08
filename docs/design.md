# Design

periscope streams a screen from a host to a viewer on the same LAN, and sends mouse and keyboard input back. Both ends run on Windows and macOS.

## Pipeline

```
host:   capture -> encode (H.264) -> QUIC datagrams ----\
                                                         LAN
viewer: draw (wgpu) <- decode <- QUIC datagrams <-------/
viewer: input --------> QUIC control stream ----------> host: inject input
```

## Parts and the crates we plan to use

| Part | Windows | macOS | Crates |
|---|---|---|---|
| Capture | Windows.Graphics.Capture (DXGI Desktop Duplication as fallback) | ScreenCaptureKit (macOS 12.3+) | `windows-capture`, `screencapturekit` |
| Encode | Media Foundation, or NVENC / QSV / AMF | VideoToolbox, low-latency mode | `openh264` first (software, both); then `videotoolbox` and `windows` (`IMFTransform`) |
| Transport | | | `quinn`: datagrams for video, a reliable stream for control |
| Discovery | | | `mdns-sd`, service `_periscope._udp.local.` |
| Input | `SendInput` | `CGEvent` | `enigo`, or the OS APIs directly |
| Clipboard | | | `arboard` |
| Viewer window | | | `winit` + `wgpu` |
| Pairing | | | QUIC TLS with a self-signed certificate per device, a short pairing code (SPAKE2), then the certificate is pinned |

## Latency rules

- H.264 with no B-frames and real-time encoder settings. The viewer shows each frame as soon as it decodes; no buffering.
- On packet loss, the viewer sends `RequestKeyframe` instead of waiting for resends.
- Frames stay on the GPU from capture to encode (D3D11 texture, IOSurface). Copying a 4K frame to the CPU costs milliseconds.
- The cursor goes on its own channel and the viewer draws it, so it feels instant even when video lags.

## Platform problems we know about

**macOS**

- The host needs Screen Recording and Accessibility permission. macOS ties these to the code signature, so an unsigned build is asked again after each rebuild. Sign early.
- The login screen needs a LaunchDaemon plus a per-user agent.

**Windows**

- `SendInput` does not reach elevated windows (UIPI) unless the host is elevated or uses `uiAccess`, which needs a signed binary under Program Files.
- UAC prompts and the lock screen are on the secure desktop. Reaching them needs a SYSTEM service that starts a helper in the user's session on the `winlogon` desktop.
- DXGI Desktop Duplication gives a frame only when the screen changes; Windows.Graphics.Capture streams steadily.

## Order of work

1. End to end with the simple parts: capture, `openh264`, `quinn`, `winit` + `wgpu`, `enigo`, `mdns-sd`.
2. Pairing and certificate pinning.
3. Hardware encode and decode, and a GPU-only frame path.
4. Clipboard, several monitors, cursor channel.
5. Running as a service: secure desktop on Windows, login screen on macOS.

## References

- Sunshine and Moonlight (C++): the best public design for low-latency desktop streaming.
- RustDesk: solves the same problems in Rust, but is AGPL. Read it for ideas; do not copy code.
- IronRDP: an RDP implementation in Rust, if we ever want to accept standard RDP clients.
