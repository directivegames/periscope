# periscope

A remote desktop for your local network, written in Rust. It runs on Windows and macOS.

Run `periscope-host` on the machine you want to control and `periscope` on the machine you sit at. The viewer finds hosts on the LAN by itself; there is no account, cloud relay or port forwarding.

**Status:** early prototype (step 5 of [the plan](docs/design.md#order-of-work)). It works end to end, but see the limits below.

## Install

Download the installer from the [latest release](https://github.com/directivegames/periscope/releases/latest):

- **Windows** (x64, Windows 10 or 11): `periscope-VERSION-windows-x64-setup.exe` installs the viewer (`periscope`) and the host (`periscope host`) into Program Files, with Start menu entries. It needs administrator rights. Tick "Run the host as a service" on a machine you want to control; see [Run as a service](#run-as-a-service-windows).
- **macOS** (Apple silicon and Intel, macOS 12.3 or later): open `periscope-VERSION-macos-universal.dmg` and drag `periscope.app` to Applications. Start the programs in Terminal: `/Applications/periscope.app/Contents/MacOS/periscope-host` on the Mac to control, and `/Applications/periscope.app/Contents/MacOS/periscope` to view.

The builds are not code-signed, so SmartScreen and Gatekeeper warn the first time. The `README.txt` that comes with them says how to open them anyway.

### Updates

Installed copies update themselves from GitHub releases:

- The Windows service looks for a new release when it starts and every 6 hours. It downloads it and installs it as soon as no viewer is connected, without asking.
- The viewer looks when it starts, and when you click Check for updates in its window. On Windows without the service, it downloads the new release and installs it when you close the viewer; this asks for administrator rights. On macOS it installs it at once, for the next start.
- A host you start yourself only says that there is a new release, since a viewer may be using it.
- `periscope --update` or `periscope-host --update` installs the latest release at once. `--version` prints the version.
- The host's `--no-update` turns this off, also for the service: `periscope-host service install --no-update`.

## Use it

On the machine to control, start the host. It prints a six-digit pairing code. On the machine you sit at, start the viewer. From a source checkout:

```powershell
cargo run --release -p periscope-host
```

```powershell
cargo run --release -p periscope-viewer
```

The viewer opens a window that lists hosts:

- **Paired**: hosts this viewer has paired with. Each says whether it is online, in use by another viewer, or offline (not seen on the network; it keeps its last address and when you last used it), how many screens it has, and whether it runs as a service. Connect opens the session in a window of its own. Forget unpairs it.
- **Found on this network**: other hosts that announce themselves over mDNS. Pair connects, the host shows a pairing code on its screen, and you type it in the viewer. Cancel stops pairing.
- This computer is left out, even when it runs a host of its own.
- The box at the top finds a host by name or address. Type an address, such as `192.168.1.20` or `192.168.1.20:47801`, and press Enter or Connect to address to reach a host that is not listed, for example on another network.
- The footer shows this viewer's name and fingerprint, and a new release when there is one. Check for updates asks GitHub again.

From a terminal, `periscope 192.168.1.20` connects to that host with no list, and `periscope --find` connects to the first host found on the LAN, paired ones first. Both ask for the pairing code on the terminal when needed.

### In the window

- The viewer shows the host's main screen first and lists the others when it connects. Ctrl+Alt+Shift+1 to 9 switch to another screen; the title says which one you see.
- Over the picture, your pointer takes the shape of the host's. When your pointer is elsewhere, the host's pointer is drawn where it is, so you can see someone else move it.
- Text you copy on one machine can be pasted on the other.
- Ctrl+Alt+End presses Ctrl+Alt+Del on the host, as in Remote Desktop: Windows keeps Ctrl+Alt+Del on your own machine for itself. On a Mac, Ctrl+Option+Delete works too. The host must run as a service for this.

### Run as a service (Windows)

To reach the lock screen and UAC prompts too, run the host as a Windows service. The installer does this when you tick "Run the host as a service", and its uninstaller removes the service again. By hand, put `periscope-host.exe` where it will stay, such as `C:\Program Files\periscope`, because Windows runs it from there. Then, from an administrator prompt:

```powershell
periscope-host service install
```

- Host options go after `install`, such as `periscope-host service install --view-only`.
- The service has its own identity and paired viewers, in `%ProgramData%\periscope`, which only administrators can open. `periscope-host service code` prints its pairing code. Its log is `%ProgramData%\periscope\host.log`.
- It adds a firewall rule that lets viewers in on private and work networks, not public ones.
- It turns on the Windows policy that lets services press Ctrl+Alt+Del (`SoftwareSASGeneration`), if it is off. Group Policy may turn it off again on managed machines.
- `periscope-host service uninstall` removes the service and the firewall rule, and turns the policy back off if install turned it on. It keeps the pairings.

### Pairing

The first time a viewer connects to a host, the host shows a six-digit code in a window on its screen, also when it runs as a service, and the viewer asks for it. The window closes when pairing ends. After that the two remember each other and no code is needed. Pairing also proves that the viewer is talking to the real host and not to someone in the middle of the network, so a viewer that asks for a code again for a host it has paired with is a warning sign, unless the host was reinstalled or told to forget its viewers.

- After three wrong codes, the host makes a new code and prints it.
- `periscope-host --forget-viewers` unpairs every viewer. In the viewer's list, Forget unpairs one host; `periscope --forget-hosts` unpairs every host.
- Each machine keeps its certificate and its paired peers in `%APPDATA%\periscope` on Windows and `~/Library/Application Support/periscope` on macOS. To unpair one peer, delete its line from `trusted-viewers.txt` or `trusted-hosts.txt` there.

Host options:

- `--view-only`: show the screen but ignore the viewer's mouse, keyboard and clipboard text.
- `--max-width PIXELS`: shrink the screen to at most this width before encoding. By default the screen is sent at full size on Windows with a hardware encoder, and at most 1920 wide in software.
- `--software`: capture and encode on the CPU even if the GPU could. Slower; for comparing, or if the GPU path misbehaves.
- `--no-clipboard`: do not share clipboard text with the viewer.
- `--no-update`: do not look for new releases.
- `--port PORT`: listen on another UDP port. The default is 47800.
- `--name NAME`: the name viewers list. The default is the machine's name.
- `--forget-viewers`: unpair every viewer, then quit.

Viewer options:

- `--code CODE`: the pairing code, when the viewer has not paired with the host yet. Without it, the viewer asks.
- `--find`: with no address, connect to a host found on the LAN instead of opening the list.
- `--screen N`: show the host's screen N first, counting from 1.
- `--snapshot FILE.png`: save the first frame, with the host's pointer drawn on it, and quit, with no window.
- `--every SECONDS`: with `--snapshot`, keep the connection open and save `FILE-1.png`, `FILE-2.png` and so on this often, until the host goes away.
- `--software`: decode on the CPU even if the GPU could.
- `--no-clipboard`: do not share clipboard text with the host.
- `--ctrl-alt-del`: press Ctrl+Alt+Del on the host once connected.
- `--forget-hosts`: unpair every host, then quit.

## Limits

- On Windows the screen is captured and encoded on the GPU (NVIDIA, Intel or AMD), and a 4K screen runs at 60 frames per second. The host prints which encoder it uses. Without a hardware encoder, and on macOS for now, video is encoded in software: about 30 frames per second at 1920x1080, with blurry small text on high-resolution screens.
- One host screen at a time.
- Keys are sent by position, so Ctrl stays Ctrl between Windows and macOS.
- The clipboard is shared as plain text only, up to 1 MB. Pictures and files are not.
- macOS: the host does not send its pointer yet.
- macOS: the host needs Screen Recording and Accessibility permission, in System Settings > Privacy & Security. [platform/macos](platform/macos/com.periscope.host.plist) has a launchd file to run it at the login window, not tested yet.
- The list shows a host that was switched off without quitting as online for up to a few minutes, until mDNS notices.
- Windows: without the service, input does not reach windows running as administrator, UAC prompts or the lock screen, and Ctrl+Alt+Del cannot be pressed.

## Build

```powershell
cargo build --workspace --release
```

Installing [NASM](https://www.nasm.us/) before building makes the software H.264 encoder faster: without it, OpenH264 quietly builds without its assembly code.

`cargo xtask dist` builds the installer for this platform in `target/dist`: a setup exe on Windows (it needs [Inno Setup 6](https://jrsoftware.org/isinfo.php)), a disk image on macOS.

To release: set `version` in `Cargo.toml`, add a section for it to [CHANGELOG.md](CHANGELOG.md), and push a tag such as `v0.2.0`. The release workflow builds and checks both installers, and publishes them with the changelog section as the notes. Installed copies then update to it.

See [docs/design.md](docs/design.md) for how it works and [AGENTS.md](AGENTS.md) for the rules the code follows.
