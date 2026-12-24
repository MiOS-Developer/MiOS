<!-- AI-hint: Manual pages distilled from the source comments of xdg-desktop-portal, sanitized, each passage anchored to the comment it came from. -->

# xdg-desktop-portal

### Current MiOS portal backend routing. This system-wide file...

Current MiOS portal backend routing.

This system-wide file selects Hyprland, GNOME, then GTK in that order
for interfaces without an explicit preference. The explicit FileChooser
and AppChooser preferences route those interfaces to GTK. On Hyprland a
GNOME portal can advertise chooser interfaces but fail to expose them
on the session bus; advertising capability is not implementation proof.

Keep Hyprland first for available ScreenCast, Screenshot and GlobalShortcuts
implementations, and keep Secret independently assigned to gnome-keyring.
The default is not a universal claim of effective backend availability:
a higher-priority per-user or desktop-specific configuration can override
this file, and the selected backend must be available in the actual
graphical session. WSLg and nested guests require their own activation
and interface checks; the source configuration alone cannot establish
effective routing there. See the upstream portals.conf manual:
https://flatpak.github.io/xdg-desktop-portal/docs/portals.conf.html

The optional live regression opens uniquely named file and directory
dialogs and checks that GTK produced them, then closes the requests.
It does not accept a selected URI, invoke AppChooser, or test drag/drop.

<!-- mios-src:1bfea030154c from etc/xdg/xdg-desktop-portal/portals.conf:4-24 -->

> Historical record below: superseded by the current routing above. Retained for the source comment ledger; not an instruction to configure GNOME as the default.

### MiOS default portal backend selection. xdg-desktop-portal...

MiOS default portal backend selection.

xdg-desktop-portal uses this file (alongside <desktop>-portals.conf)
to decide which backend implements each portal interface. With
XDG_CURRENT_DESKTOP=GNOME (set by /etc/profile.d/mios-wslg.sh), the
portal also reads gnome-portals.conf -- but that file is shipped by
xdg-desktop-portal-gnome and may not always exist. This file is the
fallback that guarantees a backend is selected even when
XDG_CURRENT_DESKTOP is unset (PAM-bypass logins on WSL2,
`wsl --user mios -- foo` invocations from Windows that skip
/etc/profile.d sourcing, etc).

`default=gnome` routes ALL portal interfaces (FileChooser,
Notification, Inhibit, Screenshot, ScreenCast, Settings, OpenURI,
etc.) to xdg-desktop-portal-gnome. The gnome backend is appropriate
for both the bare-metal MiOS GNOME session AND the WSLg dev VM
(Wayland surface routed through WSLg's compositor).

<!-- mios-src:b57058e53661 from etc/xdg/xdg-desktop-portal/portals.conf:4-20 -->
