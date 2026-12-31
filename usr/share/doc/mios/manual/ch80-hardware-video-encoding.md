<!-- AI-hint: Chapter 80: Hardware Video Encoding and the Sunshine Streaming Host (task_479, task_2712). Covers how a host proves that it owns a GPU encoder, who picks the codec, portal and PipeWire capture, the user-scope Sunshine container, its ports and firewall, pairing, and the session selector's launch hints. -->

# Chapter 80: Hardware Video Encoding and the Sunshine Streaming Host

> Part VIII: Substrate Daemons, Resilient Clustering & Hardware Acceleration of the [MiOS manual](../manual.md).

This chapter documents how MiOS streams a desktop to Moonlight clients: which hosts may stream, how the desktop is captured, and how the Sunshine container, its ports and its pairing work.

```mermaid
flowchart LR
    Desktop["Wayland desktop"] --> Portal["xdg-desktop-portal ScreenCast"]
    Portal --> PW["PipeWire"]
    PW --> Sunshine["mios-sunshine (user-scope container)"]
    GPU["GPU encoder (Intel, AMD or NVIDIA)"] --- Sunshine
    Sunshine -->|tailnet only| Client["Moonlight client"]
```

---

### <a name="80_hardware_encoder_discovery"></a>80.Hardware Encoder Discovery: Proof That a Host Owns an Encoder

> Path Reference: `/usr/share/doc/mios/manual.md#80_hardware_encoder_discovery`

`_gpu_encoder_owned` in `usr/lib/mios/blade.sh` decides whether a host has a hardware encoder. Both conditions must hold:

- The host is bare metal (`systemd-detect-virt` says `none`).
- A DRM render node (`/sys/class/drm/renderD*`) has a PCI vendor listed in `[streaming.encoder].vendors`: AMD `0x1002`, Intel `0x8086` or NVIDIA `0x10de`.

The check does not list codecs or encoder generations. Sunshine tests the encoders itself when it starts, and its log names the ones it found. A host without a proven encoder does not hold `stream-host`, so MiOS does not start Sunshine there.

---

### <a name="80_codec_priority_hierarchy"></a>80.Codec Choice: Sunshine and the Client

> Path Reference: `/usr/share/doc/mios/manual.md#80_codec_priority_hierarchy`

MiOS sets no codec order. Sunshine offers the codecs its encoder supports (H.264, and HEVC or AV1 where the GPU has them), and Moonlight picks one of them. To force a codec, change the video codec setting in Moonlight.

---

### <a name="80_dmabuf_zero_copy_architecture"></a>80.Desktop Capture: Portal and PipeWire

> Path Reference: `/usr/share/doc/mios/manual.md#80_dmabuf_zero_copy_architecture`

Sunshine runs with `capture=portal`: it asks xdg-desktop-portal for a ScreenCast session and receives the frames through PipeWire. Whether frames travel as DMA-BUF handles or as copies in shared memory is negotiated between the compositor, PipeWire and Sunshine; MiOS does not configure it.

---

### <a name="80_sunshine_streaming_container"></a>80.Sunshine Streaming Containerization & CDI Configuration

> Path Reference: `/usr/share/doc/mios/manual.md#80_sunshine_streaming_container`

The Sunshine streaming service is a rootless, user-scope Quadlet that runs under
the logged-in user's own systemd, because it streams that user's desktop:
[`usr/share/containers/systemd/users/mios-sunshine.container`](file:///usr/share/containers/systemd/users/mios-sunshine.container),
generated from `[containers.mios-sunshine]` and listed in `[quadlets.scope].user`
in `usr/share/mios/mios.toml`. It starts with the graphical session
(`WantedBy=graphical-session.target`) and never for system accounts
(`ConditionUser=!@system`).

#### Key Quadlet Configuration Directives:
- **Identity**: `User=%U`, `Group=%G`, `UserNS=keep-id` -- the container runs as the session user (Law 6: no root, no allowlist entry); `GroupAdd=keep-groups` carries that user's `video`/`render`/`input` membership to the devices below.
- **Capture**: `capture=portal` -- xdg-desktop-portal ScreenCast and PipeWire, reached through the user's runtime directory (`%t`, mounted read-only: Wayland, PipeWire, Pulse and the session bus). KMS capture is not used: it needs host `CAP_SYS_ADMIN`, which a rootless unit cannot hold.
- **CDI Device Access**: `AddDevice=/dev/dri` and `AddDevice=nvidia.com/gpu=all` give the encoder the DRM render nodes and NVIDIA devices.
- **Input Injection**: `AddDevice=/dev/uinput` provides virtual mouse, keyboard, and gamepad simulation for remote Moonlight controllers (the `input` group owns `/dev/uinput`, see `usr/lib/udev/rules.d/99-mios-uinput.rules`).
- **Linux Capabilities**: `CAP_SYS_NICE` only, for real-time scheduling of the encoder thread.
- **State**: `%h/.config/sunshine`, created before start, holds pairing and configuration per user.
- **Image store**: the image is baked into the OS image (`[build.bake].core`), but a user-scope unit reads its own rootless store, not bootc's root store.
- **Network Mode**: `Network=host` eliminates container bridge NAT latency; Sunshine binds the stream band of `[ports.categories.stream]` (`Exec=capture=portal port=<[ports].sunshine>`), and the firewall below decides who reaches it.

---

### <a name="80_streaming_across_the_mesh"></a>80.Streaming Across the Mesh: Blades Only, Tailnet Only

> Path Reference: `/usr/share/doc/mios/manual.md#80_streaming_across_the_mesh`

The Blade owns the GPU encoder and the display; a hosted guest (the MiOS-DEV WSL
guest, a VM, a container) has neither. Every streaming host surface therefore
requires the `stream-host` capability (`[streaming].capability`):

- **Who grants it**: `[blade.archetypes]` `hybrid`, `compute` and `desktop`. A
  seat (`endpoint`) grants nothing.
- **Who holds it**: role-apply writes `/etc/mios/blade.d/stream-host` only where
  `[blade.hardware_caps]` proves the `gpu-encoder`: bare metal
  (`systemd-detect-virt` says `none`) with a DRM render node whose PCI vendor is
  in `[streaming.encoder].vendors` (AMD VCN through VA-API on the B550 dGPU and
  the PS5 APU, Intel Quick Sync, NVIDIA NVENC). The proof applies to `FEATURES`
  and `mios blade add-capability` too, so a WSL guest demoted to
  `[blade].wsl_gpu_fallback` keeps `gpu-serving` and still never holds
  `stream-host`.
- **What it gates**: `mios-sunshine` requires `service-plane` and `stream-host`
  (`[blade.requires]`). It is a user-scope Quadlet, so the drop-in fan-out
  (`automation/48-mios-dropin-fanout.sh`) writes its capability drop-ins under
  `/usr/lib/systemd/user/mios-sunshine.service.d/`, where the user manager reads
  them.

#### Ports

| Key | Port | Protocol | Reaches the tailnet |
|---|---|---|---|
| `sunshine_https` | 47984 | TCP | yes |
| `sunshine` (Sunshine's base `port`) | 47989 | TCP | yes |
| `sunshine_web` (web UI and API; MiOS pairs through it on the host) | 47990 | TCP | **no**, `local_only` |
| `sunshine_video` / `sunshine_control` / `sunshine_audio` | 47998 / 47999 / 48000 | UDP | yes |
| `sunshine_rtsp` | 48010 | TCP and UDP | yes |
| `steam_stream_udp` .. `steam_remote_play` | 27031-27036 | UDP | yes, where `[packages.steam].enable` |
| `steam_remote_play` .. `steam_stream_tcp` | 27036-27037 | TCP | yes, where `[packages.steam].enable` |

`[ports.categories.stream]` is Sunshine's own offset table: its members sit at
`port - 5`, `port`, `port + 1`, `+9`, `+10`, `+11` and `+21`, so moving the base
moves the whole band, as Sunshine does. Steam's ports are Valve's and pinned.
Steam Link on a headset (wireless SteamVR) rides the same Remote Play ports.

#### Firewall

`mios-gen stream-firewall` renders one firewalld service per
`[streaming.hosts.<name>]` into `/usr/lib/firewalld/services/<name>.xml`
(`mios-sunshine`, `mios-steam-remote-play`; a `mios-gen sync` step, drift-checked).
`mios-stream-firewall.service` runs `mios-gen stream-firewall --root / --apply` on
every host after `mios-role.service`. It removes each service from every zone,
then, on a host holding `stream-host` (and with the surface's `when` key true),
re-adds it on the tailnet only: to the zone holding
`[streaming].tailnet_interface` (`[remote.rdp].tailscale_interface`), or, when
that interface sits in a catch-all zone (`public`, `drop`, `block`, the default),
as rich rules limited to `[streaming].tailnet_cidrs`
(`[remote.rdp].tailscale_cidrs`). The service ports follow the layered SSOT, so a
host-tier port override reaches firewalld too. Nothing is ever opened on the LAN
or in `[firewall].open_ports`; the Windows host's Sunshine and its exposure are
the Windows bootstrap's, not this unit's.

#### Pairing

Pairing is one MiOS step. Nobody opens Sunshine's web UI, whose port stays
`local_only`. Start pairing in Moonlight: add the host if it is not listed, then
select it. Moonlight shows a 4-digit PIN. Give that PIN to MiOS in any of these
ways:

- `miosd stream pair --host <host> --pin <PIN> [--name <client>]` on any MiOS
  node. `--host` is the host's selector name, MagicDNS name or address. With no
  `--host` it pairs this host, and `--windows` pairs this WSL guest's Windows
  host.
- The session selector: Options > **Pair a Moonlight client** asks for the host
  and the PIN. A Sunshine row's instructions also ask for the PIN right after the
  host and application they print.

The verb submits the PIN to Sunshine's local API on the host that runs Sunshine.
It reaches a Blade over the mesh SSH path of `[terminal.sessions]` and a Windows
host through its WSL guest (a `windows-interop` peer). There it runs as root
(`sudo -n`; MiOS's wheel policy needs no password), because the API login lives
in root's secrets.env. The calls, as the latest Sunshine release documents them:

| Call | Body | Answer |
|---|---|---|
| `GET /api/pin` | (none) | `{"pairings":[{"id","name","address"}]}`, the clients waiting to pair |
| `POST /api/pin` | `{"pairing_id","pin","name"}` | `{"status":true}` paired, `false` for a wrong PIN, a cancel or a timeout |
| `POST /api/password` | `{"newUsername","newPassword","confirmNewPassword"}` | accepted without a login only while Sunshine has none |

Every call uses HTTP basic auth over TLS to `localhost` on the web port: on a
Blade `[ports].sunshine_web`, on Windows `[ports].sunshine` plus
`[remote.sunshine].web_offset`. A request with no Origin or Referer is not a
browser's, so it needs no CSRF token. With one waiting client the PIN answers
it. With several, the verb lists them and takes `--pairing-id`. A release
without the pending list takes `{"pin","name"}`. The API client is curl, or
Windows' own `curl.exe` through interop. It reads each request (URL, login,
body) from stdin, `--config -`, so no credential reaches an argv, a log or a
URL.

**The API login.** `miosd stream login` claims a Sunshine that has no login yet.
It saves a login it generates to `<[paths].etc_dir>/secrets.env` (0600 root,
`[remote.sunshine]` `username_key`/`password_key`; the Windows host's under
`[remote.sunshine.windows]` in its guest's secrets.env), then sets it. The value
is never printed. `mios-sunshine-login.timer` runs `miosd stream login --auto`
until the user-scope Sunshine (or the Windows host's) answers. The Windows
bootstrap also claims the Windows host's right after MiOS-DEV is provisioned. A
Sunshine whose login someone else set is never overwritten: put that login
under the keys instead. Retrieval is an explicit local root command, `sudo miosd
stream login --show`. Sunshine keeps the paired clients in the user's
`%h/.config/sunshine` (Windows: its own config directory).

The Portal shows the same `launch_help` with a Sunshine row. The Portal runs
unprivileged and reaches neither the mesh SSH identity nor secrets.env, so it
offers no PIN form. It points to the selector or the verb.

#### Launch hints (the session selector's contract)

Each `[streaming.hosts.<name>]` surface a client can launch declares a selector
hint. The session selector consumes these names:

| SSOT key | Meaning |
|---|---|
| `[streaming].capability` | the marker a host must hold to offer any surface: `/etc/mios/blade.d/<capability>`, listed in `MIOS_BLADE_CAPS` (`/run/mios/blade.env`) and as `mios.capability/<capability>` on a k3s node |
| `[streaming.hosts.<name>].launch_uri` | the launch hint; `{host}` is the host's tailnet name, `{port}` is `launch_port` |
| `[streaming.hosts.<name>].launch_cli` | the same launch as a client command line, split on whitespace |
| `[streaming.hosts.<name>].launch_port` | the `[ports]` key `{port}` names; it must be opened over TCP on the tailnet |
| `[streaming.hosts.<name>].launch_help` | what to do where the selector cannot launch the client itself (a remote terminal): the pairing or sign-in steps, over the same `{host}` and `{port}` |
| `[streaming.hosts.<name>].when` | an SSOT boolean the host must also have true (`packages.steam.enable` for Steam) |

The resolver projects them like every SSOT key, for example
`MIOS_STREAMING_CAPABILITY` and `MIOS_STREAMING_HOSTS_MIOS_SUNSHINE_LAUNCH_URI`
(`_LAUNCH_CLI`, `_LAUNCH_PORT`, `_LAUNCH_HELP`). The parsing and the capability
gate are one library shared with the selector and `mios-gen remote-desktop
transports` (`tools/native/mios-service-core/src/remote_avail.rs`).

The shipped hints:

- `mios-sunshine`: `moonlight://{host}:{port}/Desktop` and
  `moonlight stream {host}:{port} Desktop`, with `{port}` = `[ports].sunshine`.
  `moonlight://` is the selector's scheme: a Moonlight client registers no URI
  handler, so the selector runs `launch_cli` (Moonlight's `stream` command) or
  hands the client `{host}:{port}`. `Desktop` is Sunshine's default application.
  The selector runs `launch_cli` only on its own graphical seat: a logind session
  of type `wayland` or `x11` (`XDG_SESSION_TYPE`) with its display
  (`WAYLAND_DISPLAY` or `DISPLAY`), never over SSH (`SSH_CONNECTION`), which is
  how the web terminal reaches it too. From a remote terminal it prints the
  `launch_uri` link (OSC 8), `{host}:{port}`, the application and `launch_help`.
- `mios-steam-remote-play`: `steam://open/bigpicture` and
  `steam steam://open/bigpicture`. A `steam://` URI names no host: the client's
  Steam lists the Remote Play hosts signed in to the same account and streams
  from the one the operator picks.

`mios-gen stream-hints [--root /] [--host <name>]` fills the templates from the
layered SSOT and prints them as an OpenAI-format list:

```json
{
  "object": "list",
  "data": [
    {
      "id": "mios-sunshine",
      "object": "mios.stream.launch_hint",
      "host": "<name>",
      "scheme": "moonlight",
      "uri": "moonlight://<name>:47989/Desktop",
      "command": ["moonlight", "stream", "<name>:47989", "Desktop"],
      "port": 47989,
      "help": "Moonlight registers no moonlight:// handler: add the host <name>:47989 in Moonlight ...",
      "requires": { "capability": "stream-host", "when": null },
      "available": true,
      "reason": null
    }
  ]
}
```

Without `--host` it describes this host (its `/etc/hostname`), and `available` /
`reason` say whether each surface is open here. With `--host` the templates are
filled for that host and `available` is `null`: the caller checks that host's own
`requires` (its capability marker and `when` key).

---

### <a name="80_cli_modes_and_telemetry"></a>80.Status and Logs

> Path Reference: `/usr/share/doc/mios/manual.md#80_cli_modes_and_telemetry`

- `systemctl --user status mios-sunshine.service` shows whether the streaming host runs in this session.
- `journalctl --user -u mios-sunshine.service` shows the encoder and the codecs Sunshine found.
- `ls /etc/mios/blade.d/stream-host` shows whether this host holds the streaming capability.
