# periscope

A remote desktop for your local network, written in Rust. It runs on Windows and macOS.

Run `periscope-host` on the machine you want to control and `periscope` on the machine you sit at. The viewer finds hosts on the LAN by itself; there is no account, cloud relay or port forwarding.

**Status:** early prototype (step 1 of [the plan](docs/design.md#order-of-work)). It works end to end, but see the limits below.

## Use it

On the machine to control:

```powershell
cargo run --release -p periscope-host
```

It prints a six-digit pairing code. On the machine you sit at:

```powershell
cargo run --release -p periscope-viewer -- --code 123456
```

With no address, the viewer looks for hosts on the LAN over mDNS and connects to the first one. To pick a host, give its address: `periscope 192.168.1.20 --code 123456`.

Host options:

- `--view-only`: show the screen but ignore the viewer's mouse and keyboard.
- `--max-width PIXELS`: shrink the screen to at most this width before encoding. The default is 1920, so a 4K screen is sent at 1920x1080.
- `--port PORT`: listen on another UDP port. The default is 47800.

Viewer options:

- `--code CODE`: the pairing code. Without it, the viewer asks.
- `--snapshot FILE.png`: save the first frame and quit, with no window.

## Limits

- The pairing code is a stand-in. Traffic is encrypted, but the viewer does not check the host's certificate yet, so someone on the LAN could sit in the middle.
- Video is encoded in software. Expect about 30 frames per second at 1920x1080 and blurry small text on high-resolution screens.
- Only the primary monitor is shared. The host's cursor is not drawn into the video; the viewer shows its own.
- Keys are sent by position, so Ctrl stays Ctrl between Windows and macOS. Clipboard sharing is not done.
- macOS: the host needs Screen Recording and Accessibility permission, in System Settings > Privacy & Security.
- Windows: input does not reach windows running as administrator, UAC prompts or the lock screen.

## Build

```powershell
cargo build --workspace --release
```

Installing [NASM](https://www.nasm.us/) before building makes the H.264 encoder faster: without it, OpenH264 quietly builds without its assembly code.

See [docs/design.md](docs/design.md) for how it works and [AGENTS.md](AGENTS.md) for the rules the code follows.
