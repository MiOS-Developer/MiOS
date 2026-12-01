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
resolved port, a `uri_template` such as `vnc://{host}:8350`, its serving unit,
and its own `available` and `reason`. A session's `default` is its first
available transport.

The same report decides which rows the session selector (`miosd sessions`) and
the Guacamole connections offer: the logic is one library,
`tools/native/mios-service-core/src/remote_avail.rs`. A transport is unavailable,
with the first of these reasons that applies:

1. the session's compositor cannot run here (on a WSL guest the reason also says
   how the session is served instead, `[remote.sessions.<type>].wsl_hint`);
2. its unit is not installed;
3. its provider's switch is off (`provided_by`, e.g. `[remote.vnc].enabled`);
4. none of its `binaries` is installed;
5. a secrets.env key it signs in with is unset (`secrets`; checked only where
   secrets.env is readable, that is as root). The reason names the
   `provisioner` unit that generates it;
6. its server does not hold the sign-in yet: the provisioner's secret-free record
   (`stamp`, a world-readable JSON file naming the port and the key names) is
   missing, invalid, or names another port. The record is read on the host
   itself only, so the selector (running as the operator) knows the sign-in is
   set without reading secrets.env;
7. on a WSL guest, the Windows host does not forward its port
   (`[firewall.windows].expose`). A transport with `wsl_port` is reached on that
   key there: MiOS-DEV's sshd is `[ports].ssh_wsl`, not `[ports].ssh`;
8. probed on the host itself: the operator's live session is not running
   (`live_session`), or nothing listens on the port.

`transports` probes the host it runs on (`/proc/net/tcp*`, the operator's
`/run/user/<uid>`, secrets.env). The JSON says `"probed": true` then; it also
lists the `[streaming.hosts.*]` launch hints under `streams`, each gated by the
`[streaming].capability` marker.

The session selector probes its own node the same way when it starts. Every
other MiOS node answers the selector's `miosd sessions --list --local` with its
own probe (the node's `availability`), so a peer's rows say what that peer can
serve now. A node that sends none (an older miosd) is judged on its role's
hardware alone: a `dev` host as a WSL guest, a `blade` host as bare metal. A row
the report rules out stays in the selector, dimmed, with the reason;
`miosd remote-session resolve` judges the host it is given on its roles the same
way.

A Windows host (a `windows-interop` or `native-windows` peer) is judged too, on
two kinds of facts (`[windows.remote]` `probe_*`, the `WindowsJudge` of
`remote_avail.rs`):

- **Its own, read-only.** Its inventory listing prints one marked facts line
  before the tmux sessions: the console user and the `PrincipalSource` of each
  MiOS account (`Get-LocalUser`, no elevation, nothing changed). An RDP row
  that signs in as an account linked to a Microsoft account, Azure AD or Active
  Directory, or one the host does not have, is ruled out. Windows RDP signs in
  with local MiOS accounts only, so NLA refuses a Microsoft-linked `.\user`.
  The reason is `[windows.remote].microsoft_account_reason`: switch the account
  in Windows yourself (Settings > Accounts > Your info > Sign in with a local
  account instead). MiOS never converts it, because that takes the account's
  own password in Windows' UI. Until then the Sunshine stream row, which signs
  nobody in, is the way in. The Guacamole browser row of a Windows session
  dials RDP as well, so it shares the RDP row's verdict.
- **What the selector's host reaches.** While the inventory runs, the selector
  dials `[ports].windows_rdp` and the TCP ports of `[streaming.hosts.mios-sunshine]`
  on the host's tailnet address, each within `probe_timeout_ms`. A refused port
  (nothing listens) rules its rows out. A silent port does so only when the
  selector's host has a tailnet address of its own. A NAT guest such as MiOS-DEV
  is filtered by Windows' tailnet-only rules, where a tailnet client is not.
  Steam's fixed band is not dialled.

| Session type | Compositor | Transports (first available is the default) |
|---|---|---|
| `mios`: Hyprland + extensions + Quickshell, GTK/Qt apps | `hyprland` | `rdp-live` (`[ports].rdp`, `[remote.rdp]`), `vnc` (`[ports].vnc`, `[remote.vnc]`) |
| `gnome`: GNOME | `mutter`, headless | `grd-remote-login` (`[ports].rdp_gnome`, `[remote.gnome]`) |
| `tmux-os`: MiOS-Tmux sessions, apps and TUIs | none | `ssh` (`[ports].ssh`; `[ports].ssh_wsl` on a WSL guest), `ttyd` (`[ports].ttyd_bash`, loopback) |

GNOME Remote Desktop cannot drive Hyprland, so the MiOS session uses the
wlroots-protocol transports: RDP through `[remote.rdp]` (xrdp, or the native
server, both capturing through wayvnc on UNIX sockets) and plain VNC through
`[remote.vnc]`. The GNOME entry only points the session type at the GNOME Remote
Desktop remote login on `[ports].rdp_gnome`. That server, its TLS, its
credentials and GDM are provisioned by `[remote.gnome]` (`mios-rdp gnome`).

## GNOME remote login

`mios-rdp-gnome.service` provisions it at every boot, on a Blade and in the
MiOS-DEV WSL guest alike, with no manual step:

1. The RDP handshake credentials GNOME Remote Desktop checks before the GDM
   greeter (`username_key`, `password_key`) are generated into the root-only
   secrets.env when unset: the user name from `username_source`
   (`[identity].username`), a password of `password_bytes` random bytes.
   `mios-gen gnome-login ensure` writes them atomically (0600) and prints key
   names only. A key the operator set is kept. `generate_credentials = false`
   leaves both to the operator; GNOME remote login stays off until they are set.
2. The host TLS certificate, the port and the credentials go to the system
   daemon (`grdctl --system`); the password travels on stdin only.
3. Once the daemon holds them, `mios-gen gnome-login stamp` writes the
   secret-free record `stamp_file` that the availability report reads.
4. GDM starts for remote login only (`mios-gdm-remote.service`): logind's seat
   records are hidden from it, so it never opens a greeter on a console seat (a
   Blade's belongs to the MiOS greeter, a WSL guest has none), and it does not
   conflict with the Blade console login on `getty@tty1`. On a host whose own
   `gdm.service` runs (a GNOME desktop console), that one serves the remote
   login instead.
5. On a WSL guest the remote login's headless GNOME shells render surfaceless
   on llvmpipe and run without Xwayland: `wsl_session_env` is written to
   `/run/mios/rdp/gnome-session.env`, which the shells' user drop-in reads, and
   mutter ignores vgem (`62-mios-vgem-mutter.rules`). Without it Mesa renders
   through d3d12 on `/dev/dxg`, and mutter aborts at start because WSLg mounts
   `/tmp/.X11-unix` read-only, so Xwayland cannot create its socket. X11-only
   applications therefore do not run in a GNOME remote session on MiOS-DEV;
   Wayland applications do. Elsewhere the file is absent and the shell keeps its
   GPU and Xwayland.

To sign in from the Windows App, `sudo mios-rdp gnome credentials` prints the
user name and password once, onto a terminal (`--pipe` to write them
elsewhere). The GDM greeter then asks for the Linux account's own login.
Guacamole's `gnome@<this host>` connection reads the same keys server-side
(`credentials_scope = "host"`), so the browser path asks for nothing; a peer's
`gnome@<peer>` connection asks, because each host generates its own.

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

- **Hyprland (the `mios` session) needs vkms in MiOS-DEV.** Hyprland always
  needs either the DRM backend on a KMS device or a parent compositor through
  its Wayland backend, and the stock WSL kernel gives it neither:
  - Started headless, with neither, it aborts with `CBackend::create() failed!`
    (aquamarine's headless backend has no allocator without a DRM device).
  - Nested in WSLg, the parent offers no linux-dmabuf.
  - Nested in a headless `mutter` parent, the parent offers linux-dmabuf v3,
    while Hyprland's Wayland backend binds v4 (`invalid version for global
    zwp_linux_dmabuf_v1`).

  MiOS-DEV therefore gets the kernel's virtual KMS driver, vkms
  (`[wsl2.kernel]`, `usr/share/doc/mios/wsl-kms.md`): built as modules for the
  running WSL kernel, loaded by `mios-wsl-kms.service`, its card named
  `/dev/dri/igpu`. `mios-wsl-desktop.service` (the operator's user unit) then
  starts the same `mios-gen hyprland-session` a Blade runs, headless on that
  card, and its session brings `mios-vnc.service`. Until vkms is loaded,
  `transports` reports the `mios` session unavailable with the missing step
  (no build for this kernel, not installed, not loaded, refused by the kernel)
  and how MiOS-DEV serves the MiOS session meanwhile: the MiOS terminal desktop
  (`miosd desktop`, through the root → `runuser -l` logind hand-off) on the
  tmux-os row.
- **VNC forward.** `[firewall.windows].expose` lists `vnc`, tailnet-only, and
  `requires_wsl2 = ["vnc:kms"]` holds that forward while `[wsl2].kms = "none"`.
  On a WSL guest wayvnc captures into shared memory (no `-g`): the desktop
  renders in software (Mesa kms_swrast/llvmpipe on vkms dumb buffers), and no
  render node there can back a GPU dmabuf.
- **Headless GNOME runs in MiOS-DEV.** `gnome-shell --headless --no-x11
  --virtual-monitor 1280x720` starts on vgem ("Created gbm renderer for
  /dev/dri/renderD128"), or with no render node at all ("Created surfaceless
  renderer without GPU", the remote login's path here); without `--no-x11` it
  aborts ("Failed to start X Wayland: Directory "/tmp/.X11-unix" is not
  writable"). It adds the virtual monitor `Meta-0` and exports
  `org.gnome.Mutter.RemoteDesktop`, all without a seat or a display. This is the
  session the GNOME Remote Desktop remote login creates: the RDP client signs in
  at a headless GDM greeter, and GDM starts a seatless headless GNOME session,
  which is the logind shape MiOS-DEV already supports. `transports` reports
  `gnome` available with `grd-remote-login` as its default once
  `mios-rdp-gnome.service` has provisioned it (the record exists) and the
  daemon listens on `[ports].rdp_gnome`. The remote login's shells render
  surfaceless on llvmpipe here (see GNOME remote login above).
- **MiOS-Tmux** needs no compositor and is always available.
- **Reaching MiOS-DEV.** The tailnet ends on the Windows host. Its portproxy
  forwards each exposed port to the guest's eth0 address, so the connection
  arrives from the guest's default-route gateway, the Windows side of the WSL
  NAT. `allow_hosting_gateway` admits exactly that one address for
  `[ports].vnc`, never the NAT subnet. The Windows rules decide who reaches
  the Windows listener.

The MiOS session runs in MiOS-DEV through vkms rather than a compositor patch
(a Hyprland/aquamarine Wayland backend that accepted linux-dmabuf v3 would also
nest it in a headless mutter): vkms keeps Hyprland's own DRM backend, the
upstream compositor and the whole MiOS session exactly as a Blade runs them.
`mios-gen wsl-kernel status` prints the device's state.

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
| `[remote.clients].<protocol>` | the clients of every transport of that protocol (`rdp`, `vnc`, `ssh`, `http`), listed once |
| `[remote.transports.<name>].binaries`, `secrets`, `stamp`, `provisioner`, `live_session`, `wsl_port` | what the availability report checks before a row is offered |
| `[remote.gnome].generate_credentials`, `username_source`, `password_bytes`, `stamp_file` | GNOME remote login's generated sign-in and its provisioning record |
| `[remote.gnome].display_manager`, `console_gdm`, `wsl_session_env` | the remote-login-only GDM, the console GDM it yields to, a WSL guest's shell renderer |
| `[remote.sessions.<type>].wsl_hint` | how a WSL guest serves a session type it cannot run |
| `[wsl2].kms`, `[wsl2.kernel]` | the vkms KMS device of the MiOS session on a WSL guest (`usr/share/doc/mios/wsl-kms.md`) |
| `[firewall.windows].requires_wsl2` | expose keys a Windows host forwards only while a `[wsl2]` switch is on (`vnc:kms`) |
