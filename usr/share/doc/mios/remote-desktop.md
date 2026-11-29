<!-- AI-hint: Operator guide for the remote desktop transports per desktop session type: the [remote.sessions] map (MiOS/Hyprland -> RDP live or VNC, GNOME -> the GRD remote login on [ports].rdp, MiOS-Tmux -> SSH or ttyd), the VNC transport into the live Hyprland session on a headless output (mios-vnc.service, PAM over TLS, tailnet-only firewall), and how headless Hyprland and headless GNOME behave inside the MiOS-DEV WSL guest. -->
<!-- AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/remote_desktop.rs, usr/lib/systemd/user/mios-vnc.service, usr/lib/systemd/system/mios-vnc-firewall.service, usr/lib/pam.d/wayvnc, usr/libexec/mios/mios-rdp, tests/test-remote-desktop.py -->

# Remote desktop transports

A remote login picks a **session type** first and then opens that session's
transport. The map lives in `mios.toml` under `[remote.sessions]` (session
types) and `[remote.transports]` (how a client reaches each one). The Blade owns
the hardware, so whether a session type can run at all depends on the host: a
Blade or a VM with a KMS display device runs the MiOS (Hyprland) session, and a
WSL guest such as MiOS-DEV does not.

Print the map for the host you are on:

```sh
mios-gen remote-desktop transports              # every session type
mios-gen remote-desktop transports --session gnome
```

The output is an OpenAI-style list (`{"object": "list", "data": [...]}`). Each
session carries `available` and `reason`. Each transport carries its protocol,
resolved port, a `uri_template` such as `vnc://{host}:8340`, its serving unit,
and its own `available` and `reason`. A session's `default` is its first
available transport.

| Session type | Compositor | Transports (first available is the default) |
|---|---|---|
| `mios`: Hyprland + extensions + Quickshell, GTK/Qt apps | `hyprland` | `rdp-live` (`[ports].rdp`, `[remote.rdp]`), `vnc` (`[ports].vnc`, `[remote.vnc]`) |
| `gnome`: GNOME | `mutter`, headless | `grd-remote-login` (`[ports].rdp`) |
| `tmux-os`: MiOS-Tmux sessions, apps and TUIs | none | `ssh` (`[ports].ssh`), `ttyd` (`[ports].ttyd_bash`, loopback) |

GNOME Remote Desktop cannot drive Hyprland, so the MiOS session uses the
wlroots-protocol transports: RDP through `[remote.rdp]` (xrdp, or the native
server, both capturing through wayvnc on UNIX sockets) and plain VNC through
`[remote.vnc]`. The GNOME entry only points the session type at the GNOME Remote
Desktop remote login on `[ports].rdp`. That server, its TLS, its credentials and
GDM are provisioned separately.

## VNC into the MiOS session

`mios-vnc.service` is a user unit pulled in by `mios-desktop.target`, so it runs
whenever the operator's Hyprland session runs. It:

1. Finds the live Hyprland session (newest instance with a live lock-file PID,
   never a nested one).
2. In `mode = "virtual"` (the default), creates the headless output
   `virtual_output` (`HEADLESS-MIOS-VNC`) at `virtual_mode`, with its default
   workspace `virtual_workspace`. The output exists without any monitor, so a
   Blade with no display attached still serves a full desktop. In
   `mode = "mirror"` it shares `output`, or the focused output.
3. Generates the TLS material once under `$XDG_STATE_HOME/mios/vnc` (directory
   0700, files 0600): a self-signed host certificate and key for VeNCrypt X.509
   TLS. Nothing is baked into the image.
4. Renders the wayvnc config into `$XDG_RUNTIME_DIR/mios-vnc/wayvnc.config`
   (0600) and runs wayvnc on `listen_address:[ports].vnc`.

Stopping the unit removes the headless output, unless `keep_virtual_output` is
set. A Hyprland config reload drops runtime monitor rules. The output then
follows the projection's catch-all rule (Hyprland's default headless size)
until `mios-vnc.service` restarts.

**Authentication** is never optional. `auth = "pam"` is the only mode:
`enable_auth` and `enable_pam` are always set, and the PAM service is
`usr/lib/pam.d/wayvnc`. Sign in with the operator's own account name and
password. wayvnc runs as the operator, so no other account's password can
verify. The unit's `ExecCondition` skips the start, with the reason in the
journal, when `[remote.vnc].enabled` is false, no wayvnc binary is installed,
or the PAM service file is missing.

**Firewall.** `mios-vnc-firewall.service` (system, oneshot) reconciles the
firewalld service `mios-vnc` on every boot:

- It first scrubs every zone of the service, of rich rules naming it, and of any
  plain `[ports].vnc/tcp` opening.
- It then opens the port only on the zone that holds
  `[remote.rdp].tailscale_interface`. If that interface has no dedicated zone,
  it adds source rich rules for `[remote.rdp].tailscale_cidrs` instead. The port
  is never opened plainly in the default or public zone.
- With `allow_lan`, it also admits `[remote.rdp].lan_cidrs`.
- On a WSL guest, with `allow_hosting_gateway`, it also admits the single
  default-route gateway address (see below).

With `enabled = false` the port is closed everywhere.

The only security type offered is VeNCrypt X509Plain: a TLS handshake with the
host certificate, then the username and password inside it. Clients must
support VeNCrypt: TigerVNC, Remmina, or Guacamole's VNC protocol. RSA-AES
(RealVNC's RA2) is not offered, because the shipped wayvnc build refuses every
RSA key it is given and then stops listening. Connect to
`<host>:<[ports].vnc>` over the tailnet.

## MiOS-DEV: what runs inside the WSL guest

MiOS-DEV is a WSL guest on a Windows host. It uses NAT networking and is
reached from Windows through portproxy. It owns no display hardware.

Measured inside MiOS-DEV:

- **DRM devices.** The only DRM device is `vgem` (`/dev/dri/card0` and
  `renderD128`, no KMS connectors). The WSL kernel has no vkms, simpledrm or
  hyperv DRM driver.
- **Seat.** `seat0` lists vgem as its master device (`CanGraphical=yes`), but
  no session sits on it.
- **Desktop login.** The desktop logins are seatless `Class=user` sessions,
  created by the root → `runuser -l` (pam_systemd) hand-off that `miosd desktop`
  uses.
- **WSLg.** WSLg's compositor (Weston RDP-RAIL) offers no `zwp_linux_dmabuf_v1`
  and no `wl_drm`.

What follows for each session type:

- **Hyprland (the `mios` session) cannot start in MiOS-DEV.** Hyprland always
  needs either the DRM backend on a KMS device or a parent compositor through
  its Wayland backend:
  - Started headless, with neither, it aborts with `CBackend::create() failed!`.
  - Nested in WSLg, the parent offers no linux-dmabuf.
  - Nested in a headless `mutter` parent, the parent offers linux-dmabuf v3,
    while Hyprland's Wayland backend binds v4 (`invalid version for global
    zwp_linux_dmabuf_v1`).

  `transports` therefore reports the `mios` session unavailable on a WSL guest,
  with this reason, and offers no default transport for it.
- **Headless GNOME runs in MiOS-DEV.** `gnome-shell --headless
  --virtual-monitor 1280x720` starts on vgem ("Created gbm renderer for
  /dev/dri/renderD128"), adds the virtual monitor `Meta-0` and exports
  `org.gnome.Mutter.RemoteDesktop`, all without a seat or a display. This is the
  session the GNOME Remote Desktop remote login creates: the RDP client signs in
  at a headless GDM greeter, and GDM starts a seatless headless GNOME session,
  which is the logind shape MiOS-DEV already supports. `transports` reports
  `gnome` available with `grd-remote-login` as its default, once
  `gnome-remote-desktop.service` is installed.
- **MiOS-Tmux** needs no compositor and is always available.
- **Reaching MiOS-DEV.** The tailnet ends on the Windows host. Its portproxy
  forwards each exposed port to the guest's eth0 address, so the connection
  arrives from the guest's default-route gateway, the Windows side of the WSL
  NAT. `allow_hosting_gateway` admits exactly that one address for
  `[ports].vnc`, never the NAT subnet. The Windows rules decide who reaches
  the Windows listener.

Making the MiOS session run in MiOS-DEV needs one of two changes:

- a Hyprland/aquamarine Wayland backend that accepts linux-dmabuf v3 and opens
  the parent's render node itself, so it can nest in a headless mutter;
- a WSL kernel with vkms.

Neither is shipped. The Hyprland build lives in
`tools/native/mios-gen/src/hyprland_build.rs`, its patches in
`usr/share/mios/hyprland/patches/`.

## Keys

| Key | Meaning |
|---|---|
| `[ports].vnc` | VNC listener port (desktop band, after `open_terminal`) |
| `[remote.vnc].enabled` | the VNC transport and its firewall opening |
| `[remote.vnc].mode`, `virtual_output`, `virtual_mode`, `virtual_position`, `virtual_workspace`, `output`, `keep_virtual_output` | which output is shared |
| `[remote.vnc].listen_address`, `max_fps`, `keyboard_layout`, `capture_dmabuf`, `wayvnc_binary` | wayvnc runtime |
| `[remote.vnc].auth`, `cert_dir`, `cert_days` | authentication and generated TLS material |
| `[remote.vnc].allow_tailscale`, `allow_lan`, `allow_hosting_gateway` | who the firewall admits |
| `[remote.sessions].order`, `[remote.sessions.<type>]` | session types and their transports |
| `[remote.transports.<name>]` | protocol, `[ports]` key, unit, scope, gating table |
