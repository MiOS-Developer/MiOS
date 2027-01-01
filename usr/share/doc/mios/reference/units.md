<!-- AI-hint: Derived reference documentation for systemd unit files shipped with MiOS. -->

# MiOS Systemd Units

This document is derived directly from the systemd unit files in the repository.

<!-- MIOS-GEN:units -->
| Unit | Directory | Description |
|---|---|---|
| `hermes-dashboard.service` | `usr/lib/systemd/system` | MiOS' Hermes-Agent Dashboard (kanban board + chat + skills UI) |
| `hermes-worker-firstboot.service` | `usr/lib/systemd/system` | MiOS Hermes-Worker first-boot config seed |
| `hermes-worker.path` | `usr/lib/systemd/system` | MiOS' watch for the Hermes venv -> (re)start hermes-worker |
| `hermes-worker.service` | `usr/lib/systemd/system` | MiOS' Hermes gateway (native tool loop, port key `hermes`) |
| `k3s-agent.service` | `usr/lib/systemd/system` | Lightweight Kubernetes agent (K3s) |
| `k3s.service` | `usr/lib/systemd/system` | Lightweight Kubernetes (K3s) |
| `llama-rpc-server.service` | `usr/lib/systemd/system` | MiOS' llama.cpp RPC Server (Headless Blade Compute Node) |
| `mios-account-sync.service` | `usr/lib/systemd/system` | MiOS' live PostgreSQL-to-OS user account sync daemon |
| `mios-additionalimagestores-perms.path` | `usr/lib/systemd/system` | MiOS': watch additionalimagestores for perm changes; retrigger chmod |
| `mios-additionalimagestores-perms.service` | `usr/lib/systemd/system` | MiOS': enforce world-readable perms on /usr/lib/containers/storage |
| `mios-adguard-firstboot.service` | `usr/lib/systemd/system` | MiOS' AdGuard Home first-boot config generator |
| `mios-adguard.container` | `usr/share/containers/systemd` | MiOS' AdGuard Home (DNS ad/tracker/malware sinkhole + resolver) |
| `mios-agent-bridge.container` | `usr/share/containers/systemd` | MiOS' agent-harness translation bridge (MCP server) |
| `mios-agent-pipe.service` | `usr/lib/systemd/system` | MiOS' Agent Pipe (router + refine + critic FastAPI; fronts hermes for every gateway) |
| `mios-agent-pipe.socket` | `usr/lib/systemd/system` | MiOS Agent-Pipe Zero-Downtime Socket Activation |
| `mios-agent-share-config.service` | `usr/lib/systemd/system` | MiOS' nonsecret agent-share SSOT projection |
| `mios-agent-share.service` | `usr/lib/systemd/system` | MiOS' read-only inter-agent share (loopback static server behind the tailnet /share/ route) |
| `mios-agents.service` | `usr/lib/systemd/system` | MiOS' A2O agents war room (agent CLIs + tmux war room + mios-a2o) |
| `mios-ai-firstboot.service` | `usr/lib/systemd/system` | MiOS' AI first-boot provisioning (agent venv + llama.cpp GGUFs) |
| `mios-ai-firstboot.timer` | `usr/lib/systemd/system` | MiOS' AI first-boot provisioning retry (until the sentinel is written) |
| `mios-ai.target` | `usr/lib/systemd/system` | MiOS AI Services Target |
| `mios-aios-refresh.service` | `usr/lib/systemd/system` | MiOS' AIOS refresh -- regenerate SSOT-driven role SYSTEMs + discover the A2A fleet |
| `mios-aios-refresh.timer` | `usr/lib/systemd/system` | Periodic MiOS AIOS refresh (SSOT role SYSTEMs + A2A fleet discovery) |
| `mios-appmenu.service` | `usr/lib/systemd/user` | MiOS application menu exporter (GTK org.gtk.Menus + dbusmenu AppMenu registrar) |
| `mios-attest.service` | `usr/lib/systemd/system` | MiOS RFC 9334 RATS Remote TPM 2.0 Quote Verifier and Zero-Touch Cluster Onboarding Daemon |
| `mios-backup-pgvector.service` | `usr/lib/systemd/system` | MiOS PostgreSQL+pgvector Automated zstd Snapshot Service |
| `mios-backup-pgvector.timer` | `usr/lib/systemd/system` | Daily and Pre-Upgrade Automated PostgreSQL+pgvector Backup Timer |
| `mios-backup-remote.service` | `usr/lib/systemd/system` | MiOS Remote Delta Snapshot Backup Synchronization Service |
| `mios-backup-remote.timer` | `usr/lib/systemd/system` | Daily Off-Site Remote Delta Snapshot Backup Timer |
| `mios-boot-diag.service` | `usr/lib/systemd/system` | MiOS' Boot Diagnostic -- prints service status to console |
| `mios-boot-display-report.service` | `usr/lib/systemd/system` | MiOS boot display report (fbcon, framebuffers, DRM order) |
| `mios-bootc-switch.path` | `usr/lib/systemd/system` | MiOS' watch for Forgejo Runner build output -> bootc switch |
| `mios-bootc-switch.service` | `usr/lib/systemd/system` | MiOS' bootc-switch from local build sentinel |
| `mios-bound-images-firstboot.service` | `usr/lib/systemd/system` | First-boot Bound Images Provisioner |
| `mios-bound-images-firstboot.timer` | `usr/lib/systemd/system` | Retry first-boot bound-image provisioning |
| `mios-cdi-detect.service` | `usr/lib/systemd/system` | MiOS' CDI spec detection (WSL vs bare metal vs VM) |
| `mios-ceph-bootstrap.service` | `usr/lib/systemd/system` | MiOS' Ceph Cluster Bootstrap |
| `mios-ceph-snap.service` | `usr/lib/systemd/system` | MiOS CephFS Subvolume Snapshot Service |
| `mios-ceph-snap.timer` | `usr/lib/systemd/system` | Periodic CephFS Subvolume Snapshot Timer |
| `mios-cephfs-quota.service` | `usr/lib/systemd/system` | MiOS CephFS Tenant Dynamic Quota Enforcement Service |
| `mios-cephfs-quota.timer` | `usr/lib/systemd/system` | Periodic CephFS Tenant Dynamic Quota Enforcement Timer |
| `mios-chrony-ptp.service` | `usr/lib/systemd/system` | MiOS Chrony PTP Drop-in Generator |
| `mios-cockpit-link.service` | `usr/lib/systemd/system` | MiOS' Cockpit Link Proxy Service |
| `mios-cockpit-link.socket` | `usr/lib/systemd/system` | MiOS' Cockpit Link Proxy Socket |
| `mios-compositor.service` | `usr/lib/systemd/system` | MiOS priority, processor cores and graphics memory for compositors |
| `mios-compute.target` | `usr/lib/systemd/system` | MiOS' Compute Role |
| `mios-computer-use-server.service` | `usr/lib/systemd/user` | MiOS' computer-use server (dual MCP + A2A + executor for this desktop) |
| `mios-config-watch.service` | `usr/lib/systemd/system` | MiOS': record changes to the settings files |
| `mios-console-theme.service` | `usr/lib/systemd/system` | MiOS SSOT Linux console palette |
| `mios-container-gc.service` | `usr/lib/systemd/system` | MiOS OCI Container Image Storage LRU Garbage Collection |
| `mios-controller.target` | `usr/lib/systemd/system` | MiOS' Controller Role |
| `mios-copy-build-log.service` | `usr/lib/systemd/system` | MiOS' Build Log Copy Service |
| `mios-cpu-isolate.service` | `usr/lib/systemd/system` | MiOS' CPU Core Isolation Engine |
| `mios-cpu-node.container` | `usr/share/containers/systemd` | MiOS' CPU inference node (always-on / gaming-immune last-resort lane) |
| `mios-credential-apply.service` | `usr/lib/systemd/system` | MiOS' operator credential reconciler (mios.html -> Portal, Forge, code-server, ttyd, Open WebUI, Linux login, SSH keys, SSH CA) |
| `mios-credential-apply.timer` | `usr/lib/systemd/system` | MiOS' operator credential reconcile schedule |
| `mios-cron-director.service` | `usr/lib/systemd/system` | MiOS' cron-director (LLM-gated recurring-task scheduler) |
| `mios-daemon.service` | `usr/lib/systemd/system` | MiOS supervised agent, journal and scheduling helper |
| `mios-dashboard-issue.service` | `usr/lib/systemd/system` | MiOS' dashboard -> /etc/issue.d (pre-login banner) |
| `mios-dashboard-issue.timer` | `usr/lib/systemd/system` | MiOS' dashboard /etc/issue.d refresh timer |
| `mios-desktop-session@.service` | `usr/lib/systemd/user` | MiOS desktop without a screen for remote connections (%i) |
| `mios-desktop.target` | `usr/lib/systemd/system` | MiOS' Desktop Role |
| `mios-desktop.target` | `usr/lib/systemd/user` | MiOS graphical user session |
| `mios-diff-accrue.service` | `usr/lib/systemd/system` | MiOS' startup accrual and risk classification of boot-cycle diffs |
| `mios-diff-bake.service` | `usr/lib/systemd/system` | MiOS' autonomous diff-bake and OCI image staging service |
| `mios-diff-snapshot.service` | `usr/lib/systemd/system` | MiOS' pre-shutdown configuration and git diff snapshot hook |
| `mios-displays-setup.service` | `usr/lib/systemd/user` | MiOS first-logon display setup (guided Displays app, once per user) |
| `mios-doc-distill.service` | `usr/lib/systemd/system` | MiOS' daily comment-to-manual distillation |
| `mios-doc-distill.timer` | `usr/lib/systemd/system` | MiOS' daily documentation distillation schedule |
| `mios-edge-vm-tuning.service` | `usr/lib/systemd/system` | MiOS low-memory and zram VM tuning for <= 6.5 GiB guests |
| `mios-embed-backfill.service` | `usr/lib/systemd/system` | MiOS' Embedding Backfill Worker |
| `mios-embed-backfill.timer` | `usr/lib/systemd/system` | MiOS' Embedding Backfill Timer |
| `mios-endpoint.target` | `usr/lib/systemd/system` | MiOS' Endpoint Role |
| `mios-enforcer.container` | `usr/share/containers/systemd` | MiOS' Tetragon eBPF Kernel Enforcement Plane (Standalone Out-of-Process Quarantine) |
| `mios-fhs-sync.service` | `usr/lib/systemd/system` | MiOS' FHS root overlay & host-guest topology runtime sync daemon |
| `mios-finetune-serve.service` | `usr/lib/systemd/system` | MiOS' fine-tune serve (base+adapter refiner backend) |
| `mios-firewall-ports.service` | `usr/lib/systemd/system` | MiOS': open the MiOS service ports in firewalld, tailnet only |
| `mios-firewall.service` | `usr/lib/systemd/system` | MiOS': container isolation by service |
| `mios-firstboot.target` | `usr/lib/systemd/system` | MiOS' first-boot provisioning |
| `mios-flatpak-init.service` | `usr/lib/systemd/system` | MiOS' flatpak override policy (system-wide XDG grants) |
| `mios-flatpak-install.service` | `usr/lib/systemd/system` | MiOS' Flatpak First-Boot Installer |
| `mios-forge-firstboot.service` | `usr/lib/systemd/system` | MiOS' Forge first-boot admin-bootstrap (Forgejo) |
| `mios-forge.container` | `usr/share/containers/systemd` | MiOS' Git forge (Forgejo) |
| `mios-forgejo-runner-firstboot.service` | `usr/lib/systemd/system` | MiOS' Forgejo Runner first-boot registration |
| `mios-forgejo-runner.container` | `usr/share/containers/systemd` | MiOS' Forgejo Runner (self-hosted CI for /=git working tree) |
| `mios-framerate.service` | `usr/lib/systemd/user` | MiOS desktop frame-rate policy (power profile, battery, GameMode -> compositor, glass, wallpaper rates) |
| `mios-freeipa-enroll.service` | `usr/lib/systemd/system` | MiOS' FreeIPA Zero-Touch Enrollment |
| `mios-gamemode-end.service` | `usr/lib/systemd/system` | MiOS GameMode end (remove offload overlay and restore previously healthy paused services) |
| `mios-gamemode-start.service` | `usr/lib/systemd/system` | MiOS GameMode start (quiesce heavy services, drop caches, write verified mesh offload overlay) |
| `mios-gamemode-watch.service` | `usr/lib/systemd/user` | MiOS GameMode watcher (auto-register Steam/gamescope games and refresh game OOM protection) |
| `mios-gdm-remote.service` | `usr/lib/systemd/system` | GNOME Display Manager for GNOME remote login only ([remote.gnome]) |
| `mios-git-root-init.service` | `usr/lib/systemd/system` | MiOS root source: activate verified image Git seed and local Forge remote |
| `mios-gnome-rfkill.service` | `usr/lib/systemd/user` | MiOS Hyprland GNOME Settings radio support |
| `mios-gpu-amd.service` | `usr/lib/systemd/system` | MiOS' AMD GPU container plumbing (ROCm/KFD + DRI) |
| `mios-gpu-detect.service` | `usr/lib/systemd/system` | MiOS' GPU Environment Detection |
| `mios-gpu-intel.service` | `usr/lib/systemd/system` | MiOS' Intel/AMD iGPU Container Plumbing (i915/xe/amdgpu) |
| `mios-gpu-nvidia.service` | `usr/lib/systemd/system` | MiOS' NVIDIA GPU container plumbing |
| `mios-gpu-pv-detect.service` | `usr/lib/systemd/system` | MiOS' Hyper-V GPU-PV Guest Detection |
| `mios-gpu-roles.service` | `usr/lib/systemd/system` | MiOS' graphics card names for the desktop session |
| `mios-gpu-status.service` | `usr/lib/systemd/system` | MiOS' GPU passthrough detection and status |
| `mios-grd-setup.service` | `usr/lib/systemd/system` | MiOS' GNOME Remote Desktop Setup |
| `mios-guacamole.container` | `usr/share/containers/systemd` | MiOS' Apache Guacamole Web |
| `mios-guacd.container` | `usr/share/containers/systemd` | MiOS' Apache Guacamole Daemon |
| `mios-ha-bootstrap.service` | `usr/lib/systemd/system` | MiOS' HA Cluster Bootstrap (Pacemaker/Corosync) |
| `mios-ha-node.target` | `usr/lib/systemd/system` | MiOS' HA Cluster Node Role |
| `mios-hardware-fallback.service` | `usr/lib/systemd/user` | MiOS' Automated Network and Audio Fallback Manager |
| `mios-head-feed.service` | `usr/lib/systemd/user` | MiOS AI workspace head feeder (wake an idle head with goal, agents and next tasks) |
| `mios-headless.target` | `usr/lib/systemd/system` | MiOS' Headless Role |
| `mios-headscale-firstboot.service` | `usr/lib/systemd/system` | MiOS' Headscale mesh VPN coordinator first-boot config generator |
| `mios-headscale.container` | `usr/share/containers/systemd` | MiOS' Headscale Mesh VPN Control Plane Coordinator |
| `mios-heavy-engine.service` | `usr/lib/systemd/system` | MiOS' heavy engine image projection |
| `mios-hermes-browser-worker.service` | `usr/lib/systemd/system` | MiOS' Hermes-Browser-Worker (ChromeDev CDP for the worker) |
| `mios-hermes-browser.service` | `usr/lib/systemd/system` | MiOS' Hermes-Browser (ChromeDev w/ CDP for Hermes-Agent) |
| `mios-hermes-firstboot.service` | `usr/lib/systemd/system` | MiOS' Hermes-Agent first-boot config + key generation |
| `mios-hermes-tail.service` | `usr/lib/systemd/system` | MiOS' Hermes journal tail (in-flight status -> OWUI emitter) |
| `mios-hw-modules-load.service` | `usr/lib/systemd/system` | MiOS': load hardware kernel modules (not WSL) |
| `mios-hybrid.target` | `usr/lib/systemd/system` | MiOS' Hybrid role (desktop + k3s-worker + ceph-osd) |
| `mios-hyperv-enhanced.service` | `usr/lib/systemd/system` | MiOS' Hyper-V Enhanced Session Setup (gnome-remote-desktop) |
| `mios-ibus.service` | `usr/lib/systemd/user` | MiOS input methods (IBus for Hyprland) |
| `mios-ide-ssh.socket` | `usr/lib/systemd/user` | MiOS IDE container over ssh (keys only) |
| `mios-ide-ssh@.service` | `usr/lib/systemd/user` | MiOS IDE container over ssh: one connection |
| `mios-ide-web.socket` | `usr/lib/systemd/system` | MiOS' IDE address behind the MiOS sign-in |
| `mios-inputd-broker.service` | `usr/lib/systemd/system` | MiOS physical controller input broker |
| `mios-inputd.service` | `usr/lib/systemd/user` | MiOS native global input controller bridge |
| `mios-k3s-cluster-config.service` | `usr/lib/systemd/system` | MiOS' K3s cluster role projection ([k3s.cluster]) |
| `mios-k3s-master.target` | `usr/lib/systemd/system` | MiOS' K3s Master Role |
| `mios-k3s-worker.target` | `usr/lib/systemd/system` | MiOS' K3s worker role (agent) |
| `mios-k3s.container` | `usr/share/containers/systemd` | MiOS' K3s Service (Podman-native) |
| `mios-keyring-autounlock.service` | `usr/lib/systemd/user` | MiOS' gnome-keyring auto-unlock with mios.toml password |
| `mios-keys.service` | `usr/lib/systemd/system` | MiOS' trusted USB key watch |
| `mios-kvmfr-load.service` | `usr/lib/systemd/system` | Load kvmfr kernel module (Looking Glass shared memory device) |
| `mios-launcher.service` | `usr/lib/systemd/user` | MiOS' launcher broker (operator-side) |
| `mios-ledger-sync.service` | `usr/lib/systemd/system` | MiOS CephFS Transactional Ledger Replication Service |
| `mios-libexec-perms.path` | `usr/lib/systemd/system` | MiOS': watch /usr/libexec/mios for perm changes; retrigger chmod |
| `mios-libexec-perms.service` | `usr/lib/systemd/system` | MiOS': enforce exec perms (go+rX) on /usr/libexec/mios |
| `mios-libvirtd-setup.service` | `usr/lib/systemd/system` | MiOS' first-boot libvirtd wiring |
| `mios-light-backend.service` | `usr/lib/systemd/system` | MiOS' validated light inference backend projection |
| `mios-llm-distributed.service` | `usr/lib/systemd/system` | MiOS' proof-gated native distributed OpenAI inference |
| `mios-llm-heavy.container` | `usr/share/containers/systemd` | MiOS' heavy lane, llama.cpp on the GPU detected at start (CUDA or Vulkan, local GGUF, OpenAI /v1) |
| `mios-llm-igpu.container` | `usr/share/containers/systemd` | MiOS' iGPU lane, llama.cpp Vulkan in-VM (OpenAI /v1 on loopback) |
| `mios-llm-light.container` | `usr/share/containers/systemd` | MiOS' LLM-Light (llama.cpp multi-model + KV-paging lane, served via the upstream llama-swap proxy, FOSS) |
| `mios-llm-worker@.container` | `usr/share/containers/systemd` | MiOS' swarm worker %i (single-model llama-server, FOSS) |
| `mios-log-archiver.service` | `usr/lib/systemd/system` | MiOS Structured Parquet Log Archiver and Vector Indexer |
| `mios-log-archiver.timer` | `usr/lib/systemd/system` | Hourly MiOS Journal Log Parquet Compaction Timer |
| `mios-log-streamer.service` | `usr/lib/systemd/system` | MiOS Unified Journald Log Aggregation & pgvector Vector Streamer |
| `mios-login-db.container` | `usr/share/containers/systemd` | MiOS' login database, shared by all machines |
| `mios-login-vote.container` | `usr/share/containers/systemd` | MiOS' vote of the login database (etcd), on three machines |
| `mios-luks-enroll.service` | `usr/lib/systemd/system` | Enroll LUKS keys automatically using TPM2 |
| `mios-luks-rotate.service` | `usr/lib/systemd/system` | MiOS LUKS2 Drive Encryption Key Rotation Service |
| `mios-luks-rotate.timer` | `usr/lib/systemd/system` | Monthly Automated LUKS2 Disk Encryption Key Rotation Timer |
| `mios-matugen-render.service` | `usr/lib/systemd/user` | Render the MiOS Linux desktop palette with matugen |
| `mios-mcp-gateway.service` | `usr/lib/systemd/system` | MiOS' MCP gateway behind the Portal's sign-in |
| `mios-mcp.service` | `usr/lib/systemd/system` | MiOS' Agent Context Service (MCP) |
| `mios-mdns-mesh.service` | `usr/lib/systemd/system` | MiOS Zero-Configuration mDNS Peer Discovery & WireGuard Peering Daemon |
| `mios-mesh-lanes.service` | `usr/lib/systemd/system` | MiOS' AI lanes of the other machines |
| `mios-mesh-lanes.timer` | `usr/lib/systemd/system` | Periodic 'MiOS' AI lane discovery |
| `mios-model-router.service` | `usr/lib/systemd/system` | MiOS' model router (OpenAI /v1 lane failover and fan-out, port key `model_router`) |
| `mios-models-firstboot.service` | `usr/lib/systemd/system` | First-boot model provisioner |
| `mios-models-firstboot.timer` | `usr/lib/systemd/system` | Retry first-boot model provisioning |
| `mios-module-signing-cert.service` | `usr/lib/systemd/system` | MiOS kernel module signing certificate |
| `mios-mok-enroll.service` | `usr/lib/systemd/system` | MiOS' first-boot MOK enrollment for Secure Boot UKI trust |
| `mios-node-container.container` | `usr/share/containers/systemd` | MiOS' Distributed Edge Micro-Node Quadlet Service |
| `mios-node.service` | `usr/lib/systemd/system` | MiOS ('My OS') Distributed Edge Micro-Node Runtime Daemon |
| `mios-oci-delta-apply.service` | `usr/lib/systemd/system` | MiOS OCI Delta Apply Service (GAP-5) |
| `mios-offline-upgrade.service` | `usr/lib/systemd/system` | MiOS Offline Atomic OCI Upgrade Service |
| `mios-open-terminal.service` | `usr/lib/systemd/system` | MiOS Open Terminal (operator shell) |
| `mios-open-webui.container` | `usr/share/containers/systemd` | MiOS' Open WebUI |
| `mios-opencode-gateway.service` | `usr/lib/systemd/system` | MiOS' OpenCode /v1 gateway (OpenAI adapter fronting the opencode CLI) |
| `mios-operator-identity.service` | `usr/lib/systemd/system` | MiOS protected host identity projection for operator services |
| `mios-otelcol.container` | `usr/share/containers/systemd` | MiOS' OpenTelemetry Collector and Jaeger Trace Viewer |
| `mios-owner-password-console.service` | `usr/lib/systemd/system` | MiOS' owner password at the console |
| `mios-owner-password.service` | `usr/lib/systemd/system` | MiOS' owner password from the login database |
| `mios-owner-password.timer` | `usr/lib/systemd/system` | MiOS' owner password from the login database schedule |
| `mios-owui-accounts.service` | `usr/lib/systemd/system` | MiOS' Open WebUI accounts from the MiOS accounts |
| `mios-owui-accounts.timer` | `usr/lib/systemd/system` | MiOS' Open WebUI accounts schedule |
| `mios-owui-signin.service` | `usr/lib/systemd/system` | MiOS' sign-in to Open WebUI |
| `mios-passport-provision.service` | `usr/lib/systemd/system` | MiOS' Phase C.3 agent passport provisioning (Ed25519 keypairs) |
| `mios-people.service` | `usr/lib/systemd/system` | MiOS' people from mios.toml into the login database |
| `mios-people.timer` | `usr/lib/systemd/system` | MiOS' people from mios.toml schedule |
| `mios-pgvector-backup.service` | `usr/lib/systemd/system` | MiOS' daily pg_dump backup of the unified agent-plane datastore (pgvector) |
| `mios-pgvector-backup.timer` | `usr/lib/systemd/system` | MiOS' daily pgvector datastore backup schedule |
| `mios-pgvector-copy.service` | `usr/lib/systemd/system` | MiOS' copy of this machine's database dump in the shared login database |
| `mios-pgvector-copy.timer` | `usr/lib/systemd/system` | MiOS' daily copy of this machine's database dump in the shared login database |
| `mios-pgvector-major-upgrade.service` | `usr/lib/systemd/system` | MiOS' pgvector PostgreSQL-major migration guard |
| `mios-pgvector-optimize.service` | `usr/lib/systemd/system` | MiOS pgvector Database Optimization Service |
| `mios-pgvector-optimize.timer` | `usr/lib/systemd/system` | Weekly Automated pgvector Index & Table Maintenance Timer |
| `mios-pgvector.container` | `usr/share/containers/systemd` | MiOS' PostgreSQL + pgvector (unified agent-plane datastore, FOSS) |
| `mios-pip-gravity.service` | `usr/lib/systemd/user` | MiOS PiP gravity (magnetic flank rails, HUD magnetism, springy snap) |
| `mios-piper.container` | `usr/share/containers/systemd` | MiOS' Piper Streaming TTS Engine (piper1-gpl http_server) |
| `mios-placement.service` | `usr/lib/systemd/user` | MiOS float-first window placement (centered floating size, tile on move) |
| `mios-podman-gc.service` | `usr/lib/systemd/system` | MiOS' Podman Garbage Collection |
| `mios-podman-gc.timer` | `usr/lib/systemd/system` | Weekly Podman Cleanup |
| `mios-podman-ps.service` | `usr/lib/systemd/system` | MiOS' rootful podman snapshot for the agent-pipe portal/dashboard |
| `mios-podman-ps.timer` | `usr/lib/systemd/system` | MiOS' refresh the podman container snapshot for the dashboard |
| `mios-policy-arbiter.service` | `usr/lib/systemd/system` | MiOS' out-of-process HITL policy arbiter (WS-9) |
| `mios-portal-home.service` | `usr/lib/systemd/user` | MiOS Portal session at sign-in |
| `mios-portal-person@.service` | `usr/lib/systemd/system` | MiOS' Portal of %i (runs as %i) |
| `mios-portal-person@.socket` | `usr/lib/systemd/system` | MiOS' Portal socket of %i |
| `mios-portal-sessions.service` | `usr/lib/systemd/user` | MiOS session inventory for the Portal home |
| `mios-portal-sessions.timer` | `usr/lib/systemd/user` | MiOS session inventory refresh for the Portal home |
| `mios-power-sampler.service` | `usr/lib/systemd/system` | MiOS coarse CPU package power sampler (RAPL stays root-only) |
| `mios-powerd.service` | `usr/lib/systemd/system` | MiOS' Hardware Power Supply Monitor and Battery-Aware AI Downscaler Daemon |
| `mios-primary-inference-proof.service` | `usr/lib/systemd/system` | MiOS actual native primary inference process proof |
| `mios-primary-inference-proof.timer` | `usr/lib/systemd/system` | Refresh actual primary llama.cpp process proof |
| `mios-pstore.service` | `usr/lib/systemd/system` | MiOS Persistent Kernel Crash Buffer Extractor |
| `mios-pxe-hub.container` | `usr/share/containers/systemd` | MiOS' PXE Boot Hub |
| `mios-radosgw.container` | `usr/share/containers/systemd` | MiOS' Ceph RADOS Gateway (S3 Object Storage) |
| `mios-ras-check.service` | `usr/lib/systemd/system` | MiOS' hardware error check |
| `mios-ras-check.timer` | `usr/lib/systemd/system` | MiOS' hardware error check schedule |
| `mios-rdp-access.service` | `usr/lib/systemd/system` | MiOS RDP sign-in group ([remote.rdp]) |
| `mios-rdp-cert.service` | `usr/lib/systemd/system` | MiOS RDP certificate enrollment and renewal ([remote.rdp].cert_tailnet) |
| `mios-rdp-cert.timer` | `usr/lib/systemd/system` | MiOS RDP certificate renewal schedule |
| `mios-rdp-firewall.service` | `usr/lib/systemd/system` | MiOS RDP firewall: open [ports].rdp and [ports].rdp_gnome on the tailnet zone only ([remote.rdp], [remote.gnome]) |
| `mios-rdp-gnome.service` | `usr/lib/systemd/system` | MiOS GNOME remote login over RDP ([remote.gnome]: GNOME Remote Desktop system daemon + GDM) |
| `mios-rdp-native-failed.service` | `usr/lib/systemd/user` | MiOS native RDP failure (fail closed; no automatic fallback listener) |
| `mios-rdp-native.service` | `usr/lib/systemd/user` | MiOS native RDP server (IronRDP, EGFX AVC420 H.264 via Cisco OpenH264) |
| `mios-rdp-priv.socket` | `usr/lib/systemd/system` | MiOS RDP root helper socket (PAM mios-rdp + group check, TLS key hand-over, xrdp fallback) |
| `mios-rdp-priv@.service` | `usr/lib/systemd/system` | MiOS RDP root helper (one request from the native RDP server) |
| `mios-rdp-usb.socket` | `usr/lib/systemd/system` | MiOS RDP USB helper socket (attach a redirected device to an already-loaded vhci_hcd port) |
| `mios-rdp-usb@.service` | `usr/lib/systemd/system` | MiOS RDP USB helper (holds one vhci port for one redirected device) |
| `mios-rdp-vnc.service` | `usr/lib/systemd/user` | MiOS RDP remote display (per-attach wayvnc + RFB bridge on UNIX sockets, fronted by xrdp) |
| `mios-registry-config.service` | `usr/lib/systemd/system` | MiOS' registry mirror and pull-retry config |
| `mios-registry.service` | `usr/lib/systemd/system` | MiOS Local OCI Distribution Registry (task_454) |
| `mios-role.service` | `usr/lib/systemd/system` | MiOS' System Init & Role Engine |
| `mios-searxng.container` | `usr/share/containers/systemd` | MiOS' SearXNG metasearch (privacy-respecting search proxy) |
| `mios-secret-init.service` | `usr/lib/systemd/system` | MiOS Quadlet Secrets Environment Initialization |
| `mios-security-report.service` | `usr/lib/systemd/system` | MiOS': security report |
| `mios-security-report.timer` | `usr/lib/systemd/system` | MiOS': hourly security report |
| `mios-self-heal.service` | `usr/lib/systemd/system` | MiOS Autonomous Self-Healing Code Remediation Agent |
| `mios-selinux-init.service` | `usr/lib/systemd/system` | MiOS' SELinux Policy Loader |
| `mios-session-resume.service` | `usr/lib/systemd/user` | MiOS desktop resume: what was open opens again where it was ([desktop.resume]) |
| `mios-shared-data@.service` | `usr/lib/systemd/system` | MiOS' shared data of mios-%i |
| `mios-shared-inference-proof.service` | `usr/lib/systemd/system` | MiOS root-signed current shared native inference lease |
| `mios-shared-inference-proof.timer` | `usr/lib/systemd/system` | Refresh the one admitted shared native pool lease |
| `mios-shell-session-gc.service` | `usr/lib/systemd/system` | Reap idle MiOS shell sessions |
| `mios-shell-session-gc.timer` | `usr/lib/systemd/system` | Periodic reap of idle MiOS shell sessions |
| `mios-shell-settings.path` | `usr/lib/systemd/user` | Watch mios.toml for the MiOS desktop shell |
| `mios-shell-settings.service` | `usr/lib/systemd/user` | Write the MiOS desktop shell settings |
| `mios-shell-watchdog.service` | `usr/lib/systemd/user` | MiOS desktop shell watchdog (restart a hung Quickshell) |
| `mios-shell.service` | `usr/lib/systemd/user` | MiOS Quickshell desktop surfaces |
| `mios-sign-in-helper.socket` | `usr/lib/systemd/system` | MiOS' sign-in helper for lock screens and VNC |
| `mios-sign-in-helper@.service` | `usr/lib/systemd/system` | MiOS' sign-in helper (one answer) |
| `mios-sign-in.socket` | `usr/lib/systemd/system` | MiOS' sign-in approvals (root only) |
| `mios-sigpolicy-firstboot.service` | `usr/lib/systemd/system` | First-boot container signature-policy enforcement bootstrap |
| `mios-skills-miner.service` | `usr/lib/systemd/system` | MiOS' Phase C.2 Sequential Pattern Mining over tool_call history |
| `mios-skills-miner.timer` | `usr/lib/systemd/system` | MiOS' Phase C.2 skill-miner cadence (sequential pattern mining) |
| `mios-sriov-init.service` | `usr/lib/systemd/system` | MiOS' Universal SR-IOV Initialization |
| `mios-ssh-ca.service` | `usr/lib/systemd/system` | MiOS' user SSH CA signer (tailnet-only [ssh].user certificates for verified cloud nodes) |
| `mios-ssh-host-cert.service` | `usr/lib/systemd/system` | MiOS' SSH host certificate enrollment and renewal |
| `mios-ssh-host-cert.timer` | `usr/lib/systemd/system` | MiOS' SSH host certificate renewal schedule |
| `mios-ssh-mesh-identity.service` | `usr/lib/systemd/system` | MiOS' mesh SSH identity and Guacamole SSH key provisioning |
| `mios-stateful-backup-forge.service` | `usr/lib/systemd/system` | MiOS off-Blade backup of forge state |
| `mios-stateful-backup-forge.timer` | `usr/lib/systemd/system` | Scheduled off-Blade backup of forge state |
| `mios-stateful-backup-pgvector.service` | `usr/lib/systemd/system` | MiOS off-Blade backup of pgvector state |
| `mios-stateful-backup-pgvector.timer` | `usr/lib/systemd/system` | Scheduled off-Blade backup of pgvector state |
| `mios-status-agents.service` | `usr/lib/systemd/user` | MiOS agent relay observation for the Portal status view |
| `mios-steam-bridge.service` | `usr/lib/systemd/user` | MiOS Steam Notification Bridge |
| `mios-storage-link.service` | `usr/lib/systemd/system` | MiOS' USB storage link check |
| `mios-stream-firewall.service` | `usr/lib/systemd/system` | MiOS streaming firewall: open [streaming.hosts.*] on the tailnet only, where this host holds [streaming].capability |
| `mios-suggestion-refresh.service` | `usr/lib/systemd/system` | MiOS' starter-chip refresh (revolving suggestions) |
| `mios-suggestion-refresh.timer` | `usr/lib/systemd/system` | MiOS' starter-chip refresh cadence |
| `mios-sunshine-login.service` | `usr/lib/systemd/system` | MiOS Sunshine login: claim an unclaimed Sunshine API with the login MiOS generates ([remote.sunshine]) |
| `mios-sunshine-login.timer` | `usr/lib/systemd/system` | MiOS Sunshine login: retry the claim while Sunshine is not answering |
| `mios-swarm-pack-firstboot.service` | `usr/lib/systemd/system` | MiOS' swarm small-model pack arming (gpu_profile=swarm only) |
| `mios-sync-theme.service` | `usr/lib/systemd/system` | MiOS theme bridge -- regenerate /etc/mios/theme from mios.toml [colors] |
| `mios-sys-env-refresh.service` | `usr/lib/systemd/system` | MiOS' refresh the live system/environment cache (sys_env) in pgvector |
| `mios-sys-env-refresh.timer` | `usr/lib/systemd/system` | MiOS' refresh cadence for the sys_env environment cache |
| `mios-tailscale-sync.service` | `usr/lib/systemd/system` | MiOS' Tailscale SSOT sync and exit-node failover |
| `mios-tailscale-sync.timer` | `usr/lib/systemd/system` | MiOS' Tailscale SSOT sync schedule |
| `mios-thermald.service` | `usr/lib/systemd/system` | MiOS Proactive PID Thermal Daemon and Dynamic Power Cap Modulator |
| `mios-tmpfs-spill.service` | `usr/lib/systemd/system` | MiOS Automated tmpfs Spill-to-NVMe Manager |
| `mios-tmpfs-spill.timer` | `usr/lib/systemd/system` | MiOS Periodic Memory Pressure & tmpfs Spillover Monitor Timer |
| `mios-ttyd-bash.service` | `usr/lib/systemd/system` | MiOS' ttyd -- browser pty bridge (Linux bash session) |
| `mios-ttyd-person@.service` | `usr/lib/systemd/system` | MiOS' web terminal of %i (runs as %i) |
| `mios-ttyd-powershell.service` | `usr/lib/systemd/system` | MiOS' ttyd -- browser pty bridge (Windows PowerShell session) |
| `mios-usb-approvals.service` | `usr/lib/systemd/system` | MiOS' USB approvals of the owner's machines |
| `mios-usb-approvals.timer` | `usr/lib/systemd/system` | Periodic 'MiOS' USB approval sync |
| `mios-user-snapshot@.service` | `usr/lib/systemd/system` | Hourly CephFS delta snapshot and mesh replication for user %i |
| `mios-user-snapshot@.timer` | `usr/lib/systemd/system` | Hourly CephFS delta snapshot schedule for user %i |
| `mios-userdb-render.service` | `usr/lib/systemd/system` | MiOS' login database people into systemd-userdb |
| `mios-userdb-render.timer` | `usr/lib/systemd/system` | MiOS' userdb render schedule |
| `mios-verify-root.service` | `usr/lib/systemd/system` | MiOS' Root Filesystem Verification |
| `mios-verify.service` | `usr/lib/systemd/system` | MiOS' Cryptographic Integrity Audit (fs-verity) |
| `mios-vfio-setup.service` | `usr/lib/systemd/system` | MiOS VFIO & Looking Glass B6 IVSHMEM Setup |
| `mios-vnc-firewall.service` | `usr/lib/systemd/system` | MiOS VNC firewall: open [ports].vnc on the tailnet zone only ([remote.vnc]) |
| `mios-vnc-live.service` | `usr/lib/systemd/user` | MiOS VNC into the live screen (wayvnc, PAM over TLS, [remote.vnc].share_live) |
| `mios-vnc.service` | `usr/lib/systemd/user` | MiOS VNC into a MiOS desktop without a screen (wayvnc, PAM over TLS, [remote.vnc]) |
| `mios-vpn-killswitch.service` | `usr/lib/systemd/system` | MiOS Declarative nftables VPN Kill-Switch and Split-Tunnel Guard |
| `mios-wakeword.service` | `usr/lib/systemd/user` | MiOS Three-Stage Acoustic Wake-Word Daemon |
| `mios-wallpaper.service` | `usr/lib/systemd/user` | MiOS shared Windows and Linux living wallpaper |
| `mios-waydroid-init.service` | `usr/lib/systemd/system` | MiOS' Waydroid Android Initialization |
| `mios-webtools-crawl4ai.container` | `usr/share/containers/systemd` | MiOS' web-tools crawl4ai slim engine (Chrome-CDP primary + camoufox fallback) |
| `mios-webtools-firecrawl-api.container` | `usr/share/containers/systemd` | MiOS' web-tools firecrawl API (v1.0.0, self-host no-auth) |
| `mios-webtools-firecrawl-worker.container` | `usr/share/containers/systemd` | MiOS' web-tools firecrawl worker (Bull queue processor) |
| `mios-webtools-firstboot.service` | `usr/lib/systemd/system` | MiOS' web-tools images build-on-demand firstboot service |
| `mios-webtools-redis.container` | `usr/share/containers/systemd` | MiOS' web-tools redis (firecrawl queue + ratelimit store) |
| `mios-whisper.container` | `usr/share/containers/systemd` | MiOS' Whisper Streaming STT Engine (whisper.cpp) |
| `mios-wol-proxy.service` | `usr/lib/systemd/system` | MiOS Signed Proxy Wake-on-LAN Daemon with SecureON Payload |
| `mios-workspace-dispatch.service` | `usr/lib/systemd/user` | MiOS AI Workspace relay delivery and head journal |
| `mios-workspace-peer.service` | `usr/lib/systemd/user` | MiOS workspace peer mail over authenticated SSH |
| `mios-workspace-peer@.service` | `usr/lib/systemd/user` | MiOS workspace peer mail with %i over authenticated SSH |
| `mios-workspace-wake.service` | `usr/lib/systemd/user` | MiOS durable workspace wake subscriber (guarded oneshot tick) |
| `mios-workspace-wake.timer` | `usr/lib/systemd/user` | MiOS durable workspace wake subscriber cadence |
| `mios-wsl-desktop.service` | `usr/lib/systemd/user` | MiOS desktop (Hyprland + Quickshell) headless on the WSL guest's vkms device ([wsl2.kernel]) |
| `mios-wsl-early.service` | `usr/lib/systemd/system` | MiOS' WSL2 pre-sysinit fixups (rshared root + /dev/{net/tun,fuse}) |
| `mios-wsl-env-import.service` | `usr/lib/systemd/user` | MiOS': import WSLg env into systemd user-bus + dbus activation |
| `mios-wsl-firewall-loopback.service` | `usr/lib/systemd/system` | MiOS' WSL: trust the mirrored-mode loopback0 interface in firewalld |
| `mios-wsl-firstboot.service` | `usr/lib/systemd/system` | MiOS' WSL2 First Boot Initialization |
| `mios-wsl-flatpak-export-sync.path` | `usr/lib/systemd/system` | MiOS' Re-fire flatpak->WSL .desktop sync when flatpak installs/uninstalls land |
| `mios-wsl-flatpak-export-sync.service` | `usr/lib/systemd/system` | MiOS' Sync flatpak .desktop + icon exports into /usr/share so WSL Start Menu picks them up |
| `mios-wsl-flatpak-heal.service` | `usr/lib/systemd/user` | MiOS' WSL2g flatpak portal heal -- restart inactive portals |
| `mios-wsl-flatpak-heal.timer` | `usr/lib/systemd/user` | MiOS' WSL2g flatpak portal heal cadence |
| `mios-wsl-graphical-session.service` | `usr/lib/systemd/user` | MiOS': pull in graphical-session.target on WSLg |
| `mios-wsl-init.service` | `usr/lib/systemd/system` | MiOS' WSL2 Runtime Bridge |
| `mios-wsl-interop-priority.service` | `usr/lib/systemd/system` | MiOS': keep WSL interop primary for Windows .exe (disable WINE binfmt shadowing /mnt/c/*.exe) |
| `mios-wsl-keepalive.service` | `usr/lib/systemd/system` | MiOS WSL keep-alive: start this guest at the Windows logon and keep it open ([wsl2].keep_alive) |
| `mios-wsl-kms.service` | `usr/lib/systemd/system` | MiOS WSL KMS: load the vkms build for the running WSL kernel and name its card ([wsl2.kernel]) |
| `mios-wsl-runtime-dir.service` | `usr/lib/systemd/system` | MiOS' WSL2 user-runtime-dir fallback |
| `mios-wsl-theme-bridge.service` | `usr/lib/systemd/user` | MiOS' WSL theme bridge (Windows light/dark -> GNOME color-scheme) |
| `mios-wslg-env.service` | `usr/lib/systemd/user` | Import WSLg display environment into the systemd --user manager |
| `mios-wslg-permissions-fix.service` | `usr/lib/systemd/system` | MiOS': chmod /mnt/wslg/runtime-dir to 0700 so weston accepts it as XDG_RUNTIME_DIR |
| `mios-xdg-userdir-init.service` | `usr/lib/systemd/system` | MiOS XDG User Directories Initialization |
| `miosd.service` | `usr/lib/systemd/system` | MiOS system supervisor (miosd) |
| `var-home.mount` | `usr/lib/systemd/system` | CephFS mount for user home directories |
| `var-lib-containers.mount` | `usr/lib/systemd/system` | CephFS mount for Podman container storage |
| `var-lib-machines.mount` | `usr/lib/systemd/system` | Virtual Machine and Container Storage (Compatibility) |
| `var-lib-nfs-rpc_pipefs.mount` | `usr/lib/systemd/system` | RPC Pipe File System |
| `ventulusd.service` | `usr/lib/systemd/system` | Ventulus Fan Control Daemon |

<!-- derived from tracked unit files (328 unit(s)) -->
<!-- /MIOS-GEN:units -->
