periscope @VERSION@ for Windows

A remote desktop for your local network. Run the host on the machine to
control and the viewer on the machine you sit at. Needs Windows 10 or 11
(64-bit).

Getting started
---------------
1. Run periscope-@VERSION@-windows-x64-setup.exe. It installs into
   Program Files, so it asks for administrator rights. Tick "Run the host
   as a service" on a machine you want to control: then it starts with
   Windows, and also shows the lock screen and UAC prompts.
2. On the machine to control without the service, start "periscope host"
   from the Start menu. With or without the service, the host shows a
   pairing code on its screen when a viewer asks to pair.
3. On the machine you sit at, start "periscope" from the Start menu. It
   lists the hosts on the network. Pair asks for the code the first time;
   after that, Connect.

periscope updates itself from GitHub releases. The service installs a new
version without asking, when no viewer is connected. Without the service,
the viewer downloads it and installs it when you close the viewer.
"periscope --update" does it at once.

The builds are not code-signed, so SmartScreen warns the first time you
run the installer. Choose "More info", then "Run anyway", if you trust
where the download came from.
