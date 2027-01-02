<!-- AI-hint: Qualification and deployment gates for the private game library, native emulation, and Android apps. -->
<!-- AI-related: /usr/share/mios/mios.toml, /usr/libexec/mios/mios-game-catalogue, /usr/libexec/mios/ps5/retroarch_vault.py, tools/native/mios-gen/src/k3s.rs -->
# Gaming rollout and acceptance

## Ownership and service placement

The integration owner edits the layered configuration, generates the projections and runs release checks. Keep personal content, machine-specific credentials and firmware receipts outside source and images. Native RetroArch is the first launch target. Local desktop, authenticated localhost and remote Portal requests must resolve the same account, stable title ID, disc, installed core and existing session. A second request attaches to a running session when authorized. Never execute metadata or relay arbitrary host paths.

Declare one rootless RomM service. Admit only an eligible host with a verified Vault mount, dedicated database, durable assets, private secrets, private authenticated mesh endpoint and exclusive authority. Stop admission on lease loss. Require confirmed fencing of the old writer before failover and verify database recovery before publishing the endpoint. Keep clients on a single authority. Respect the existing generation and synchronization workflow. Do not also emit an independent cluster writer.

The generator's verify-digest path currently blocks live use. The owner must verify the selected upstream index, platform child, authenticated workflow identity and release provenance. Verify dependencies and compare the running image identity before admission. Preserve rejection tests for a wrong signer, tag, digest, platform, unverified dependency or concurrent writer. A digest string or a flag alone is insufficient.

## Private RomM service on one host

Use this host-tier MiOS fragment only on the verified catalogue authority. Its host selector uses the Tailscale machine name. The existing Quadlet separately checks the local machine name, the Vault mount and the fence. Leave the application and database in place. This change adds a private HTTPS route to the existing listener. It provides no replication or automatic failover.

```toml
# MiOS host layer for the existing single RomM authority.
# Keep the node route independent and do not add a second application or database.
[ports]
romm = 19081

[tailscale.serve.routes.romm]
enabled = false
proto = "https"
upstream = "romm"
path = "/"
require_auth = true
auth_probe_paths = ["/api/roms", "/api/platforms", "/api/collections", "/api/firmware", "/api/users"]

[tailscale.services.romm]
enabled = true
routes = ["romm"]
data = "pinned"
hosts = ["host:mios-b550"]
```

Before activation, confirm service capacity, the exact `svc:romm` definition for TCP 443, the existing grants for the intended clients and a single approved host. The ten existing definitions occupy the current vendor allowance. Preserve all ten until the owner confirms capacity and updates the catalogue checks. Do not apply the full generated policy, which also proposes shared tag grants and auto-approvals. Never add an open route, a Funnel or a second publisher through the cluster operator.

Check that the loopback listener belongs to the verified application, the Vault UUID matches the authority receipt and anonymous library access returns 401. The web app shell and the heartbeat are public within the private endpoint and cannot establish library authentication. Validate the service with the MiOS renderer before activating it through the host layer. Service health gates must reject an open API and drain a failed upstream. A conflicting handler must remain untouched.

Check the service DNS answer against the assigned TailVIP. Validate HTTPS for the actual service hostname, a 200 response at the root and heartbeat, a 401 for anonymous library requests and the expected authenticated catalogue on each authorized client. Preserve the existing private fallback during qualification. When withdrawing the name, drain only the named service, retain the existing database and keep the writer fenced before moving it.

## Storage contract

* Project the existing library's roms subtree read-only at /romm/library/roms and separately project approved private bios data at /romm/library/bios. Use roms/{platform}/{format}/{game}/{original} and bios/{platform}. Do not publish firmware in the media share.
* Use a dedicated encrypted, signed, read-only mount restricted to the existing device identity. Check source, mount, flags and a sample digest on each client. A ROM-only mount needs an explicit root-is-library mode in the catalogue resolver. Its current roms field expects a child directory. Do not widen the export to satisfy it.
* Emit a per-platform playlist against a verified target root. Native Windows may see a WSL UNC path. The current Windows projection requires a mapped drive. Reject arbitrary network paths and add a trusted per-host UNC mapping or verify a persistent drive before emission. Preserve exact filename case and supported punctuation through both validators.
* Store variants under a verified title and disc. Prefer an independently verified direct format for a compatible core. Retain archives as distinct catalogue media without implicit extraction. Matching name and length do not prove byte equality. Preserve relative CUE tracks, separate disc selection and stable identity. The current one-path-per-disc check requires an upstream variant selector before launch.
* Store approved assets on the Vault with source attribution and exact filename associations. Restrict metadata exports to media and supported gamelist or Pegasus fields. Count matched and missing front, back, spine, medium, screenshot, title screen and manual assets separately. Preserve ROM immutability.
* Keep firmware manifests private. Verify each item's license or personal dump provenance, expected name, region, size and hash, then check the account's effective system_directory. Refuse aliases, overwrites and unknown binaries. Give each account separate saves, states and memory cards. Use a single selected compatible PS2 dump under pcsx2/bios and keep legacy pcsx2/memcards private if enabled.

## Native targets

The Linux [packages.gaming] list contains the frontend. The owner should project the approved, architecture-specific Fedora packages alongside it. On both tested x86_64 Linux installations the package set comprises libretro-beetle-ngp, libretro-beetle-pce-fast, libretro-beetle-vb, libretro-beetle-wswan, libretro-bsnes-mercury, libretro-desmume2015, libretro-gambatte, libretro-gw, libretro-handy, libretro-mgba, libretro-nestopia, libretro-pcsx-rearmed, libretro-prosystem and libretro-stella2014. Preserve the existing signed RPM path and per-user configuration. Gate each update on package signature, ABI, dependencies, licensing and a rollback receipt.

MiOS-Xbox provisioning currently hydrates Store applications. A native machine installer needs a separate reviewed package projection and installer digest. Verify every Windows DLL with a suitable trusted upstream signature or an independently approved digest. Check PE architecture, libretro API, dependencies, reported version and the actual installed path. A core listing, archive CRC or installer checksum alone cannot authenticate an independently downloaded DLL. Never use a Linux core path on Windows.

| Platform | Core or candidate | Firmware and format gate | Upstream netplay |
|---|---|---|---|
| PS1 | PCSX ReARMed | CUE with BIN, CHD, ISO, PBP or M3U. Region-matched retail BIOS preferred, HLE available | Yes |
| PS2 | LRPS2 | Compatible x86_64 and graphics, personal BIOS dump and direct ISO or CHD | No |
| NES and FDS | Nestopia | NES works without firmware. FDS needs disksys.rom | Yes |
| SNES | bsnes Mercury Performance | Check cartridge-specific firmware. Hold unverified SGB boot files | Yes for supported modes |
| GB, GBC and GBA | Gambatte or mGBA as applicable | Optional platform BIOS | No |
| Nintendo DS | DeSmuME 2015 | NDS, matching firmware options | Shared state only |
| Game and Watch | GW | MGW | No |
| Lynx | Handy | Require lynxboot.img pending resolution of profile discrepancy | Shared state only |
| Neo Geo Pocket, WonderSwan, Virtual Boy | Beetle NeoPop, Cygne, VB | Check corresponding content and controller mappings | Shared state only |
| PC Engine | Beetle PCE Fast | CD mode requires syscard3.pce | Yes |
| Atari 2600 and 7800 | Stella 2014 and ProSystem | A26 or A78 respectively. Optional 7800 BIOS | 2600 only |

Treat additional runtimes as candidates. Check the package policy before any standalone fallback. Qualify PCSX2 for PS2, Dolphin for GameCube or Wii, PPSSPP for PSP and xemu for original Xbox individually. Standalone multiplayer and handheld link protocols require their own tests. Never infer support from console family, store presence or a browser player.

## Multiplayer evidence and limits

For each pair verify frontend, core, firmware, options, content hash and controller roles. Disable public announcements, automatic port mapping and public relays. Prove the listener boundary before connecting. Keep user saves independent and verify listener teardown.

A bounded Linux-to-Linux Nestopia diagnostic used matching RetroArch 1.22.0 builds, an original two-controller test image and separate scratch profiles. The host had loopback only in its network namespace. A private socket and loopback SSH forwarding carried the connection over the authorized mesh. The host accepted player two, both sides logged matching content CRC and the client ran for seven seconds without logged desynchronization. The session closed. Repeat with authorized playable content and physical input for each supported target. This does not qualify Windows, every core or a persistent multiplayer endpoint.

## Android apps

The Android Portal client is a remote interface. Use [packages.android] and the existing Waydroid initialization path only on eligible Linux hosts. Check binder, memory sharing, Wayland, GPU access, approved images and account isolation. Respect the WSL exclusion. Native Windows needs its own approved runtime, virtual acceleration and x86_64 image. Verify APK publisher signature, ABI, API level, controller support, restart persistence and per-user storage. Keep debugging local. Treat multiplayer as application-specific.

## Primary references

[Libretro cores](https://docs.libretro.com/guides/core-list/), [licenses](https://docs.libretro.com/development/licenses/), [playlists](https://docs.libretro.com/guides/roms-playlists-thumbnails/), [netplay](https://docs.libretro.com/guides/netplay-faq/), [PCSX ReARMed](https://docs.libretro.com/library/pcsx_rearmed/), [LRPS2](https://docs.libretro.com/library/lrps2/), [Nestopia](https://docs.libretro.com/library/nestopia/), [Waydroid](https://docs.waydro.id/debugging/getting-essential-information), [Android emulator acceleration](https://developer.android.com/studio/run/emulator-acceleration).
