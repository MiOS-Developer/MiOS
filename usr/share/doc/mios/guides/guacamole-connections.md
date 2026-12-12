<!-- AI-hint: Operator guide to the Guacamole connections MiOS renders from mios.toml [guacamole]: which mesh hosts and session types get a connection, the secrets.env keys guacd signs in with server-side, the stable connection id and client URL form the session selector links to, and how to check a render. -->
<!-- AI-related: usr/share/mios/mios.toml, usr/share/containers/systemd/mios-guacamole.container, tools/native/mios-gen/src/guacamole.rs, tools/native/mios-service-core/src/tailnet.rs -->

# Guacamole connections

`mios-guacamole` streams every mesh host's sessions to a browser. Its
connections are not configured by hand: `mios-gen render-guacamole` generates
them from `[guacamole]` in `usr/share/mios/mios.toml` each time the container
starts (the Quadlet's `ExecStartPre`, run as root). guacd signs in to the
target server-side. A connection can use a provisioned credential or ask
for it interactively. For private MiOS on WayVNC, keep PAM enabled and use
the [certificate-verified guacd VNC client](../../../../../tools/patches/guacamole/README.md)
where the backend requires X509Plain.

## What gets a connection

Each mesh host gets one connection per session type its kind offers
(`[guacamole.offer]`):

| Kind | Which hosts | Sessions |
|---|---|---|
| `blade` | this host (over loopback) and every tailnet peer whose OS is `linux` and whose HostName matches `[terminal.sessions].node_host_glob` | `mios`, `gnome`, `tmux-os` |
| `windows` | every tailnet peer whose OS is `windows` | `windows`, `windows-admin` |
| `guest` | the MiOS-DEV WSL guest each Windows peer carries, labelled `<host>-dev` (`guest_suffix`) and reached at that host's tailnet address through its portproxy | `mios`, `gnome`, `tmux-os` |

Only MiOS hosts get connections: a discovered peer must carry one of
`[guacamole].peer_tags` (by default the MiOS host tags `tag:mios-blade`,
`tag:mios-full`, `tag:mios-dev`), so cloud and agent nodes on the same tailnet
are left out and every host renders the same set. `skip_offline = true` also
leaves out a peer the tailnet reports offline when the render runs.

Peers come from this host's tailnet view (`[tailscale.status]`,
`tools/native/mios-service-core/src/tailnet.rs`): `tailscale status --json` of its
own tailscaled, or -- on a WSL guest such as MiOS-DEV, which runs none -- its
Windows host's `tailscale.exe` through WSL interop, run as
`[os_control].windows_interop_user`. There the status's Self is the Windows host:
it is listed as a `windows` host at its tailnet address, and the guest labels
itself `<windows host><guest_suffix>` with the `guest` offer, the id every other
host derives for it. Shared-in nodes and exit nodes a VPN provider hosts are left
out. When there is no view, the render says why (WSL interop off, no Windows
tailscale, the interop account). A host no view can list goes in the host tier
(`/etc/mios/mios.toml`):

```toml
[[guacamole.hosts]]
name     = "b550"
address  = "b550.<tailnet>.ts.net"
kind     = "blade"
sessions = ["gnome", "tmux-os"]   # optional: overrides the offer
```

`self_name` sets this host's label when its tailnet HostName (or a guest's
derived label) is not the name the rest of the mesh uses, and `self_kind`
names the offer list of a host that is not a WSL guest seen through its
Windows host.

Session types (`[guacamole.sessions.*]`):

| Session | Protocol | Target port (`port_key`) | Login |
|---|---|---|---|
| `mios` | VNC | `[ports].vnc`: your own MiOS desktop without a screen (`[remote.vnc]`, `mios-vnc.service`; VeNCrypt TLS, PAM). `mios-live` is the same on `[ports].vnc_live`: the screen of the machine | `[identity].username`, `MIOS_GUACAMOLE_VNC_PASSWORD` (that account's own password: wayvnc checks it through PAM) |
| `gnome` | RDP | `[ports].rdp_gnome`: GNOME Remote Desktop's remote login (`[remote.gnome]`) | `[remote.gnome]`'s `MIOS_RDP_GNOME_USER`, `MIOS_RDP_GNOME_PASSWORD` (`transport_credentials = true`: the keys `[remote.transports.grd-remote-login].secrets` names): the handshake credentials `mios-rdp gnome` generates on each host (`credentials_scope = "host"`), so only this host's own `gnome@<host>` carries them; a peer's connection names `[identity].username` and asks for the password (`sudo mios-rdp gnome credentials` on that host shows it) |
| `tmux-os` | SSH | `[ports].ssh`, running `[terminal.remote_login].session_command` (the MiOS Session Selector) | `[identity].username`, `MIOS_GUACAMOLE_SSH_KEY`, `MIOS_GUACAMOLE_SSH_PASSPHRASE` |
| `windows` | RDP | `[ports].windows_rdp`, domain `<host>` (the console user reconnects to the console session) | `[identity].username`, `MIOS_GUACAMOLE_WINDOWS_PASSWORD` |
| `windows-admin` | RDP | `[ports].windows_rdp`, domain `.` | `[identity].admin_username`, `MIOS_GUACAMOLE_WINDOWS_ADMIN_PASSWORD`; carries a warning, because Windows disconnects the console session |

Values the sessions share are declared once in `[guacamole.defaults]`: the
login source (`username_source`, the operator's own account) and every RDP
session's guacd parameters (`[guacamole.defaults.parameters.rdp]`: `security =
"nla"`, `ignore-cert`, `resize-method = "display-update"`). A session's own key
overrides its default, and its `parameters` override the protocol's defaults one
parameter at a time: GNOME sets only `security = "any"`, `windows-admin` only its
`username_source`.

A session whose `port_key` is not in `[ports]` is skipped, and the render says
which key is missing. `vnc` is the port `[remote.transports.vnc]` serves;
`windows_rdp` is the Windows host's own RDP listener (protocol-pinned). The Blade owns the
hardware: a hosted guest has no GPU encoder or display, so its desktops are
software VNC/RDP; the Blade's own
hardware-encoded streams are Sunshine's, not Guacamole's.

A connection whose target cannot serve its session is not rendered either,
in the spirit of `SKIP_IF_UNAVAILABLE`: Guacamole never shows a connection that
cannot connect. The render asks the same availability report the session
selector uses (`mios-gen remote-desktop transports`,
`tools/native/mios-service-core/src/remote_avail.rs`), on the durable facts of
each target:

- **this host** is probed: its DRM devices, installed units and server
  programs, and the secrets.env keys a server signs in with;
- **a guest** is a WSL guest: it cannot run Hyprland (`mios@<host>-dev` is
  skipped, with how MiOS-DEV serves the MiOS session instead), and it is reached
  only on the ports its Windows host forwards (`[firewall.windows].expose`), so
  `tmux-os@<host>-dev` dials `[ports].ssh_wsl`, not `[ports].ssh`;
- **a Blade** peer is bare metal by assumption; a Windows host is not judged.

What is live only now (a desktop not running at render time) is left to the
selector, which checks it when you choose. Each skipped connection is a render
note (`<id>: skipped -- <reason>`) and an entry of `connections.json`'s
`unavailable` list with its `reason`.

## Credentials

Every credential is a key in `/etc/mios/secrets.env` (root, mode 0600), read
only at render time:

- `MIOS_GUACAMOLE_PASSWORD` (else `MIOS_OPERATOR_PASSWORD`): the Guacamole web
  login of `[identity].username`. It is stored as a SHA-256 hash.
- The per-session keys in the table above. `MIOS_GUACAMOLE_SSH_KEY` holds the
  base64 of the private key, because secrets.env holds one line per key;
  authorize its public key on the nodes.

When a key is unset the render still succeeds. A connection without its
password renders without it and Guacamole asks for it. An SSH session without
its key is skipped, because sshd accepts public keys only. With no web login
set, no file login renders and Guacamole starts anyway. The render names the
missing keys, never a value.

The rendered `user-mapping.xml` is `root:mios-guacamole` mode 0640 on `/run`
(`[guacamole].runtime_dir`) and is never in the image. guacd reaches every
target over the tailnet. The RDP servers present self-signed host certificates
and guacd keeps no trust store, so the RDP sessions set `ignore-cert`.

## Connection ids and URLs

The session selector links to these, so they stay stable. Its entry ids are the
session types (`mios`, `gnome`, `tmux-os`, `windows`, `windows-admin`), so a
"Browser stream" row opens exactly the `<entry>@<host>` connection, built with
the same helpers as the render (`tools/native/mios-service-core/src/remote_avail.rs`),
on the origin below.

- **Id:** `<session>@<host>`, for example `gnome@b550` or `tmux-os@x570-dev`.
  `<host>` is the lowercase `[a-z0-9-]` label of the tailnet HostName or the
  host-tier name. The id changes only when that label or the session key
  changes. Another peer joining or leaving the mesh never renames a
  connection.
- **Client URL:** `<origin><url_path>/#/client/<cid>`, where `cid` is
  `base64("<id>" NUL "c" NUL "<data_source>")` with `+`, `/` and `=`
  percent-encoded, as Guacamole's own links carry it. `url_path` is
  `/guacamole` and `data_source` is `default` (Guacamole's file provider).
  For example, `gnome@b550` is
  `/guacamole/#/client/Z25vbWVAYjU1MABjAGRlZmF1bHQ%3D`.
- **Origin:** the Tailscale Service that carries
  `[tailscale.serve.routes.guacamole]`
  (`https://guacamole.<tailnet>.ts.net`), else that route on this node's name
  (`https://<node>.<tailnet>.ts.net:<[ports].guacamole_web>`).

Print one from the SSOT alone, with no secrets and no tailnet state:

```bash
mios-gen guacamole-url --host b550 --session gnome --base https://guacamole.<tailnet>.ts.net
```

The render also writes `/run/mios-guacamole/connections.json` (mode 0644, no
secrets). It is an OpenAI-style list, with one `guacamole.connection` object
per connection: `id`, `host`, `kind`, `session`, `label`, `protocol`, `path`,
`url`, `credentials` (`server` when guacd holds every credential, `prompt`
when Guacamole will ask) and `warning`. Its `unavailable` list names each
connection that was not rendered, with `available: false` and the `reason`.

## Checking a render

```bash
sudo mios-gen render-guacamole --root / --dry-run   # notes and the catalog; writes nothing
sudo mios-gen render-guacamole --root /             # re-render; Guacamole re-reads user-mapping.xml when it changes
```

Guacamole also loads its PostgreSQL provider, whose schema is not seeded in
the `mios` database. `SKIP_IF_UNAVAILABLE` (`[guacamole].skip_if_unavailable`)
keeps that provider's failure from blocking the file login.
