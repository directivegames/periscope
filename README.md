# periscope

A remote desktop for your local network, written in Rust. It runs on Windows and macOS.

Run `periscope-host` on the machine you want to control and `periscope` on the machine you sit at. The viewer finds hosts on the LAN by itself; there is no account, cloud relay or port forwarding.

**Status:** early. Nothing works yet; the binaries only print what they will do.

## Build

```powershell
cargo build --workspace
```

```powershell
cargo run -p periscope-host
```

```powershell
cargo run -p periscope-viewer
```

See [docs/design.md](docs/design.md) for how it works and [AGENTS.md](AGENTS.md) for the rules the code follows.
