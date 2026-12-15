# Changelog

Each release has a section here; the release workflow uses it as the release notes.

## 0.8.7 (2026-12-15)

- Closing a session window on Windows is quick again. The viewer crashed as it closed, and Windows took several seconds to end it.
- After an update or a new install on a Mac, the host service starts the new copy by itself. Before, the old host kept running and could no longer capture the screen.
- A Mac host whose display was asleep turns it on when a viewer connects, instead of finding no screen.

## 0.8.6 (2026-12-13)

- The viewer's host list opens where it was last time, at the same size, and maximized if it was, as in the other DG apps. A place on a screen that is gone opens in the middle of the main screen.

## 0.8.5 (2026-12-13)

- After an update on Windows, Periscope can open files and folders reached through links or junctions you made again. The installer is now built with Inno Setup 6.7.4, which no longer passes its "untrusted mount point" protection on to the Periscope it starts.

## 0.8.4 (2026-12-13)

- The host list can be made larger or smaller with Ctrl (Cmd) and plus or minus, and back to 100% with Ctrl+0, the same as in the other DG apps. The size is kept, and the footer shows it when it is not 100%.

## 0.8.3 (2026-12-12)

- The viewer's footer is laid out as in grit, model-viewer and winnow: the version and the update offer at the left, then this machine's name, and the theme button at the right, moved there from the header.

## 0.8.2 (2026-12-12)

- The viewer looks for a new version every 6 hours while its list is open, not only when it opens. On macOS the Periscope menu has **Check for Updates…**.
- The update offer reads the same as in grit and winnow: **What's new** opens the release notes, and a failed update can be tried again.
- The theme button opens the list of themes that grit has: **Match the system**, then 20 light and dark themes such as GitHub, One Dark Pro, Dracula and Nord. The arrow keys show each one, and Enter keeps it. The choice is kept in `theme.json`; the light, dark or system choice from before is carried over.

## 0.8.1 (2026-12-11)

- Updates and packaging come from dg-app-kit, the crates periscope now shares with grit and model-viewer. Updates work as before.

## 0.8.0 (2026-12-10)

- Video copes with a poor network, such as Wi-Fi. The host adds a little repair data to each frame, so the viewer rebuilds a lost piece instead of waiting for a whole new picture. With 2 in 100 packets lost, video went from 6–18 to 43–48 frames per second. This costs about 12% more bitrate, and needs 0.8.0 on both computers.
- The stats overlay shows how many losses were repaired.
- Files copied on another computer paste in Windows Explorer. Before, Explorer pasted the file copied on Windows before them.

## 0.7.0 (2026-12-10)

- Smoother video on Windows viewers: decoded pictures stay on the GPU instead of being copied through memory. At 4K this cuts decoding from about 16 ms a frame to about 1 ms. If the GPUs do not match, or anything fails, the viewer copies through memory as before.
- The host sends video no larger than the viewer's window. A 4K screen in a smaller window costs less to encode, send and decode. A resize takes effect once the window stops changing for a moment.
- This version works with 0.6.0 and 0.5.0, but fitting the video to the window needs 0.7.0 on both computers.

## 0.6.0 (2026-12-10)

- Fixes from a review of the whole code. This version works with 0.5.0, so the two computers can be updated one at a time.
- Video recovers by itself. A picture that froze while the title showed 0 fps after lost video, a lost last piece of a frame on a still screen, and decoder errors all ask the host for a fresh picture again until one arrives. If the GPU decoder keeps failing, the session switches to the software decoder.
- When the network falls behind, the host skips frames instead of queuing them, so latency does not grow.
- After three wrong pairing codes the host changes its code and pauses pairing: for 30 seconds first, then longer each time, up to an hour. Paired viewers are not affected.
- Keys and mouse buttons are let go when a viewer leaves, and when a session window loses focus or closes, so none stay stuck down.
- Clicks follow a change of resolution, scaling or monitors during a session.
- Sessions keep running when the list is closed.
- On the host computer, the "connected to this computer" banner shows what the host sends: size, frame rate, bitrate, encode time and round trip.
- The list starts a session for a paired host with that host's fingerprint, so a different computer at the same address is refused. The new `--fingerprint` option does the same from the command line.
- Clipboard: a newer text copy wins over files or an image still on the way. Each session keeps received files in a folder of its own, and incoming copies have limits and time out.
- Updates check the downloaded setup again just before it runs, and download only over https. On a Mac the host swaps in a new version only when no viewer is connected.
- The Windows setup starts the host service again if setup fails or is cancelled, and always installs in Program Files.
- The host service checks who owns its folders, and makes them afresh if someone else could change them. Paired viewers then pair again.
- A damaged certificate or key is reported when Periscope starts, naming the files, instead of failing when connecting.
- Builds made with `cargo build --release` no longer look for updates; only release builds do.

## 0.5.0 (2026-12-10)

- A session's window title shows the frame rate, bitrate and round trip, updated every second.
- Ctrl+Alt+Shift+S in a session shows or hides more stats: the host's and viewer's frame rates, what the host sent and what arrived, encode and decode times, keyframes asked for, and the encoder and decoder.
- While connected, the host's card in the list shows the frame rate, bitrate and round trip.
- This version cannot connect to 0.4.4 and older: update both computers.

## 0.4.4 (2026-12-09)

- The Mac app is signed with Directive Games' Developer ID and notarized by Apple, so it opens without a warning. macOS sees it as signed by someone new, so allow Periscope once more in Privacy & Security > Screen Recording and Accessibility after this update; later updates keep it.
- A Mac host sends its screen at full resolution, encoded by the Mac's video hardware. It used to send half the resolution, encoded on the CPU.
- On a Mac, the list says when this computer's host lacks Screen Recording or Accessibility, even when an entry for an older Periscope looks switched on, and opens the right settings.
- Quitting Periscope, or closing its list, while someone is connected to this computer asks whether to end their session too. The host service serves it, so it went on after Periscope quit, which was confusing.
- On a Mac, Command+Q in a session window tells the host at once that the viewer left. Before, the host thought it was still connected for about 30 seconds.
- While a viewer is connected, the host keeps its computer and display from going to sleep, on Windows and macOS.
- Long warnings in the list wrap instead of running out of the window and hiding their buttons.
- On a Mac, Command+Q quits Periscope's list, which also has a Periscope menu now.
- On a Mac, the host no longer shows up in the Dock as a second Periscope.
- On a Mac, the host service sees Accessibility permission given while it runs: it starts again after a session without it. Before, it needed restarting by hand.

## 0.4.3 (2026-12-09)

- The macOS version is for Apple silicon only: Intel Macs are no longer supported. The disk image is now `periscope-VERSION-macos-arm64.dmg`, and Macs with Apple silicon update to it as before.

## 0.4.2 (2026-12-09)

- The macOS app is signed with a certificate of its own, so updates keep the Screen Recording and Accessibility permissions. Updating to this version needs them once more.
- The macOS host's messages about Screen Recording and Accessibility name Periscope, the entry macOS checks, not periscope-host.

## 0.4.1 (2026-12-09)

- On a Mac, the host asks for Accessibility permission once, not each time a viewer connects.

## 0.4.0 (2026-12-09)

- On macOS the host can run as a service: `sudo periscope-host service install` starts it by itself at the login window and in administrators' sessions. It has not been tried at the login window yet.
- The macOS service asks for Screen Recording permission once, then waits for it.
- On a Mac, the list's **Install host service** button sets up the service, and **Remove host service** removes it. The list warns when the service is not running, runs another version, or has not started again since an update, and offers to fix it.
- If this computer runs the host too, the host list says when someone is connected to it: who, from where, with which Periscope version, and for how long. Disconnect ends that session.

## 0.3.0 (2026-12-09)

- The dark theme uses GitHub Dark's colours, as grit does.
- Copy and paste pictures and files between the two computers, not only text. Files are sent when you copy them, up to 512 MB at a time.
- Between a Mac and Windows, Ctrl and Command are swapped, so Ctrl+C on Windows is Command+C on the Mac and the other way round.
- The host list shows each host's Periscope version. When the two computers cannot work together, the card says which one to update, and the host's refusal says so too.
- The host's pairing window and log name the viewer's Periscope version.
- This version cannot connect to 0.2.4 and older: update both computers.

## 0.2.4 (2026-12-09)

- The viewer updates as grit does: Update downloads the new version, and Restart to update installs it and opens Periscope again. This works with the service installed too; the viewer no longer leaves the update to the service, and no longer installs when you close it.
- The app is called Periscope in its windows, the Start menu, the list of installed apps and Task Manager. The programs and commands keep their names, such as `periscope` and `periscope-host`.

## 0.2.3 (2026-12-09)

- A dark theme for the viewer's window. It follows the system by default; the sun and moon button in the header picks light or dark instead.
- The README is shorter and shows the window. Options moved to docs/command-line.md, and building and releasing to docs/development.md.

## 0.2.2 (2026-12-09)

- The host shows its pairing code in a window on its screen while a viewer pairs, also when it runs as a service. Nobody needs an administrator prompt to read it any more.
- Pair in the viewer's list connects first and then asks for the code, so the host knows to show it. Cancel stops pairing.
- The viewer's list leaves out this computer.

## 0.2.1 (2026-12-09)

- Check for updates in the viewer's window asks GitHub for a new release at once.

## 0.2.0 (2026-12-09)

- The viewer opens a window that lists the hosts it has paired with and the ones on the network. Each shows whether it is online, in use or offline, its screens and when you last used it. Connect, Pair (with the code in a dialog) and Forget are buttons, and an address typed in the search box reaches a host that is not listed.
- Hosts announce their system, their number of screens, whether they run as a service, and whether a viewer is connected.
- The host's `--name` sets the name viewers list.
- A host that does not answer fails after 8 seconds, with a hint about the firewall, instead of 30.
- `periscope --find` connects to a host on the LAN without the list, as `periscope` with no arguments used to.

## 0.1.0 (2026-12-09)

The first release: a remote desktop for your local network, for Windows and macOS.

- The viewer finds hosts on the LAN by itself. A viewer pairs with a host once, with a six-digit code, and the two remember each other after that.
- On Windows the screen is captured and encoded on the GPU, and a 4K screen runs at 60 frames per second. Elsewhere it is encoded in software.
- Several screens: Ctrl+Alt+Shift+1 to 9 switch between them. The host's pointer is shown, and clipboard text is shared both ways.
- On Windows the host can run as a service, which also shows the lock screen and UAC prompts, and Ctrl+Alt+End presses Ctrl+Alt+Del on the host.
- Installers for Windows and macOS. Installed copies update themselves from GitHub releases.
