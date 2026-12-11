# Command line

Both programs work from a terminal too. On Windows they are in `C:\Program Files\periscope`; on macOS, in `/Applications/periscope.app/Contents/MacOS`.

## Viewer

`periscope` with no arguments opens the list of hosts. With arguments it works without the list:

- `periscope 192.168.1.20` connects to that host. Add `:PORT` for a host on another port.
- `periscope --find` connects to a host found on the network, paired ones first.

Both ask for the pairing code in the terminal when needed.

- `--code CODE`: the pairing code, so it is not asked for.
- `--fingerprint HEX`: the host's fingerprint, 64 hex digits, as in `trusted-hosts.txt`. Another computer that answers at the address is refused. The list passes it for a paired host.
- `--screen N`: show the host's screen N first, counting from 1.
- `--snapshot FILE.png`: save the first frame, with the host's pointer drawn on it, and quit, with no window.
- `--every SECONDS`: with `--snapshot`, keep the connection open and save `FILE-1.png`, `FILE-2.png` and so on this often, until the host goes away.
- `--software`: decode on the CPU even if the GPU could.
- `--no-clipboard`: do not share the clipboard (text, pictures and files) with the host.
- `--ctrl-alt-del`: press Ctrl+Alt+Del on the host once connected.
- `--forget-hosts`: unpair every host, then quit.
- `--update`: install the latest release, if newer, then quit. `--version` prints the version.

## Host

- `--view-only`: show the screen but ignore the viewer's mouse, keyboard and copies.
- `--max-width PIXELS`: shrink the screen to at most this width before encoding. By default it is sent at full size with a hardware encoder, and at most 1920 wide in software. H.264 allows at most 4096 by 2304, so a larger screen, such as a 5K one, is always shrunk to fit.
- `--software`: capture and encode on the CPU even if the GPU could. Slower; for comparing, or if the GPU path misbehaves.
- `--no-clipboard`: do not share the clipboard (text, pictures and files) with the viewer.
- `--no-update`: do not look for new releases.
- `--port PORT`: listen on another UDP port. The default is 47800.
- `--name NAME`: the name viewers list. The default is the computer's name.
- `--forget-viewers`: unpair every viewer, then quit.
- `--update`: install the latest release, if newer, then quit. `--version` prints the version.

The host prints its pairing code, which encoder it uses, and each viewer that connects. After three wrong codes it makes a new code.

## The Windows service

The installer sets up the service when you tick "Run the host as a service", and its uninstaller removes it. By hand, from an administrator prompt, with `periscope-host.exe` somewhere it will stay, such as `C:\Program Files\periscope`:

```powershell
periscope-host service install
```

- Host options go after `install`, such as `periscope-host service install --view-only --no-update`.
- The service runs the host as SYSTEM in the console session, so it also shows the lock screen and UAC prompts, and can press Ctrl+Alt+Del.
- It keeps its own identity and paired viewers in `%ProgramData%\periscope`, which only administrators can open. Its log is `host.log` there. `periscope-host service code` prints its pairing code, though it also shows it on screen when a viewer pairs.
- It adds a firewall rule that lets viewers in on private and work networks, not public ones, and turns on the Windows policy that lets services press Ctrl+Alt+Del (`SoftwareSASGeneration`), if it is off. Group Policy may turn that off again on managed computers.
- `periscope-host service uninstall` removes the service and the firewall rule, and turns the policy back off if install turned it on. It keeps the pairings.

## The macOS service

To have the host start by itself, also at the login window, click **Install host service** at the bottom of Periscope's list, which asks for an administrator's password, or run this in Terminal:

```bash
sudo /Applications/periscope.app/Contents/MacOS/periscope-host service install
```

- Host options go after `install`, such as `service install --view-only --no-update`.
- It is a launchd agent. macOS runs the host at the login window, as root, and in the session of each administrator who logs in, as that user. Standard users' sessions get no host. With several users logged in, only the session on the screen listens.
- Every copy shares one identity and one list of paired viewers in `/Library/Application Support/periscope`, which only administrators can open. Its log is `host.log` there. `periscope-host service code` prints its pairing code, though it also shows it on screen when a viewer pairs.
- The host needs Screen Recording and Accessibility permission. It asks once, then waits until you allow **Periscope** in System Settings > Privacy & Security. macOS gives the permission to the app, even for the host inside it. Releases from 0.4.2 are signed with the same certificate, so updates keep the permission. A build signed otherwise, such as 0.4.1 and older, or your own, is a new program to macOS: remove **Periscope** from the list and add the app again. Switching the old entry on is not enough.
- It lets the host through the macOS firewall, if the firewall is on.
- `sudo periscope-host service uninstall`, or **Remove host service** in the list, removes the agent and the firewall entry. It keeps the pairings.
- The list warns when the service's program is gone, when it runs another version of Periscope than the app, when it still runs an older version after an update, and when no host shows up from it. Its buttons reinstall the service with the app's host and the same options, start it again, or open the Screen Recording settings.

## Updates

- The service looks for a new release when it starts and every 6 hours, downloads it, and installs it as soon as no viewer is connected. On macOS it replaces the app as soon as the download is done, and the host starts again as soon as no viewer is connected.
- A host you start yourself only says that there is a new release, since a viewer may be using it.
- The viewer looks when its list opens, every 6 hours while it is open, and when you click Check for updates (on macOS, also Periscope > Check for Updates…). Update downloads the new release, and Restart to update installs it and opens the viewer again. On Windows that runs the setup, which asks for administrator rights and updates the host and the service too. A viewer started from the command line only says that there is a new release.

## Pairings

Each computer keeps its certificate and its paired peers in `%APPDATA%\periscope` on Windows and `~/Library/Application Support/periscope` on macOS: `trusted-hosts.txt` on a viewer, `trusted-viewers.txt` on a host, one peer per line. Deleting a line unpairs that peer. The viewer also keeps `recent-hosts.txt`, for the list's "Used today" and the address of a host that is offline.

## Copied files

Files copied on the other computer arrive in a folder named `periscope-clipboard` in the temp folder, and the clipboard points at them there, ready to paste. On a host that runs as the Windows service, the folder is `%ProgramData%\periscope-clipboard`, so that the person at the screen can paste from it. Each new session on a host empties it. On a viewer each session has a folder of its own in it, named after its process number, and a session that starts removes the folders of sessions from more than a day ago. Only the last two copies are kept.
