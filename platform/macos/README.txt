periscope @VERSION@ for macOS

A remote desktop for your local network. Run periscope-host on the Mac to
control and periscope on the machine you sit at. Needs macOS 12.3 or
later.

Getting started
---------------
1. Drag periscope.app to Applications (on the disk image, onto the
   Applications folder next to it).
2. On the Mac to control, start the host in Terminal:
     /Applications/periscope.app/Contents/MacOS/periscope-host
   It shows a pairing code when a viewer asks to pair. Give it Screen
   Recording and Accessibility permission in System Settings > Privacy &
   Security when it asks.
3. On the machine you sit at, open periscope.app. It lists the hosts on
   the network. Pair asks for the code the first time; after that,
   Connect.

periscope updates itself from GitHub releases: the viewer installs a new
version when one is out, and it is used the next time you start it.
"periscope --update" or "periscope-host --update" does it at once.

The builds are not signed with a Developer ID or notarized, so macOS
blocks them the first time. Try to open periscope.app once, then choose
"Open Anyway" in System Settings > Privacy & Security, if you trust where
the download came from. Or, in Terminal:
  xattr -dr com.apple.quarantine /Applications/periscope.app
