# Periscope

A remote desktop for your local network, for Windows and macOS. Run the host on the computer you want to control and the viewer on the one you sit at. The viewer finds hosts on the network by itself: no account, cloud relay or port forwarding.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/host-list-dark.png">
  <img alt="The viewer's list of hosts" src="docs/images/host-list.png">
</picture>

## Install

Download the installer from the [latest release](https://github.com/directivegames/periscope/releases/latest):

- **Windows 10 or 11** (x64): run `periscope-VERSION-windows-x64-setup.exe`. It installs the viewer (**Periscope** in the Start menu) and the host (**Periscope host**). On a computer you want to control, tick **Run the host as a service**: then the host starts with Windows and also shows the lock screen and UAC prompts.
- **macOS 12.3 or later, on Apple silicon** (Intel Macs are not supported): open `periscope-VERSION-macos-arm64.dmg` and drag `periscope.app` to Applications.

The Mac app is signed by Directive Games and notarized by Apple. The Windows build is not code-signed, so SmartScreen warns the first time; the `README.txt` that comes with it says how to open it anyway.

## Use it

1. On the computer to control, start the host, or install it as a service. On a Mac, click **Install host service** at the bottom of Periscope's list to have the host start by itself, also at the login window, or run `/Applications/periscope.app/Contents/MacOS/periscope-host` in Terminal. Give it Screen Recording and Accessibility permission when it asks.
2. On the computer you sit at, open Periscope. It lists the hosts on your network.
3. The first time, click **Pair**. The host shows a six-digit code on its screen; type it in the viewer. After that the two remember each other, and **Connect** is enough.

On a Mac with the host service, the list also warns when the service is not running, runs another version, or has not started again since an update, and offers to fix it.

The list shows each paired host as online, in use by another viewer, or offline, with its screens, its Periscope version and when you last used it. If the two computers have versions that cannot work together, the host's card says which one to update. **Forget** unpairs a host. The palette button at the right of the footer picks a theme, or follows the system. Ctrl (Cmd on a Mac) with plus, minus and zero makes the list larger, smaller and 100%; the footer shows the size when it is not 100%, and a click puts it back. To reach a host that is not listed, such as one on another network, type its address in the search box and press Enter.

If this computer runs the host too, the list says when someone is connected to it: their computer's name, address and Periscope version, for how long, and what the host sends them (frame rate, bitrate, encode time and round trip). **Disconnect** ends their session. They can connect again, as they are still paired.

A paired host that asks for a code again is a warning sign: someone may be pretending to be it, unless it was reinstalled.

In a session:

- **Ctrl+Alt+Shift+1** to **9** switch between the host's screens.
- **Ctrl+Alt+End** presses Ctrl+Alt+Del on the host (Windows, with the service).
- **Ctrl+Alt+Shift+S** shows or hides the stats: frame rate, bitrate, encode and decode times, and round trip. The window's title and the host's card in the list show the frame rate, bitrate and round trip all the time.
- Text, pictures and files you copy on one computer can be pasted on the other. Files are sent as soon as you copy them, so a big one takes a moment to arrive before it can be pasted.
- Between a Mac and Windows, Ctrl and Command are swapped, so shortcuts stay where your fingers expect them: Ctrl+C on a Windows viewer is Command+C on the Mac, and Command+C on a Mac viewer is Ctrl+C on Windows.

## Updates

Installed copies update themselves from GitHub releases. The service installs a new version within 6 hours, when no viewer is connected. The viewer looks when it opens, every 6 hours while it is open, or when you click **Check for updates**. **Update** downloads the new version, and **Restart to update** installs it and opens Periscope again. On Windows that asks for administrator rights.

## Limits

- The screen is captured and encoded on the GPU and sent at full size: on Windows a 4K screen runs at 60 frames per second, and on a Mac a Retina screen at about 45. Without a hardware encoder, video is encoded in software: about 30 frames per second at 1920x1080.
- One host screen at a time.
- Copying shares text up to 1 MB, pictures up to 64 MB, and up to 512 MB of files at a time. Bigger copies stay on their own computer.
- On Windows without the service, input does not reach the lock screen, UAC prompts or windows running as administrator.
- macOS: the host does not send its pointer yet.
- macOS: the service runs the host only in administrators' sessions, and has not been tried at the login window yet. From 0.4.2, updates keep the Screen Recording and Accessibility permissions. Updating to 0.4.2 itself needs them once more: remove **Periscope** from the list in System Settings and add `/Applications/periscope.app` again.

## More

- [docs/command-line.md](docs/command-line.md): every option, the services by hand, and where pairings are kept.
- [docs/development.md](docs/development.md): building, testing and releasing Periscope.
- [docs/design.md](docs/design.md): how it works.
