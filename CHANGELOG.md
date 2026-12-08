# Changelog

Each release has a section here; the release workflow uses it as the release notes.

## 0.1.0 (2026-12-09)

The first release: a remote desktop for your local network, for Windows and macOS.

- The viewer finds hosts on the LAN by itself. A viewer pairs with a host once, with a six-digit code, and the two remember each other after that.
- On Windows the screen is captured and encoded on the GPU, and a 4K screen runs at 60 frames per second. Elsewhere it is encoded in software.
- Several screens: Ctrl+Alt+Shift+1 to 9 switch between them. The host's pointer is shown, and clipboard text is shared both ways.
- On Windows the host can run as a service, which also shows the lock screen and UAC prompts, and Ctrl+Alt+End presses Ctrl+Alt+Del on the host.
- Installers for Windows and macOS. Installed copies update themselves from GitHub releases.
