<!-- AI-hint: Chapter 80: Multi-Vendor Hardware Video Encoder Discovery and DMA-BUF Capture Bridge (task_479, task_2712). Details hardware ASIC probing (QuickSync, NVENC, AMF), AV1 > HEVC > AVC codec priority hierarchy, Wayland PipeWire DMA-BUF zero-copy architecture, and Sunshine streaming host containerization. -->

# Chapter 80: Multi-Vendor Hardware Video Encoder Discovery and DMA-BUF Capture Bridge

> Part VIII: Substrate Daemons, Resilient Clustering & Hardware Acceleration of the [MiOS manual](../manual.md).

This chapter documents the architecture, multi-vendor GPU encoder discovery, zero-copy DMA-BUF capture pipeline, and low-latency Sunshine/Moonlight streaming host integration implemented in [`usr/libexec/mios/mios-video-encoder-probe`](file:///usr/libexec/mios/mios-video-encoder-probe) and the Quadlet container [`usr/share/containers/systemd/mios-sunshine.container`](file:///usr/share/containers/systemd/mios-sunshine.container).

```mermaid
flowchart TD
    subgraph Compositor ["Wayland Desktop Compositor"]
        WL["Wayland Compositor (GNOME Mutter / wlroots)"] --> Portal["xdg-desktop-portal-gnome / wlr"]
        Portal --> PW["PipeWire ScreenCast Portal Service"]
    end

    subgraph MemoryBridge ["Zero-Copy DMA-BUF Memory Bridge"]
        PW -->|DMA-BUF FD Export| DMABUF["DMA-BUF Linux Kernel File Descriptors"]
        DMABUF -->|Zero-Copy GPU Buffer Share| VENC["Hardware Video Encoder Pipeline"]
    end

    subgraph HardwareEncoders ["Multi-Vendor Hardware Video ASICs"]
        VENC -->|VA-API / QSV /dev/dri/renderD128| Intel["Intel QuickSync Video (iHD)"]
        VENC -->|NVENC /dev/nvidia0| Nvidia["NVIDIA NVENC (Ada / RTX)"]
        VENC -->|AMF / ROCm /dev/dri/renderD129| AMD["AMD AMF / Video Core Next (VCN)"]
        VENC -.->|CPU Software Fallback| SW["Software Encoder (libx264/libx265)"]
    end

    subgraph CodecPriority ["Codec Hierarchy Negotiation"]
        Intel --> CodecSel{"Codec Priority Engine"}
        Nvidia --> CodecSel
        AMD --> CodecSel
        CodecSel -->|1st Priority| AV1["AV1 (AOMedia Video 1)"]
        CodecSel -->|2nd Priority| HEVC["HEVC (H.265 Main/Main10)"]
        CodecSel -->|3rd Priority| AVC["AVC (H.264 High/Main)"]
    end

    subgraph StreamingHost ["Containerized Low-Latency Streaming"]
        AV1 --> Sunshine["mios-sunshine.container (Sunshine/Moonlight)"]
        HEVC --> Sunshine
        AVC --> Sunshine
        Sunshine -->|RTP/UDP Low-Latency Stream| Client["Moonlight Client (Mobile / Tablet / PC)"]
    end
```

---

### <a name="80_hardware_encoder_discovery"></a>80.Multi-Vendor Hardware Video Encoder Discovery

> Path Reference: `/usr/share/doc/mios/manual.md#80_hardware_encoder_discovery`

MiOS implements automated detection of hardware video encoding capabilities across all major workstation GPU vendors without requiring manual driver or device configuration:

#### 1. Intel QuickSync Video (QSV / VA-API)
- **Device Node Discovery**: Scans `/dev/dri/renderD[0-9]*` and validates the PCI vendor identifier at `/sys/class/drm/renderD*/device/vendor` matching `0x8086`.
- **Driver Transport**: Inspects the VA-API driver (`Intel iHD` driver for Gen Graphics or legacy `i965`).
- **Profile Querying**: Executes `vainfo --display drm --device /dev/dri/renderD*` and parses supported slice-encoding entrypoints (`VAEntrypointEncSlice` and `VAEntrypointEncSliceLP`).
- **Supported Codecs**: Detects `VAProfileAV1Profile0` (AV1), `VAProfileHEVCMain` / `VAProfileHEVCMain10` (HEVC/H.265), and `VAProfileH264High` / `VAProfileH264Main` (AVC/H.264).

#### 2. NVIDIA NVENC
- **Device Node Discovery**: Detects character nodes `/dev/nvidia0`, `/dev/nvidiactl`, or Microsoft DirectX Graphics (`/dev/dxg` in WSL2 environments).
- **GPU Architecture Querying**: Queries `nvidia-smi --query-gpu=name,driver_version,compute_cap` or NVML interfaces.
- **Generation Detection**:
  - *Ada Lovelace & Blackwell* (RTX 40-series, RTX 50-series, L4, L40): Supports dual hardware AV1, HEVC, and AVC encoders.
  - *Ampere, Turing & Pascal* (RTX 30-series, RTX 20-series, GTX 16-series, GTX 10-series): Supports HEVC and AVC encoders.
  - *Kepler & Maxwell*: Baseline AVC encoding.

#### 3. AMD AMF / Video Core Next (VCN)
- **Device Node Discovery**: Scans `/dev/dri/renderD[0-9]*` and verifies PCI vendor identifier `0x1002`.
- **Driver Transport**: Interrogates the Mesa Gallium driver (`radeonsi`) and AMD Advanced Media Framework (AMF) or ROCm acceleration.
- **VCN Encoding Detection**: Parses `vainfo` for `VAEntrypointEncSlice` entries across RDNA2/RDNA3 architectures, identifying VCN 3.0/4.0 encode blocks for AV1, HEVC, and AVC.

---

### <a name="80_codec_priority_hierarchy"></a>80.Codec Priority Hierarchy: AV1 > HEVC > AVC

> Path Reference: `/usr/share/doc/mios/manual.md#80_codec_priority_hierarchy`

Video compression efficiency directly impacts both network bandwidth utilization and frame delivery latency in remote workstation streaming. `mios-video-encoder-probe` enforces a strict resolution hierarchy:

$$\text{AV1} \succ \text{HEVC (H.265)} \succ \text{AVC (H.264)}$$

| Codec | Relative Efficiency | Bitrate Target (4K60) | Minimum GPU Hardware Generation |
| :--- | :--- | :--- | :--- |
| **AV1** | **Baseline (100%)** | 18 - 25 Mbps | Intel Arc (Alchemist+), NVIDIA RTX 40-series+, AMD RX 7000+ (RDNA3+) |
| **HEVC (H.265)** | **+30% Bandwidth** | 25 - 35 Mbps | Intel Skylake+, NVIDIA GTX 960+ / Pascal+, AMD Polaris+ / RDNA1+ |
| **AVC (H.264)** | **+70% Bandwidth** | 45 - 60 Mbps | Universal hardware compatibility on any GPU manufactured after 2012 |

When multiple encoders or codecs are detected, the probe automatically selects the highest available tier to maximize quality and minimize streaming latency.

---

### <a name="80_dmabuf_zero_copy_architecture"></a>80.Wayland PipeWire DMA-BUF Zero-Copy Capture Pipeline

> Path Reference: `/usr/share/doc/mios/manual.md#80_dmabuf_zero_copy_architecture`

Traditional desktop streaming captures frames by copying pixels from GPU VRAM to host system RAM, and then re-uploading them to the hardware encoder. In 4K at 60 FPS, this creates massive memory bus bottlenecks:

$$\text{Throughput} = 3840 \times 2160 \times 4 \text{ bytes} \times 60 \text{ Hz} \approx 1.99 \text{ GB/s}$$

MiOS eliminates this overhead via kernel Direct Memory Access Buffers (DMA-BUF):

1. **Wayland Compositor Frame Surface**: The compositor renders desktop frames directly into GPU VRAM backed by a DRM framebuffer object.
2. **PipeWire ScreenCast Negotiation**: Through the XDG Desktop Portal (`xdg-desktop-portal`), PipeWire requests a ScreenCast session with DMA-BUF modifier negotiation (`SPA_POD_CHOICE`).
3. **File Descriptor Handshake**: Instead of copying pixel memory, PipeWire passes an open DMA-BUF file descriptor (`dma_buf_fd`) over a Unix domain socket.
4. **Hardware ASIC Ingestion**: The Sunshine capture bridge imports the file descriptor directly into the hardware encoder (VA-API / NVENC / AMF).
5. **Zero-Copy Encoding**: Hardware encoding occurs in-place within GPU memory, achieving sub-4ms capture-to-encode latency with 0% CPU memory copy overhead.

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

### <a name="80_cli_modes_and_telemetry"></a>80.CLI Modes, Telemetry & Fallback Governance

> Path Reference: `/usr/share/doc/mios/manual.md#80_cli_modes_and_telemetry`

The probe CLI [`usr/libexec/mios/mios-video-encoder-probe`](file:///usr/libexec/mios/mios-video-encoder-probe) provides three primary subcommands:

1. **`probe [--json]`**:
   Discovers available GPU hardware ASICs and outputs the structured capability matrix.
   ```bash
   mios-video-encoder-probe probe --json
   ```
2. **`configure [--output <path>]`**:
   Generates optimal Sunshine/Moonlight streaming configuration files (`sunshine.conf` or `sunshine.json`), writing to `/var/lib/mios/sunshine/sunshine.json` or `/etc/sunshine/sunshine.conf` with fallback to stdout.
   ```bash
   mios-video-encoder-probe configure --output /etc/sunshine/sunshine.conf
   ```
3. **`status`**:
   Renders human-readable summary of detected hardware ASICs, supported codecs, and active capture pipelines.
   ```bash
   mios-video-encoder-probe status
   ```

#### Software Fallback Governance
In virtualized or GPU-less environments without physical video encoding ASICs (e.g. headless hypervisors, cloud devcontainers), the probe engages software fallback:
- **Encoder**: Reverts to CPU software encoding (`libx264` / `libx265`).
- **Capture Bridge**: Switches from DMA-BUF zero-copy to PipeWire shared-memory (`pipewire-shm`) frame transport.
- **System Stability**: Prevents container crash loops while clearly logging fallback diagnostics in system telemetry.
