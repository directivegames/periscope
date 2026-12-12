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
| Capture | DXGI Desktop Duplication, through `windows` | ScreenCaptureKit (macOS 12.3+): the GPU path through `objc2-screen-capture-kit`, the software path through `xcap` | On Windows the host duplicates the screen itself, on both paths: the GPU path keeps the frame on the GPU, the software path reads it back to memory. |
| Encode | Media Foundation hardware encoders (NVENC, Quick Sync, AMF), fed by the D3D11 video processor | VideoToolbox, low-latency mode, fed by ScreenCaptureKit | `windows` (`IMFTransform`); `objc2-video-toolbox`; `openh264` for the software path |
| Transport | | | `quinn`: datagrams for video, a reliable stream for control |
| Discovery | | | `mdns-sd`, service `_periscope._udp.local.` |
| Input | `SendInput` | `CGEvent` | `enigo`; on Windows, mouse moves use `SendInput` directly, because enigo's absolute moves reach only the main screen |
| Pointer | `GetCursorInfo`, `GetIconInfo` | not done yet | `windows`; the viewer draws it |
| Clipboard | | | `arboard`, polled; read only when the system's change counter moves (`GetClipboardSequenceNumber`, `NSPasteboard.changeCount`) |
| Decode | Media Foundation's H.264 decoder with DXVA | VideoToolbox (not done yet) | `windows`; `openh264` everywhere else |
| Viewer window | | | `winit` + `wgpu`; NV12 to colour in the shader |
| Host list | | | GPUI and GPUI Kit (`gpui-kit`), as in grit. See "The host list" below. |
| Pairing | | | QUIC TLS with a self-signed certificate per machine on both sides, a six-digit code through SPAKE2 (`spake2`), then both fingerprints are kept. See "Pairing" below. |

## The wire

- **Control stream:** one QUIC bidirectional stream, opened by the viewer. Each message is a `u32` length and a small binary message (`periscope_core::wire`). The viewer sends `Hello`; the host answers `Welcome`, which lists its screens, `NeedPairing` (then `Pake` and `Proof` go each way) or `Rejected`. After that the viewer sends `Input`, `RequestKeyframe`, `SelectScreen` and `SecureAttention` (Ctrl+Alt+Del), and the host sends `ScreenChanged`, `CursorShape`, `CursorPosition` and, once a second, `HostStats`. `Clipboard` (text) goes both ways. Images and files go on unidirectional streams, one per copy (see the clipboard below).
- **Video:** QUIC datagrams. Each encoded frame is cut into chunks with a 9-byte header: frame id, chunk index, chunk count, keyframe flag (`periscope_core::video`). The viewer drops a frame with a missing chunk, asks for a keyframe, and skips frames until one arrives. Since 0.8, hosts also send parity datagrams to viewers at 0.8.0 or later (`wire::PARITY_SINCE`; older viewers would take them for chunks). The chunks are dealt into groups, chunk `i` into group `i % groups`, with one group for every 8 chunks and at least 4 (or one per chunk) for small frames. Each group's parity datagram is the XOR of its chunks and of their lengths, so the viewer rebuilds any one chunk lost from a group, and a burst of losses up to `groups` long. It costs about 12% more bitrate on large frames. With 2% of datagrams dropped in short bursts (`PERISCOPE_LOSE_VIDEO=2`), a 2800x1574 stream at 40 to 60 fps lost video 113 times in 30 seconds and showed 6 to 18 fps without parity; with it, 48 times, at 43 to 48 fps.
- **Mouse positions** are fractions of the host screen being shown, both ways, so the host can scale the video without breaking input. The host is per-monitor DPI aware and works in physical pixels.
- **Switching screens:** frame ids keep rising across the switch, and `ScreenChanged` says which id the new screen starts at. The viewer decodes on its own thread, so pictures of the old screen can come out after `ScreenChanged` arrives; it drops them by id.
- **Colour:** H.264 carries YUV. Both ends use BT.601 with limited range, which is what OpenH264 does; the host's video processor is set to match (`periscope_core::yuv`).
- **Profile:** the hardware encoder makes H.264 Baseline, because OpenH264 decodes only that. Any host works with any viewer.
- **Keys** are USB HID usage codes, by position. `periscope_core::keys` maps them to Windows virtual keys and macOS key codes.

## Pairing

Both machines have a self-signed certificate that they make once and keep (`periscope_core::identity`). TLS on its own cannot tell whose certificate it is, so:

1. The viewer shows its certificate to the host (TLS client authentication), and both note the other's SHA-256 fingerprint.
2. If the viewer does not know the host's fingerprint, it says so in `Hello`. If the host does not know the viewer's, it answers `NeedPairing`.
3. To pair, both run SPAKE2 with the six-digit code the host prints and shows in a window on its screen while that viewer pairs (`code_window.rs`; a message box on Windows, which the service's helper can show because it runs on the user's desktop, and an `osascript` dialog on macOS), then each sends an HMAC, keyed with the SPAKE2 result, over both fingerprints as it saw them (`periscope_core::pairing`). If the codes differ, or someone in the middle has two TLS sessions with different certificates, the HMACs do not match.
4. On success, the host adds the viewer to `trusted-viewers.txt` and the viewer adds the host to `trusted-hosts.txt`. Later connections check the fingerprints and skip pairing.

SPAKE2 means an attacker cannot test codes offline: each try is one guess in a million, against a live host. After three failed pairings the host makes a new code. A pairing has two minutes; the host serves one viewer at a time, so a viewer that stops answering must not hold it.

The mDNS announcement carries the host's fingerprint, so the viewer can list paired hosts first. It is only a hint; the check after the TLS handshake decides.

## Latency rules

- H.264 with no B-frames and real-time encoder settings. The viewer shows each frame as soon as it decodes; no buffering.
- On packet loss, the viewer sends `RequestKeyframe` instead of waiting for resends.
- Frames stay on the GPU from capture to encode (D3D11 texture, IOSurface). Copying a 4K frame to the CPU costs milliseconds.
- The cursor goes on its own channel and the viewer draws it, so it feels instant even when video lags.

## Platform problems we know about

**macOS**

- The host needs Screen Recording and Accessibility permission. macOS ties these to the signature's designated requirement. With ad hoc signing that is the hash of the files, so every rebuild and every update was a new program, and switching the old entry on in System Settings did not help: it had to be removed and the app added again. Releases 0.4.2 and 0.4.3 were signed with a self-signed certificate, so the requirement was `identifier "io.github.directivegames.periscope" and certificate root = H"945b…4d75"`. Later releases are signed with Directive Games' Developer ID, whose requirement names the team (`certificate leaf[subject.OU] = "63VNMJ4FJ2"`) rather than one certificate, so a renewed certificate keeps the permissions. Moving from the self-signed certificate made users grant them once more.
- Only a launchd agent loaded at the login window can capture it; a daemon cannot capture the screen. See "Step 5 results".
- The GPU path asks ScreenCaptureKit for NV12 at the size to encode, BT.601 limited range, so the window server does the scaling and the colour conversion, and hands VideoToolbox the buffers as they are. Only samples whose status is complete carry a new image; the others are skipped, as Windows sends nothing while the screen is still. The encoder is constrained baseline, which every viewer's decoder takes, with no frame reordering and with low-latency rate control, which is the larger part of its speed: without it a Retina frame (2992x1934) took 33 ms, with it 20 ms, at about 45 frames per second with the screen moving. The time grows with the size (11 ms at 1920 wide), so it is the hardware's work, not waiting. The CPU path took 35 ms for the same frame. VideoToolbox gives each NAL unit's length instead of a start code and keeps SPS and PPS in the format, so the host puts them in front of each keyframe (`periscope_core::h264::annex_b_from_lengths`).

**Windows**

- `SendInput` does not reach elevated windows (UIPI) unless the host is elevated or uses `uiAccess`, which needs a signed binary under Program Files. The service's host runs as SYSTEM, which is enough.
- UAC prompts and the lock screen are on the secure desktop. Reaching them needs a SYSTEM service that starts a helper in the user's session on the `winlogon` desktop. See "Step 5 results".
- Ctrl+Alt+Del cannot be sent with `SendInput`. `SendSAS` can, from a service, if the `SoftwareSASGeneration` policy allows services to. See "Step 5 results".
- DXGI Desktop Duplication gives a frame only when the screen changes; Windows.Graphics.Capture streams steadily.

## Order of work

1. **Done.** End to end with the simple parts: `xcap`, `openh264`, `quinn`, `winit` + `wgpu`, `enigo`, `mdns-sd`. See "Step 1 results" below.
2. **Done.** Pairing and certificate pinning. See "Pairing" above and "Step 2 results" below.
3. Hardware encode and decode, and a GPU-only frame path. **Done on Windows**, see "Step 3 results" below. Left: VideoToolbox decoding on macOS.
4. **Done.** Clipboard, several monitors, cursor channel. See "Step 4 results" below.
5. Running as a service: secure desktop on Windows, login screen on macOS. **Done**, see "Step 5 results" below. Left on macOS: trying the login window and switching users.
6. **Done.** Installers and updates. See "Releases and updates" below.
7. **Done.** A window that lists the hosts. See "The host list" below.

## Step 1 results

Measured on Windows, host and viewer on the same machine, a 3840x2160 screen:

- OpenH264 in its screen-content mode took 150 ms per 4K frame on a still image and over 2 seconds on a busy one. Camera mode at low complexity is two to three times faster, so the host uses it.
- The host shrinks the screen to at most 1920 wide by default (`--max-width`). At 1920x1080 it runs at about 30 fps, with 27 ms per frame for scaling, colour conversion and encoding.
- OpenH264 builds without its assembly code when NASM is not installed, and says nothing. Installing NASM should make it faster; not measured yet.
- xcap keeps a DXGI duplication alive after its recorder stops, and Windows allows one per screen per process. The host therefore opens the capture once and reuses it for each viewer.

Not checked yet: input injection (the tests ran with `--view-only`), two separate machines, and macOS at all.

## Step 2 results

Checked end to end on one Windows machine, with separate data folders for host and viewer:

- A new viewer without the code is refused; with a wrong code it is refused; with the right code it pairs and gets video.
- A paired viewer connects with no code.
- After `--forget-viewers` on the host, the viewer is told to pair again.
- A host with a new certificate, which is what someone in the middle looks like, makes the viewer ask for a code again.
- Three wrong codes make the host print a new code; the old one stops working.
- Unit tests cover a man in the middle who knows the right code: both sides refuse.

Found and fixed on the way:

- A second session on a still screen got no frame: DXGI sends nothing while nothing changes, and each session started without a frame. The capture now keeps its last frame across sessions.
- A viewer that quit mid-handshake held the host for 30 seconds, until QUIC timed out, and the next viewer could not connect. The viewer now closes the connection properly when it fails or quits, and the host gives up on a handshake after two minutes.

## Step 3 results

On Windows the host now keeps each frame on the GPU: DXGI Desktop Duplication copies the screen into a texture, the D3D11 video processor scales it and makes NV12, and a Media Foundation hardware encoder reads that texture (`periscope-host/src/gpu`). The viewer decodes with Media Foundation and DXVA, copies the NV12 picture on the GPU into a texture wgpu can draw, and turns it into colour in its shader (`periscope-viewer/src/mf_decode.rs`, `zero_copy`). Both fall back to the software path if the GPU path does not start, and `--software` forces it.

Measured on one Windows laptop (RTX 3070, which drives the screen), host and viewer on the same machine, a 3840x2160 screen showing the viewer's own window, so it changes every frame:

| Host | Viewer | Size | Frames per second | Encode | Decode |
|---|---|---|---|---|---|
| GPU | GPU | 3840x2160 | 59-60 | 9 ms | 9.4 ms |
| GPU | software | 3840x2160 | 59 | 11-14 ms | 12-14 ms |
| GPU | GPU | 1920x1080 | 60 | 4-6 ms | 3.5 ms |
| GPU | software | 1920x1080 | 59 | 4-6 ms | 3.5 ms |
| software | software | 1920x1080 | 29-32 | 30 ms | 2.4 ms |

"Encode" is from having the screen image to having the H.264 bytes; "decode" includes copying the picture to memory.

- The GPU path sends 4K at full frame rate. Software managed 1080p at 30.
- On this CPU, OpenH264 decodes about as fast as the GPU at 1080p. The GPU's time was mostly the copy back to memory.
- Since 0.7 the picture stays on the GPU (`periscope-viewer/src/zero_copy`). The decoder copies each picture into one of three NV12 textures it shares with wgpu by NT handle, and the two take turns with two shared fences, waited on by the GPU, not the CPU: D3D11 signals "ready" after the copy and the wgpu queue waits on it before drawing; the wgpu queue signals "release" after each draw and D3D11 waits on it before writing that texture again. The decoder never writes the texture being shown or the one waiting to be. This needs wgpu on D3D12 (tried first on Windows) and both on the same GPU, so the decoder opens the GPU Windows calls high-performance, as wgpu does. Otherwise, and for snapshots and `--software`, pictures go through memory as before. A 4K picture took 15 to 17 ms to decode and copy in a release build on an RTX 3070 laptop; it takes 0.4 to 1.3 ms now, and the viewer keeps up with the host at about 55 frames per second.
- All four pairs of GPU and software host and viewer interoperate, and their snapshots match.

Found on the way:

- Windows' H.264 decoder holds about ten frames back unless `MF_LOW_LATENCY` is set on it. Its low-latency codec setting wants a `VT_UI4`, not a `VT_BOOL`.
- NVIDIA's encoder refuses a B-frame count, but Baseline has none anyway.

Not checked yet: a laptop where the built-in GPU drives the screen (Intel Quick Sync), AMD, the lock screen and display mode changes during a session, two separate machines, and macOS at all.

## Step 4 results

- **Screens:** `Welcome` lists the host's screens, primary first. The viewer picks one with `--screen N` or Ctrl+Alt+Shift+1 to 9. The host keeps each screen's capture once opened, so switching back is quick.
- **Pointer:** the host polls the pointer every 8 ms and sends its shape when it changes and its position when it moves (`periscope-host/src/cursor.rs`). Black-and-white pointers, whose pixels can invert the screen, are drawn black with a white edge (`periscope_core::cursor`). Over the picture the viewer uses the shape as its own pointer, so it moves with no delay; elsewhere it draws the host's pointer on top of the picture with wgpu.
- **Clipboard:** text, images and files, in the `periscope-clipboard` crate, which both ends use. Files come before text and text before an image, as apps that copy text often add a picture of it. Text (up to 1 MB) goes on the control stream. An image goes as PNG (up to 64 MB) and files as a list of entries with their bytes (up to 10,000 entries and 512 MB), each copy on a unidirectional QUIC stream of its own, so a big copy does not hold up input; a newer copy cancels one still on its way. Files are sent when they are copied: neither system lets a program supply a file only when it is pasted, short of shell extensions. The receiver checks every path (`periscope_core::clipboard::safe_path`: no `..`, no absolute paths, no device names), writes the files to a folder of its own, and puts that folder's copies on the clipboard. `ClipboardSync` remembers a snapshot of what was last sent or received (the text, a hash of the image, the file paths), so a copy from the other side is not sent back. A view-only host sends its clipboard but ignores the viewer's.
- **Versions:** the host announces its app version on mDNS (`app`) beside the protocol version, so the list shows it and says which side to update when the protocols differ. `Hello` carries the viewer's app version at its end, where a host on any protocol can still read it, and the host's refusal names both versions. `Welcome` carries the host's app version and OS.
- **Window size:** the viewer sends `WindowSize` with its window's size in pixels once the size has stayed the same for 300 ms, and the host encodes no wider than fills that window (`periscope_core::scale::width_for_window`), so a 4K screen shown in a smaller window costs less to encode, send and decode. Each new size starts a new encoder, with a keyframe. The viewer sends it only to hosts at 0.7.0 or later (`wire::WINDOW_SIZE_SINCE`): older hosts end the session on a message they do not know, and their `Welcome` cannot carry a flag, as every message must be read to its end. On macOS the ScreenCaptureKit stream changes its size in place (`updateConfiguration`), and the window server does the scaling.
- **Stats:** the host sends `HostStats` once a second: frames sent, mean encode time, the encoder's bitrate and which encoder it is. The viewer counts the video bytes that arrive, the frames it decodes and their decode time, and keyframes it asks for, and reads the round trip from QUIC (`periscope_core::stats`). Once a second it puts the frame rate, bitrate and round trip in the window's title. Ctrl+Alt+Shift+S shows an overlay with everything at the top right: the viewer has no text renderer, so `overlay` draws the rows on the CPU with `ab_glyph` and Fira Mono (`assets/fonts`, under the SIL Open Font License), and the pointer's pipeline draws the image. A session from the list prints `Stats: ...` every second, and the list shows it on the host's card.
- **Ctrl and Command:** between a Mac and another system the viewer swaps Control and the GUI key (Windows key, Command), left and right, in `Stream::send_input`, so the usual shortcuts stay under the same fingers.

Checked on one Windows machine with two 4K screens, the second to the left of the first, host and viewer on the same machine:

- Snapshots of both screens from the GPU and the software host, each with the pointer drawn with its hot spot in the right place. Asking for a third screen fails with a clear message.
- The window on screen 2: 59 fps, the title says "screen 2 of 2", and the host's pointer is drawn sharp where the real one is.

Found and fixed on the way:

- enigo's absolute mouse moves reach only the main screen. On Windows the host uses `SendInput` with `MOUSEEVENTF_VIRTUALDESK` instead.
- xcap could not open a second screen: it duplicates every screen before the one it wants, and its recorder never lets go of its own duplication. The software path on Windows now uses the host's own DXGI duplication and reads the image back to memory.
- Right after a switch, the snapshot sometimes showed the old screen: decoded pictures overtook `ScreenChanged`. Fixed with the first frame id described under "The wire".

Not checked yet: the clipboard between two machines (host and viewer on one machine share a clipboard), the Ctrl+Alt+Shift shortcuts and the pointer shape over the picture by hand, screens with different DPI, screens added or removed during a session, and macOS at all.

## Step 5 results

**Windows.** `periscope-host service install` registers a service that runs as LocalSystem and starts with Windows (`periscope-host/src/service.rs`).

- A service runs in session 0, which has no screen. So the service only watches which session has the console (`WTSGetActiveConsoleSessionId`) and starts the host there: it copies its own SYSTEM token, moves the copy to that session, and starts `periscope-host --service-helper` with it on `winsta0\default`. When the console moves to another session, or the host stops, it starts the host again, at most every five seconds.
- As SYSTEM, the host may open the `Winlogon` desktop, where UAC prompts and the lock screen live. A thread captures, reads the pointer and sends input only on its own desktop, so those threads call `desktop::follow_input` now and then and when duplication is lost, and move to whichever desktop has input (`periscope-host/src/desktop.rs`). For an ordinary user this does nothing.
- The service's host keeps its identity, paired viewers, pairing code and log in `%ProgramData%\periscope`. The folder is limited to SYSTEM and administrators, because the host's private key is in it. `periscope-host service code` reads the code from there.
- The install adds a Windows Firewall rule for UDP on private and domain networks. Without it, Windows would block the service silently: services get no firewall prompt.

Checked on one Windows 11 machine, with the service installed view-only and a viewer on the same machine saving a frame every second (`--snapshot FILE.png --every 1`):

- The service started the host as SYSTEM in the console session. A new viewer paired with the code from `periscope-host service code`, and saw both screens with the pointer.
- A UAC prompt, the lock screen and the sign-in screen all came through, with the pointer, and the desktop came back after each. The host's log shows each switch: it loses the screen image, follows input to the `Winlogon` desktop or back to `Default`, and gets the image back.
- `service uninstall` removed the service and the firewall rule.

Found on the way:

- On Windows 11 the lock screen with the clock is on the normal desktop. The sign-in screen and UAC prompts are on `Winlogon`.
- A UAC prompt's dimmed background comes through black; the prompt itself is sharp.
- Snapshots one second apart, each on a new connection, missed a short UAC prompt: no thread follows the desktop while no viewer is connected. Hence `--every`, which keeps one connection open.

**Ctrl+Alt+Del.** The viewer sends `SecureAttention` for Ctrl+Alt+End in the window, or once with `--ctrl-alt-del`. Windows takes Ctrl+Alt+Del only from a service, through `SendSAS`, and only if the `SoftwareSASGeneration` policy allows services. So the host signals a named event that only SYSTEM may signal, and the service, which waits on it, calls `SendSAS`. `service install` turns the policy's services bit on if it is off and notes the old value; `uninstall` turns it off again only if install turned it on.

Checked with the service installed and accepting input: `--ctrl-alt-del` brought up the Ctrl+Alt+Del screen, and the viewer saw its menu (Lock, Switch user, Sign out, Task Manager, Cancel) on its black background. A host that is not a service says it needs the service.

Not checked yet: clicking on the secure desktop from a viewer (the tests sent no mouse input), switching users, the login screen after a restart before anyone signs in, and a viewer on another machine through the firewall rule.

**macOS.** `sudo periscope-host service install` writes a launchd agent, `/Library/LaunchAgents/io.github.directivegames.periscope.host.plist` (`periscope-host/src/service/macos.rs`; the file's text comes from `periscope_core::launchd`).

- Apple lets only an agent capture the login window, so there is no daemon. The agent is loaded for the `LoginWindow` and `Aqua` session types: launchd runs `periscope-host --service-helper` at the login window as root, and in each user's session as that user.
- All copies share `/Library/Application Support/periscope`: the identity, paired viewers, pairing code and log. It belongs to root and the `admin` group, mode 770, and the agent's `Umask` of 007 keeps what each copy writes usable by the group. So viewers see one host, whoever is logged in. A standard user's copy cannot open the folder, so it quits without an error and launchd leaves it stopped: the service runs only in administrators' sessions. Every administrator can read the host's key, as they could with sudo anyway.
- With fast user switching, several sessions run at once, each with a copy, but only one may listen on the port. A copy waits until its user owns `/dev/console` (root at the login window), and quits with code 75 when that changes. launchd starts the host again only after a failure (`KeepAlive` with `SuccessfulExit` false), so that copy goes back to waiting.
- A copy without Screen Recording permission would fail, be started again 10 seconds later, and ask again each time. So it checks with `CGPreflightScreenCaptureAccess`, which never asks, asks with `CGRequestScreenCaptureAccess` only once per user (a note in the folder says it did), and waits. After a minute it quits, so that a fresh copy checks, in case macOS does not tell a running process.
- Accessibility, for input, is checked each time a viewer connects. enigo asks for it by default whenever it is missing, which showed the request at every connection. The host lets it ask only when there is no `asked-for-accessibility.txt` in its folder, writes that note when it asked, and removes it once input starts, so an update that loses the permission is asked about once again. Without permission the session stays view only, and the log says where to allow it. macOS tells a process about Accessibility only when it starts, so the service's host quits after such a session (exit 75) and launchd starts a fresh one, which sees a permission given meanwhile.
- The service's host installs updates itself: the new bundle replaces the old one once downloaded, as the viewer's does, and the host quits with code 75 between viewers, so launchd starts the new version.
- The install lets the host through the application firewall (`socketfilterfw`): nobody could answer its question at the login window.
- The viewer's list can install and remove the service (`periscope-viewer/src/service.rs`). It runs `periscope-host service install` from the app's own bundle through `osascript` and `do shell script … with administrator privileges`, so macOS asks for the password in its own dialog. Closing that dialog is not an error.
- The list also checks the service: it reads the agent's command line back (`launchd::program_arguments`), asks that program its version, and looks for this computer's host among the ones announced with `service=1`. `periscope_core::service` decides what that means: the program is gone, it is another version, the running host is older (not started again since the update), or no host shows up within 10 seconds. Reinstall keeps the host options. Restart is `launchctl kickstart -k` in the user's own session, so it needs no password.

Checked on one Mac (Apple silicon), with the service installed view-only from a development build:

- launchd started the host in the logged-in session. A viewer on the same Mac paired with the code from `periscope-host service code` and saved a frame.
- Killed, the host was started again. `service uninstall` stopped it and removed the agent and the firewall entry.
- Without Screen Recording permission, macOS asked once, and the copies started after that waited without asking.

Found on the way:

- launchd makes the log file without the agent's umask, so only its first user could write to it. `install` makes it first.
- After a rebuild, the entry for the old build stays in System Settings, and switching it on does not let the new build in. Hence the advice to remove it and add it again.

Not checked yet: the login window (logging out would have stopped the test), switching users, a standard user's session, an update, input (Accessibility) and a viewer on another machine.

## The host list

`periscope` with no arguments opens a GPUI window (`hosts_window.rs`) with the hosts this viewer has paired with and the others on the network. It browses mDNS on a thread of its own the whole time it is open (`discover::watch`). The logic that does not draw, putting the three sources together, sorting, the search and the wording, is in `periscope_core::hosts`, with tests.

- **What a host announces.** Besides its port, the host's mDNS TXT record has `version`, `fp` (its fingerprint), `os`, `screens`, `service` and `busy`. It registers again with `busy=1` while a viewer is connected and `busy=0` after, and mDNS passes the change on, so the list shows "In use". Hosts from 0.1.0 announce only `version` and `fp`; the list shows what it has.
- **Which permissions the host has.** The viewer cannot read macOS's list of permissions, and an entry there can look switched on yet belong to an older build, or to `periscope-host` itself, which macOS does not check: it gives the permissions to the app around it. So the host asks about itself, with `CGPreflightScreenCaptureAccess` and `AXIsProcessTrusted`, which never show a dialog, and writes the answer every 10 seconds to `host-permissions.txt` beside its session file (`periscope_core::permissions`), from before the service's host waits for Screen Recording. The list reads it with the session file, ignores it after 30 seconds, and says what is missing, with the app's own path to add and a button to each setting. That replaces the guess that a service which does not show up waits for Screen Recording. macOS may tell a running host about a new permission only when it starts again, so the warning offers Restart.
- **Staying awake.** While a viewer is connected, the host keeps the computer and its display awake (`awake`), so a session that is only watched does not end in sleep or a dark screen. Windows: `SetThreadExecutionState` with the system and display flags, from a thread of its own, since Windows ties the request to the thread. macOS: an IOKit `PreventUserIdleDisplaySleep` assertion named "Periscope: a viewer is connected", which `pmset -g assertions` lists. Both end with the session. A viewer that vanishes without closing holds it until the connection times out, about 30 seconds. Closing a laptop's lid still sleeps it.
- **Who is connected to this computer.** While a viewer is connected, the host writes `host-session.txt` (the viewer's name, version and address, when the session started, whether it is view only, and what it sends: size, frame rate, bitrate, encode time and round trip) and writes it again every 2 seconds; it removes the file when the viewer goes, and when it starts. A host run by the user keeps it in the data folder. The service keeps it in `%ProgramData%\periscope-status`, as its own folder is for administrators only, and since other users can add files there, it writes a new file and renames it into place rather than writing through whatever is there. The macOS service keeps it in its own folder, `/Library/Application Support/periscope`, which every administrator can use, and it runs only in administrators' sessions. The list reads both every 2 seconds (`periscope_core::local_session`), shows the stats as a line in the banner, and ignores a file that is more than 30 seconds old, which a host that crashed leaves behind. A list before 0.5.1 skips the stats keys. It is a local file rather than mDNS so the viewer's name is not announced to the whole network. **Disconnect** writes `host-session-end.txt` beside it, naming the session's start time, the same safe way. The host checks for it every second, ends only the session it names (so a late request cannot end the next one), and closes the connection with the reason, which the viewer shows. Any user of the computer can do this, as anyone can add files to the service's folder; that is on purpose, since the person at the screen should be able to end a session.
- **This computer** is left out: a host with the same name as this machine is its own service or host, and connecting to it would show this screen inside itself.
- **Paired hosts** come from `trusted-hosts.txt`. The viewer also keeps `recent-hosts.txt`: the fingerprint, last address, time and number of screens of each host it connected to. So a paired host that is switched off still shows, as offline, with when it was last used. Hosts are matched by fingerprint, never by name. The list reads both files again whenever mDNS asks the network again, so a pairing made in a terminal shows up too.
- **Addresses.** A host answers on every network it has. The list prefers 192.168, then 10, then other addresses, then 172.16/12 (Docker, WSL and Hyper-V), link-local and loopback last (`hosts::address_rank`).
- **Sessions run in their own process.** GPUI and winit each want the main thread's event loop, so they cannot share a process. Connect starts `periscope ADDR --from-list --name NAME`, which opens the usual session window. A session from the list never reads the console. When the host asks for a pairing code, the session prints `Pairing code, please` and reads the code from its input, so the connection stays open and the host keeps its code on screen meanwhile. The list asks for the code in a dialog and writes it there; Cancel closes the input, and the session exits with code 3, which the list does not report as an error. It prints `Connected to NAME` once through the handshake; the list shows its last line of errors if it fails. A session that crashes cannot take the list with it.
- **Theme:** light, dark, or the system's, which it follows as it changes. The dark theme is GitHub Dark, the same colours as grit's and winnow's (dg-ui's `theme`, from dg-app-kit). The palette button at the right of the footer (dg-ui's status bar, with the update line at its left) opens dg-ui's theme list, the same as grit's and winnow's: Match the system, then every light and dark theme, which the arrow keys show as they reach it. dg-ui keeps the choice in `theme.json` in the data folder (it reads `theme.txt` once, where periscope 0.8 kept light, dark or system).
- **Updates** are checked by the list, not by the sessions it starts: when it opens, every 6 hours after, and when the user clicks Check for updates (or Periscope > Check for Updates… on macOS), which says so when this is the latest version or the check fails. The footer's line is dg-ui's `update`, the same as in grit and winnow: a copy that cannot update itself shows a Release page button instead; otherwise it offers Update and What's new, shows how far the download got, and then Restart to update. It asks first when sessions are open, since the setup closes them.
- **Windows:** a release build of the viewer is a GUI program, so starting it opens no console. With arguments it attaches to the console it was started from, if its output is not already going somewhere, as grit does.

## Releases and updates

A `v*` tag builds both installers on GitHub Actions (`.github/workflows/release.yml`) with `cargo xtask dist`, checks them as a user installs them, and publishes them with a `SHA256SUMS.txt` and the tag's section of `CHANGELOG.md`.

- **Windows:** an Inno Setup installer for all users, into Program Files, so it needs administrator rights. That is on purpose: the service runs `periscope-host.exe` as SYSTEM, so only administrators may be able to change it. A task installs the service on a first install. A later setup stops the service while it replaces the files and starts it again; the uninstaller removes it.
- **macOS:** a disk image with `periscope.app`. The viewer is the app's program and the host sits next to it in `Contents/MacOS`, so both update together. Signed with Directive Games' Developer ID, with the hardened runtime, and notarized: `cargo xtask dist` sends the app and then the disk image to Apple's notary service and staples the tickets to both.

The programs update themselves with `dg-update` from dg-app-kit (`app-spec.rs` describes periscope to it). They ask GitHub's API for the latest release, ignore drafts and pre-releases, pick the file for this platform, and check it against `SHA256SUMS.txt` before using it. Only copies the installer put in place update: a folder with `unins000.exe` on Windows, an app bundle on macOS.

- The **service's host** checks when it starts and every 6 hours. On Windows it downloads a newer release into `%ProgramData%\periscope\updates`, which only administrators can change, and runs the setup with `/VERYSILENT` between viewers, so an update never ends a session. The setup stops the service, which ends that host. If the host is still there when the setup ends, the update failed, and it says so in the log. On macOS it replaces the bundle once downloaded and quits between viewers, and launchd starts the new version.
- A **host started by hand** only prints that a release is out, with the page and `periscope-host --update`: it may be in a session, and a setup would need an administrator prompt.
- The **viewer** checks when its list opens, and downloads when the user clicks Update. On Windows, Restart to update runs the setup with `/SILENT /RELAUNCH=yes` and quits: the setup shows the administrator prompt and a progress bar, stops and starts the service if there is one, and starts the viewer again as the user. On macOS the download replaces the bundle at once (copy next to it, then two renames), and Restart to update opens the new one. A viewer started from the command line only prints that there is a new release.

The Windows build is not signed with a certificate Windows trusts yet. That would stop the SmartScreen warning; `PERISCOPE_SIGN` is where `cargo xtask dist` takes one. The macOS build is signed and notarized (`SIGN_IDENTITY` and the notary variables). Nothing in it needs an entitlement under the hardened runtime: ScreenCaptureKit, VideoToolbox, the Accessibility API and Metal all work without one.

## References

- Sunshine and Moonlight (C++): the best public design for low-latency desktop streaming.
- RustDesk: solves the same problems in Rust, but is AGPL. Read it for ideas; do not copy code.
- IronRDP: an RDP implementation in Rust, if we ever want to accept standard RDP clients.
