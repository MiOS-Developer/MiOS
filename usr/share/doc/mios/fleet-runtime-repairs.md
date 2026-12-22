<!-- AI-hint: Source integration receipt for verified Blade runtime repairs and the fleet image build, with explicit deployment limits. -->
<!-- AI-related: usr/share/mios/mios.toml, usr/share/mios/hyprland/patches/hyprglass-mios-glass.patch, usr/share/mios/webtools/firecrawl.Containerfile -->

# Fleet runtime repair receipt

This source lane consolidates the Blade repairs into image-owned configuration and existing build paths. Base revision: 5728d29a46a32030ca3ee12547703cd5593f7c22. The branch contains source and regression checks; it does not publish or deploy an image.

## Source ownership

| Component | Canonical source / bake owner | Result |
|---|---|---|
| Wallpaper | [build.native], [packages.hyprland], tools/native/mios-wallpaperd/src/main.rs; automation/55-native-build.sh | Build wallpaperd on Linux and Windows, install layer-shell-qt, prevent the layer-shell host from launching a desktop portal. |
| Window glass | hyprglass-mios-glass.patch; mios-gen build-hyprglass | Separate outer backdrop capture from transformed pane composition; preserve target-space damage and framebuffer state; expose committed optical presets for read-only verification. Preserve authored optical strengths. |
| Glass compatibility | Same patch, including CornerRadiiCompat.hpp | Apply to current upstream HEAD and retain per-corner radii on newer SDKs, with the shipped uniform-radius SDK supported. Restore caller-backdrop UV mapping and render-context guards; retain the tab silhouette's own clipping. |
| Window animation / app menu | usr/share/mios/hyprland/plugins/mios-wobbly/{main.cpp,lamp.cpp,Makefile} and mios-appmenu/{main.cpp,Makefile} | Recover reviewed local-cache changes for the actual window/backend, render-context, transformer-buffer and IPC APIs. Retain animation behavior and validation tests. |
| Agent-pipe activation | usr/lib/mios/agent-pipe/server.py, [units."mios-agent-pipe.*"]; mios-unit-gen | Validate/adopt inherited systemd listeners without changing request authentication. Socket survives pipe restarts and uses the service's existing UDS path. Vendor TCP remains loopback; Unix mode stays 0660 and ownership matches mios-ai. |
| LUKS enrollment | usr/libexec/mios/mios-luks-enroll | Strict layered settings; separate recovery and TPM operations; correct PCR separators; idempotent token inspection; terminal-only secret handling. No keyslot or crypttab operation in source checks. |
| Coderun lifecycle | mios-coderun-{session,broker,codemode}, user Quadlet, [paths], automation/38-selinux.sh, seccomp profile | Per-account workspace/snapshot paths; per-instance runtime volume overrides from merged settings; supervised broker; exec-init startup proof; fail on stop errors; local snapshot identity. |
| Coderun isolation | Same sources | Default rootless namespace maps container UID 0 to the invoking host user. Remove incorrect keep-id mapping; retain read-only root, network denial, capability drop, no-new-privileges and Landlock. Add only signalfd4 for init. Dedicated SELinux socket type grants no general connection to unconfined host sockets. |
| Firecrawl | usr/share/mios/webtools/firecrawl.Containerfile, API/worker [containers]; mios-gen pod-quadlets | Clear only the audited Koffi executable-stack bit during build; fail on unknown artifacts. Run actual Node entrypoints; test native calls/callbacks in the final image stage. |
| Service status | [recipes.service-status] | Separate the semicolon token so both status commands receive the exact unit; inactive status and injection-shaped literal arguments are tested. |

The service unit was regenerated from SSOT. Its previous committed projection had drifted: it used Wants=pgvector and a broad bind-host environment variable, while SSOT already required pgvector and omitted that bind override. Merge other owned unit settings into SSOT and regenerate the combined service. The Blade's explicit host listener override is absent from vendor source.

## Provenance

Historical repair bundle: /home/user/.cache/mios-blade-repair-handoff.tar.gz, SHA-256 08ecceb0df9b3164a7bbf33bf850feecc13eb3216ff179a2096ffbd1520fa84f. Its manifest holds earlier deployed hashes, source diffs, scrape proof, rootless UID mapping and optical screenshots.

The current glass patch applies after hyprglass-fade-gamma.patch to upstream commit 5800533c964d9ad0c54f2111ecd9f859cfc6321c, the default-branch HEAD checked during integration. The latest-only policy remains unchanged: no revision pin was added. Patch SHA-256: 7f39be1d2fc4df4db718245c31fdd0dfd277624e475dd4c18aaf2a9872706812.

Recovered plugin migrations and wallpaper portal setting came from the reviewed dirty checkout /mnt/c/Users/user/AppData/Local/MiOS/repo. Cache content was compared with main. Appmenu/wobbly compile against the exact Blade SDK used for glass.

Build limits: CPUQuota=200%, MemoryMax=2G, sequential make -j1, GCC 16.2.1, exact cached Blade compositor/Lua/hyprutils headers. Header archive SHA-256: 254e52f68455116fd27c4951935afd7b1ce88fe1137f85135deeac0b637e18a2.

| Local artifact | SHA-256 |
|---|---|
| /home/user/.cache/mios-fleet-glass-current/hyprglass.so | fa57b5abec4b436ed627831cf63d5a835513ee93e72a012bd1628e24bedc3baa |
| /home/user/.cache/mios-fleet-desktop-build/mios-appmenu/mios-appmenu.so | 1360b12b63740714d86d54aafe7e32043bb95663b8019601e394c4f511092703 |
| /home/user/.cache/mios-fleet-desktop-build/mios-wobbly/mios-wobbly.so | 727c1e4d8c68e07b7f3fac5386e359ea3b3f188ae3ac6dff654a75197f14c66e |

Koffi 2.9.0 original x86_64 binary SHA-256: 4730b4b7f07e0cc55105e7caa7d35f667da895cb12a47ff5434321b409327b39. Prepared: fb36dd973735edc2259c2ea44f865facf3382904d7230675aa0b914d19c76696. Only byte 516 changes from 7 to 6 (GNU_STACK flags). The arm64 binary of the same package, SHA-256 e903ede9b2e0c555183708a73cfc5e8b0279227daa6af138a604b962aa2b2031, already has GNU_STACK flags 6 and is checked, not changed. Fetched npm package SHA-256: 4c8aa219b93a7594d9b6aa48dcd767f5035bb6f0b048331ebefe3fb6bff48869. Final-stage FFI checks exercise strlen and a registered qsort callback using the [Koffi callback API](https://koffi.dev/callbacks).

## Checks

Checks operate on local source, temporary fixtures or local artifacts.

- Socket activation: 2 tests, including real inherited TCP/Unix HTTP, peer credentials and 13 descriptor/environment cases.
- LUKS: 14 mocked/read-only cases; no enrollment or block-device writes.
- Coderun: 11 tests, including native Quadlet generation, service/operator homes, custom paths, active-session path conflicts, startup/stop failures, snapshots and four SELinux context cases.
- Runtime/SSOT: 9 tests, including ELF parser negative controls, exact repair/idempotence, real recipe compilation with inactive/injection-shaped arguments and shared Code Mode paths.
- Glass: 7 passing source/built-artifact checks; 3 explicitly skipped checks require hyprbars and a nested compositor. All 21 GLSL checks passed, including all 16 optical feature combinations. Current shader source is byte-identical to the validated shader source.
- Appmenu validation and wobble model tests passed; lamp mesh tests passed 195/195.
- Native target catalogs include wallpaperd for Linux and Windows.
- Dedicated broker SELinux policy compiles. Focused Python parsing/pyflakes, shell syntax/ShellCheck error checks and whitespace checks pass.
- Both canonical glass patches apply cleanly to the checked upstream HEAD.

Regressions were scaffolded through python-test and are discovered by [ci.globs.agent-pipe]. This receipt was scaffolded through markdown-doc. Logs: /home/user/.cache/mios-fleet-runtime-verification and /home/user/.cache/mios-fleet-desktop-build.

## Required release verification

The earlier Blade installation has actual drag, full-optics, socket HTTP, Firecrawl fixture-scrape and coderun isolation evidence in the historical bundle. This integration introduces newer upstream glass and recovered animation/appmenu sources: local builds are not a live deployment receipt.

The integration owner must build the complete image and retain source/artifact digests. After the operator returns the Blade console, verify new plugins in an isolated compositor first: drag geometry, committed optics, chrome, dock, app menu and animations. Then perform the coordinated reversible live reload and capture evidence. No console capture or interaction occurred during disk enrollment.

The full Firecrawl image must pass its final-stage FFI gate and actual health/scrape fixture after deployment. Verify image-owned coderun start/execute/stop for service account and operator, including UID mapping and negative isolation probes. This lane did not rebuild wallpaper Rust or the full OS image. LUKS console enrollment and fleet deployment completion remain with the integration owner.

### Hardware-aware Sunshine follow-up

The shared user unit retains /dev/dri and /dev/uinput. The existing
mios-gpu-passthrough helper supplements them from
services.sunshine.cdi_vendors only when the selected live CDI specification
contains the requested device and valid character nodes, driver mounts and
hooks. It preserves foreign drop-ins and clears only its managed stale CDI.
The official NVIDIA refresh invokes the Sunshine-only reconciliation after
generating its specification. Active user managers reload definitions; no
desktop or container is restarted.

Validation: 13 isolated regression methods, Bash syntax, ShellCheck error
checks, and real Podman Quadlet generator device merging for both generic and
NVIDIA cases. These are source/projection checks; cross-host NVENC/VAAPI encode
acceptance and the complete image build remain pending.

Deployment review: PS5 is mutable Fedora 44 with custom linux-ps5-7.3.3-1,
ext4 root and no bootc. Preserve its boot files, kernel/modules, PS5 firmware,
ps5-* units/helpers, all host/user configuration and /var/home data.
mios-deploy only performs bootc operations; the atomic-switch automation is a
stub. automation/install-fhs.sh copies the source FHS overlay without an
owned-file transaction or userspace dependency reconciliation. Neither is an
approved complete-image upgrade path for that existing host. A safe mutable
release application must stage the image, check Fedora userspace ABI/package
compatibility, produce an explicit owned-file/package plan and backups, and
apply the host-specific SSOT projection without replacing PS5 hardware state.

### PS5 visual reference and acceptance boundaries (2026-11-26)

The operator prefers the PS5's shapes and highlights. Preserve that appearance,
then repair its drag artifact. The read-only reference snapshot is
/home/user/.cache/mios-fleet-appearance-reference/ps5-glass-reference.tar,
SHA256 fc589794c79d6a02a036d968f6120c6e07b63602dd20862e4c22e51de051d3f3.
Its theme snapshot is ps5-theme-reference.tar,
SHA256 15c365df914b8bb6d2b60d9f8468f0c9b293a65d504536611a01586719544f73.

The complete optical GLSL extracted from the installed PS5 plugin
(10de9048df69920e41b75e96adc65e10654c45ef19602b3a1a566012a9f4ab51)
matches the canonical candidate
(fa57b5abec4b436ed627831cf63d5a835513ee93e72a012bd1628e24bedc3baa)
after removing comments and whitespace: normalized SHA256
4757c33d661ca47e7529fb0d39768d77f0b29fea16bc9c1eef42ee1ec8307372.
The sole textual difference is an explanatory comment. The old B550 live
plugin e0958e0b omits two shapeMode guards: normal window masking and the normal
outline discard then clip the control tab's shoulder/tail. The canonical
candidate retains the exact PS5 guards and optical math while incorporating
the drag geometry repair. Source and compiled-artifact tests catch both
regressions; PS5 and the candidate pass, and the B550 artifact fails the
negative control. Never substitute the PS5 plugin binary across compositor ABIs.

| Surface or behavior | Observed comparison | Acceptance still required |
| --- | --- | --- |
| Optical shader and authored preset | Candidate optical GLSL equals PS5; both hosts declare identical MiOS preset values | Same fixture/backdrop visual comparison of window, tab and buttons |
| Window and layer glass | Both hosts report active and shaders ready; edge pass 1, width 8, fade gamma 6, opaque skip false | Verify new candidate in isolated compositor, then actual desktop |
| Drag geometry | B550 repaired live geometry previously captured; PS5 user reports offset artifact | Candidate drag captures on both hardware/ABI builds, preserving PS5 shape |
| Popups and subsurfaces | Both captured hosts had these disabled. Canonical SSOT now enables glassed-layer popups and client-requested subsurfaces, inheriting the MiOS preset | Verify shell menus/tooltips and an actual client subsurface request after deployment. Enabling the protocol does not convert ordinary app widgets into requesting surfaces |
| Plugin inventory | PS5 six loaded; B550 seven; PS5 Lua binds the lazy Hypr3D toggle | Exercise Hypr3D activation and compatible build; absence from loaded list alone is not proof it is missing |
| GTK 3/4 | Same projected settings and CSS (9584eac660f900e3df83734231683a6d22098a70f10363b4c0f782c10d82527c) | Actual GTK3, GTK4/libadwaita and Flatpak rendering, including client decorations |
| Qt | Both Qt6 6.11.2 and Fusion qt6ct profile; PS5 compositor environment instead forces adwaita-dark | Prove per-app Qt5/Qt6 plugin selection, palette and QSS with no conflicting overrides |
| Quickshell | PS5 0.3.2; B550 older 0.2.1 git package; source differences only EdgeReveal, Notifications and Search | Same current compatible runtime and dock/topbar behavior on both hosts |
| Browser and app coverage | No PS5 application windows existed at read-only capture | Portal chrome, native/RPM/Flatpak apps, dialogs, menus, XWayland, fullscreen and remote surfaces |

PS5 uses GTK4 4.22.5/libadwaita 1.9.4; B550 uses GTK4 4.24.1/libadwaita 1.10.0.
These version observations are not a claim of latest available packages.
No host was mutated or restarted for this comparison, and no B550 console
capture was taken during the operator's secret-entry hold.
