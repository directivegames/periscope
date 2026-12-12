# Development

How to build, test and release periscope. [design.md](design.md) explains how it works, and [AGENTS.md](../AGENTS.md) has the rules the code follows.

## Build and run

```powershell
cargo build --workspace --release
```

```powershell
cargo run --release -p periscope-host
```

```powershell
cargo run --release -p periscope-viewer
```

Installing [NASM](https://www.nasm.us/) first makes the software H.264 encoder faster: without it, OpenH264 quietly builds without its assembly code.

Before a change is done, run what CI runs:

```powershell
cargo fmt --all
```

```powershell
cargo clippy --workspace --all-targets --locked -- -D warnings
```

```powershell
cargo test --workspace --locked
```

## Test on one computer

- Run the host with `--view-only`, so the viewer does not move your mouse, and the viewer with `--snapshot FILE.png`, which checks capture, encode, transport and decode without a window. `--every SECONDS` keeps one connection open and saves a frame that often, to watch the host through a change such as the lock screen. `--screen 2` checks a second screen.
- Both programs take `--software`, so all four pairs of GPU and software paths can be checked. They must work together.
- Set `PERISCOPE_HOME` to a temp folder, a different one for the host and the viewer, so tests do not change your own pairings.
- Where the installed service already runs, give the test host `--port 47810 --name test-host`, so the two do not clash on the port or in the viewer's list. The list leaves out a host with this computer's name.
- On macOS a rebuilt host is a new program to Screen Recording, unless it is signed with the release certificate (`SIGN_IDENTITY`). The service's host then waits for permission: remove **Periscope** from the list in System Settings and add the new build's app. The permission belongs to the app, not to `periscope-host` inside it.

## Environment variables

- `PERISCOPE_HOME`: the data folder (identity, pairings, recent hosts) instead of the usual one.
- `PERISCOPE_CHECK_UPDATES`: development builds look for updates only with this set. Only `cargo xtask dist` makes a release build (it sets `PERISCOPE_DIST` at build time); a plain `cargo build --release` is a development build too.
- `PERISCOPE_LOSE_VIDEO`: the viewer drops this percentage of video datagrams on purpose, in short bursts, to see how the video copes with a poor network. The stats overlay's "Keyframes asked" and "Losses repaired" show what happened.
- `PERISCOPE_FAKE_VERSION`: pretend to be another version, such as `0.0.1`, to try updates.
- `PERISCOPE_DEMO`: with `PERISCOPE_HOME` set too, the viewer's list shows made-up hosts instead of the network. It writes them into that folder. The README's screenshot is taken this way. `PERISCOPE_DEMO=service` also shows the warning about a host service that is not running, and `PERISCOPE_DEMO=permissions` the one about a host without Accessibility.

## Screenshots

For [images/host-list.png](images/host-list.png) and [images/host-list-dark.png](images/host-list-dark.png), open the list with made-up hosts and capture the window as it opens, at about 1000 by 720, scaled to 1200 wide. Pick a light or a dark theme with the palette button; the demo data folder keeps it in `theme.json`:

```powershell
$env:PERISCOPE_HOME = "$env:TEMP\periscope-demo"; $env:PERISCOPE_DEMO = "1"; cargo run -p periscope-viewer
```

## Installers

`cargo xtask dist` builds the installer for this platform in `target/dist`: a setup program on Windows, which needs [Inno Setup 6](https://jrsoftware.org/isinfo.php), and a disk image on macOS. The Inno Setup script and the app bundle files are in `platform/`. The packaging and the updater come from [dg-app-kit](https://github.com/directivegames/dg-app-kit) (`dg-dist`, `dg-update`), shared with grit and model-viewer; `app-spec.rs` holds periscope's release names. Its README says how to try a change to the kit here before it is published.

## Releases

1. Set `version` in `Cargo.toml` and run `cargo update --workspace`.
2. Add a `## VERSION (date)` section to [CHANGELOG.md](../CHANGELOG.md). It becomes the release notes, and the release fails without it.
3. Push, then push a tag such as `v0.2.0`.

The macOS app is signed with Directive Games Limited's Developer ID (team `63VNMJ4FJ2`), the certificate the Genesys apps use, and notarized by Apple. They are organization secrets of directivegames, shared with the repositories that sign Mac apps, under the names genesys-monorepo also uses: `APPLE_CERTIFICATE` (the `.p12`, base64) and `APPLE_CERTIFICATE_PASSWORD` for signing, `APPLE_ID` and `APPLE_APP_SPECIFIC_PASSWORD` for the notary service, and `APPLE_TEAM_ID`. A repository secret of the same name would take their place in that repository. A tag fails without the certificate, and checks that the app carries the team's signature, has the hardened runtime, and is notarized with the ticket stapled to the app and the disk image. macOS ties Screen Recording and Accessibility to the team, not to one certificate, so a renewed Developer ID keeps them. To sign a local build the same way, set `SIGN_IDENTITY` to the identity's full name; with the three notary variables too, `cargo xtask dist` notarizes it.

The release workflow (`.github/workflows/release.yml`) builds both installers, smoke-tests them on GitHub's machines (install with the service, a snapshot through it, an update, uninstall), and publishes them with a `SHA256SUMS.txt`. Installed copies then update to it. The macOS build is for Apple silicon only. Compiled dependencies come from a cache that runs on main save (on a push that changes packaging or `Cargo.lock`, and every Monday so it does not expire); a tag can only read caches made on main. If a release seems slow, check that the last main run of the Release workflow saved one, or start it from Actions on main. CI (`.github/workflows/ci.yml`) runs format, clippy and tests on Windows and macOS for every push.
