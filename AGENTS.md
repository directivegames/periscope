# AGENTS.md

Notes for coding agents working on periscope. Humans: start with [README.md](README.md) (users) and [docs/development.md](docs/development.md) (developers).

periscope is a LAN-only remote desktop in Rust for Windows and macOS. The main platform for development is Windows.

## Where things are

- `crates/periscope-core`: what both ends agree on, with no OS or UI code: `wire` (control messages), `video` (frames to datagrams and back), `keys` (HID usage to OS key codes, and the Ctrl and Command swap), `scale` (frame sizes), `cursor` (pointer images), `clipboard` (`ClipboardSync`, which stops copies echoing back, the limits, and `safe_path` for received files), `h264` (NAL units, keyframes), `yuv` (NV12 and its colour rules), `identity` (certificates, the data folder), `local_session` (the file that tells the viewer on the same computer who is connected to its host), `permissions` (the file in which the host says which macOS permissions it has), `trust` (paired peers), `pairing` (SPAKE2 and the proofs), `stats` (frame rate, bitrate and timings, and how the viewer shows them), `launchd` (the macOS service's agent file), `service` (whether this computer's host service is in order, for the viewer's list).
- `crates/periscope-host`: runs on the machine being controlled. `capture` (the `Source` trait and the send loop), `gpu` (Windows: DXGI duplication, the D3D11 video processor, Media Foundation hardware encoders; macOS, in `gpu_macos`: ScreenCaptureKit and VideoToolbox), `software` (DXGI read back to memory on Windows, xcap on macOS) and `encode` (OpenH264), `screens` (the list of screens, DPI awareness), `input` (enigo; `SendInput` for mouse moves on Windows), `cursor` (the pointer's shape and position), `desktop` (following input onto the lock screen's desktop), `awake` (keeping the computer and display awake during a session), `permissions` (checking Screen Recording and Accessibility and telling the list), `program` (noticing the host's own program file was replaced, so the service's host starts the new one), `service` (running as a service: `windows`, the Windows service; `macos`, the launchd agent), and `main` (QUIC, mDNS, the session).
- `crates/periscope-viewer`: runs on the machine you sit at. The binary is `periscope`. `hosts_window` (the list of hosts, in GPUI and GPUI Kit as in grit; each session it starts is a process of its own), `discover` (mDNS), `net` (QUIC, the decode thread), `decode` (the `Decoder` trait and OpenH264), `mf_decode` (Windows: Media Foundation with DXVA), `zero_copy` (decoded pictures shared with wgpu on the GPU, by D3D11 and D3D12 shared textures and fences; memory elsewhere), `window` (winit and wgpu, input events, the host's pointer, the stats in the title and overlay), `overlay` (the stats overlay's text, drawn on the CPU), `keymap` (winit keys to HID usage), `service` (macOS: installing, removing and checking the host service from the list).
- `crates/periscope-clipboard`: clipboard sharing for both ends: `watch` (arboard on a thread), `stream` (images and files on QUIC streams of their own), and `Sharing`, which runs both for one connection.
- Updates come from the [`dg-update`](https://crates.io/crates/dg-update) crate of [dg-app-kit](https://github.com/directivegames/dg-app-kit), shared with grit, model-viewer and winnow: the latest release, the checksum, where the installed copy is, running the setup or replacing the app bundle. `app-spec.rs` describes periscope to it (release file names, bundle, AppId); the host's `update` includes it and decides when. The viewer's footer line, its colour themes and the theme button with its list (and the saved choice, `theme.json`) are [`dg-ui`](https://crates.io/crates/dg-ui)'s, shared with grit and winnow: change what the update line says, the themes or the list there, not here.
- `xtask`: `cargo xtask dist` builds the installer for this platform in `target/dist`, with [`dg-dist`](https://crates.io/crates/dg-dist) from dg-app-kit.
- `platform/windows`: the Inno Setup script, which also installs, restarts and removes the service. `platform/macos`: the app bundle (`bundle.sh`, `Info.plist`). Each has the `README.txt` that goes with the installer.
- `.github/workflows`: `ci.yml` (format, clippy, tests on Windows and macOS) and `release.yml` (build and smoke-test both installers; publish them for a `v*` tag).
- [CHANGELOG.md](CHANGELOG.md): one section per release, which becomes the release notes.
- [docs/design.md](docs/design.md): the pipeline, the crates we use, and the platform problems we know about.
- [docs/review-2026-12.md](docs/review-2026-12.md): open findings from the December 2026 code review.
- [docs/development.md](docs/development.md): building, testing, environment variables, screenshots, installers and releases.
- README.md is for people who use periscope: keep it short. Options go in [docs/command-line.md](docs/command-line.md), developer notes in docs/development.md.

## Commands

Run all three before saying a change is done:

```powershell
cargo fmt --all
```

```powershell
cargo clippy --workspace --all-targets --locked -- -D warnings
```

```powershell
cargo test --workspace --locked
```

## Rules

- **Test on one machine** with the host's `--view-only` and the viewer's `--snapshot FILE.png`: that checks capture, encode, transport and decode without a window or moving your mouse. Both binaries take `--software`, so all four pairs of GPU and software paths can be checked; they must interoperate. The viewer's `--screen 2` checks a second screen where there is one, and `--every SECONDS` keeps one connection open and saves a frame that often, to watch the host through a change such as the lock screen. Set `PERISCOPE_HOME` to a temp folder, a different one for the host and the viewer, so tests do not change the user's own pairings. Where the installed service already runs, give the test host `--port 47810 --name test-host`, so the two do not clash on the port or in the viewer's list.
- **The service needs an administrator** to install, and it changes the machine. On Windows: a service, a firewall rule, a folder in ProgramData. On macOS (with `sudo`): a launchd agent in `/Library/LaunchAgents`, a firewall entry, a folder in `/Library/Application Support`. Ask the user before installing it to test, and uninstall it after. On macOS a rebuilt host loses Screen Recording permission, so a rebuild while the service is installed leaves it waiting for permission.
- **Latency comes first.** No buffering of frames on either end. Frames stay on the GPU where the platform allows it.
- **Platform code sits behind a trait** in the host and viewer, with one module per OS (`#[cfg(windows)]`, `#[cfg(target_os = "macos")]`). Code above the trait does not use `cfg`.
- **Logic that can be tested belongs in periscope-core.** OS code stays thin.
- **Everything on the wire is encrypted**, even on a LAN. Peers must pair before a host accepts input.
- **Errors:** `anyhow` with `.with_context` saying what failed. Show `format!("{err:#}")` to the user.

- **Updates install code from GitHub as SYSTEM** on machines with the service. Keep the checks: only installed copies update, every download must match the release's `SHA256SUMS.txt`, the service keeps its setup in its own folder that only administrators can change, and it installs only when no viewer is connected. Only `cargo xtask dist` builds look for updates (it sets `PERISCOPE_DIST` at build time); other builds do not unless `PERISCOPE_CHECK_UPDATES` is set; `PERISCOPE_FAKE_VERSION` pretends to be an older version.
- **Releases:** set `version` in `Cargo.toml`, add its section to `CHANGELOG.md`, and push a `v` tag after CI passes. Ask the user before tagging.

## Tests

- Tests live next to the code in `#[cfg(test)] mod tests`.
- Name tests after the behaviour they check, as a sentence: `lost_frame_requests_a_keyframe`.

## Writing style

Code comments, docs, UI text and commit messages use short, plain sentences. Commit messages are one summary line in sentence case, with no prefix and no trailing period.
