# Design

periscope streams a screen from a host to a viewer on the same LAN, and sends mouse and keyboard input back. Both ends run on Windows and macOS.

## Pipeline

```
host:   capture -> encode (H.264) -> QUIC datagrams ----\
                                                         LAN
viewer: draw (wgpu) <- decode <- QUIC datagrams <-------/
viewer: input --------> QUIC control stream ----------> host: inject input
```

## Parts and crates

| Part | Windows | macOS | Crates |
|---|---|---|---|
| Capture | DXGI Desktop Duplication | ScreenCaptureKit (macOS 12.3+) | `xcap`'s video recorder covers both. Step 3 may go to the OS APIs for GPU frames. |
| Encode | Media Foundation, or NVENC / QSV / AMF | VideoToolbox, low-latency mode | `openh264` first (software, both); then `videotoolbox` and `windows` (`IMFTransform`) |
| Transport | | | `quinn`: datagrams for video, a reliable stream for control |
| Discovery | | | `mdns-sd`, service `_periscope._udp.local.` |
| Input | `SendInput` | `CGEvent` | `enigo`, or the OS APIs directly |
| Clipboard | | | `arboard` |
| Viewer window | | | `winit` + `wgpu` |
| Pairing | | | QUIC TLS with a self-signed certificate per device, a short pairing code (SPAKE2), then the certificate is pinned |

## The wire

- **Control stream:** one QUIC bidirectional stream, opened by the viewer. Each message is a `u32` length and a small binary message (`periscope_core::wire`). The viewer sends `Hello` with the pairing code; the host answers `Welcome` or `Rejected`. After that the viewer sends `Input` and `RequestKeyframe`.
- **Video:** QUIC datagrams. Each encoded frame is cut into chunks with a 9-byte header: frame id, chunk index, chunk count, keyframe flag (`periscope_core::video`). The viewer drops a frame with a missing chunk, asks for a keyframe, and skips frames until one arrives.
- **Mouse positions** are fractions of the host screen, so the host can scale the video without breaking input.
- **Keys** are USB HID usage codes, by position. `periscope_core::keys` maps them to Windows virtual keys and macOS key codes.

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

1. **Done.** End to end with the simple parts: `xcap`, `openh264`, `quinn`, `winit` + `wgpu`, `enigo`, `mdns-sd`. See "Step 1 results" below.
2. Pairing and certificate pinning.
3. Hardware encode and decode, and a GPU-only frame path.
4. Clipboard, several monitors, cursor channel.
5. Running as a service: secure desktop on Windows, login screen on macOS.

## Step 1 results

Measured on Windows, host and viewer on the same machine, a 3840x2160 screen:

- OpenH264 in its screen-content mode took 150 ms per 4K frame on a still image and over 2 seconds on a busy one. Camera mode at low complexity is two to three times faster, so the host uses it.
- The host shrinks the screen to at most 1920 wide by default (`--max-width`). At 1920x1080 it runs at about 30 fps, with 27 ms per frame for scaling, colour conversion and encoding.
- OpenH264 builds without its assembly code when NASM is not installed, and says nothing. Installing NASM should make it faster; not measured yet.
- xcap keeps a DXGI duplication alive after its recorder stops, and Windows allows one per screen per process. The host therefore opens the capture once and reuses it for each viewer.

Not checked yet: input injection (the tests ran with `--view-only`), two separate machines, and macOS at all.

## References

- Sunshine and Moonlight (C++): the best public design for low-latency desktop streaming.
- RustDesk: solves the same problems in Rust, but is AGPL. Read it for ideas; do not copy code.
- IronRDP: an RDP implementation in Rust, if we ever want to accept standard RDP clients.
