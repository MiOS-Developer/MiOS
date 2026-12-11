# Lane R: proposed [rust.categories] owners

Unowned went from 151 to 5, and `max_unowned` went from 128 to 5. Each mapping is based on the script's AI-hint header.

| script | category | reason |
|---|---|---|
| usr/libexec/mios/test_*.py (26 files) | tests | unit tests for the sibling libexec modules |
| usr/lib/mios/test_mios_comments.py | tests | unit test for the mios_comments gate |
| automation/lib/mios_var_closure.py | gate | drift-check 37 var-closure fitness function |
| automation/validate-kargs.py | gate | kargs.d schema validator |
| automation/verify-ps-signatures.ps1 | gate | Authenticode verification gate |
| tools/mios_tracked.py | gate | tracked-file lister for gates |
| tools/pipe-parity-check.py | gate | drift-check helper for surface parity |
| tools/verb-template-check.py | gate | build-time verb template validator |
| tools/verify-images.py | gate | verifies built artifacts against the SSOT format matrix |
| usr/libexec/mios/win/xbox/conform.py | gate | offline spec-conformance gate |
| usr/libexec/mios/win/xbox/spec_coverage.py | gate | spec-coverage gate |
| usr/libexec/mios/win/xbox/spec_items.py | gate | item model shared by the conformance gate and the probe |
| usr/libexec/mios/win/xbox/probe.py | gate | host side of the conformance probe |
| usr/share/mios/windows/xbox/mios-xbox-probe.ps1 | gate | read-only in-guest conformance probe |
| tools/lib/generate-sbom.py | gen | projects mios.toml into an SBOM |
| tools/sync-dotfiles.py | gen (replaces) | retired by ADR-0021 into `mios-gen sync-dotfiles`; moved from scope to replaces= because the script is gone |
| usr/libexec/mios/config/nix_project.py | gen | mios.toml to Nix projection generator |
| usr/libexec/mios/mios-ai-metadata.py | gen | projects AI header metadata into schemas |
| usr/libexec/mios/win/xbox/answer.py | gen | payload and answer-file renderer |
| usr/libexec/mios/win/xbox/render_spec.py | gen | renders the layered SSOT into xbox-spec.json |
| usr/libexec/mios/win/xbox/capture.py | gen | renders capture.json from the spec |
| usr/lib/mios/userenv.sh | resolver | layered TOML to MIOS_* exporter (twin of tools/lib/userenv.sh) |
| usr/lib/mios/paths.sh | resolver | exports the FHS path constants |
| automation/lib/globals.ps1 | resolver | rendered PowerShell globals resolver (Resolve-MiosVersion) |
| usr/lib/mios/mios_credentials.py | resolver | fail-closed layered credential resolution |
| usr/lib/mios/mios_db_config.py | resolver | peer of mios_toml.py that reads from PostgreSQL |
| usr/lib/mios/mios_env.py | resolver | strips empty MIOS_* environment variables |
| usr/libexec/mios/materialize-config-toml.py | resolver | materializes the merged TOML layers |
| usr/libexec/mios/materialize-user-config.py | resolver | materializes the user tier config |
| usr/libexec/mios/seed-db-config.py | resolver | seeds SSOT sections into config_kv |
| usr/libexec/mios/cfg/drift_reconciler.py | resolver | 3-way reconciliation of the vendor, host and runtime layers |
| usr/lib/mios/mios_access.py | resolver | reads the people and their access from PostgreSQL and keeps a signed copy (peer of mios_db_config.py) |
| usr/lib/mios/mios_mcp_federation.py | serve | MCP federation front door |
| usr/libexec/mios/mcp/sandbox.py | serve | MCP server sandboxing |
| usr/lib/mios/mios_oscontrol_client.py | serve | OS-control client contract |
| usr/lib/mios/ipc/varlink_activator.py | serve | service IPC activation |
| usr/libexec/mios/ipc/shm_ring.py | serve | shared-memory IPC ring |
| usr/libexec/mios/telemetry/log_archiver.py | serve | log archival daemon |
| usr/libexec/mios/gpu_arbiter.py | serve | dGPU arbiter state machine |
| usr/libexec/mios/app/snapshot.py | serve | per-app snapshot and rollback manager |
| usr/libexec/mios/containers/native_storage.py | serve | rootless storage configurator (beside storage/*.py) |
| usr/libexec/mios/ui/webrtc_stream.py | serve | remote desktop streamer |
| tools/provision-agent-mtls.py | serve | agent mTLS CA (beside the mios-ssh-ca crate) |
| usr/share/mios/windows/mios-igpu-server.ps1 | serve | persistent inference server on Windows |
| usr/share/mios/windows/mios-oscontrol-server.ps1 | serve | OS-control HTTP listener |
| usr/share/mios/windows/mios-pc-control.ps1 | serve | OS-control GUI execution bridge |
| usr/share/mios/windows/mios-uia-dump.ps1 | serve | OS-control UI Automation tree dump |
| usr/lib/mios/mios_callers.py | serve | kernel-proved local caller check for the MCP servers and agent-pipe |
| tools/vfio-verify.sh | probe | checks VFIO readiness |
| tools/find-ovmf-firmware.sh | probe | discovers OVMF firmware and proves its capabilities |
| tools/get-secureboot-ovmf.sh | probe | locates and checks Secure Boot varstores |
| tools/fix-secureboot-now.sh | probe | Secure Boot diagnostic audit |
| usr/libexec/mios/diag/coredump_sanitizer.py | probe | diagnostics |
| usr/libexec/mios/diag/ebpf_trace.py | probe | eBPF diagnostics tracing |
| automation/lib/agreements-banner.ps1 | install | installer acknowledgment banner |
| tools/fix-ovmf-enrollment.sh | install | provisions the enrolled varstore |
| tools/configure-xbox-cpu.sh | install | applies the VM CPU-pinning configuration |
| tools/rtx4090-vfio-configurator.sh | install | writes the host VFIO modprobe config |
| tools/vm-cpu-pin-manager.sh | install | installs libvirt pinning hooks |
| usr/libexec/mios/vfio/setup-looking-glass.py | install | IVSHMEM and domain profile setup |
| usr/libexec/mios/automation/35-xrdp-enhanced-session.sh | install | installs and configures remote desktop on the host |
| usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1 | install | in-guest provisioning stages |
| usr/share/mios/windows/xbox/mios-gpu-driver.ps1 | install | guest GPU driver install at first boot |
| usr/share/mios/windows/mios-looking-glass-idd.ps1 | install | guest display driver installer |
| usr/share/mios/windows/deploy-mios-hyperv-m.ps1 | install | Hyper-V deployment |
| usr/share/mios/windows/mios-agent-cli-setup.ps1 | install | Windows host client setup |
| usr/share/mios/windows/mios-*-mcp-setup.ps1 | install | MCP client setup (glob avoids writing the vendor name) |
| usr/share/mios/windows/mios-ssh-setup.ps1 | install | SSH service install |
| usr/lib/mios/selinux-rdp.sh | install | registers the GNOME RDP port with its SELinux type (sits beside 35-xrdp-enhanced-session.sh) |
| usr/share/mios/windows/mios-wsl-session-task.ps1 | build | boots the dev distro, sits beside mios-wsl-keepalive.ps1 |
| automation/mios-build-builder.ps1 | build | provisions the builder podman machine |
| tools/compile-dashboard-binary.py | build | binary compilation |
| tools/lib/ci-runtime.sh | build | CI publisher runtime helpers |
| tools/stage-portal.sh | build | stages the verified Portal browser into the image build context |
| tools/mios-upstream-monitor.sh | build | tracks upstream versions for pin bumps |
| tools/sign-powershell.ps1 | build | artifact signing |
| usr/lib/mios/heavy-lock.sh | build | serializes heavy builds |
| usr/libexec/mios/materialize-build-ctx.py | build | materializes the build context |
| usr/libexec/mios/build/liveiso.py | build | live ISO and netboot artifacts |
| usr/libexec/mios/boot/fastboot_mgr.py | build | baked UKI kargs |
| usr/libexec/mios/win/xbox/build.py | build | image build entry point |
| usr/libexec/mios/win/xbox/fetch.py | build | artifact fetch and verification |
| usr/libexec/mios/win/xbox/resolve_latest.py | build | build-time latest-version resolver |
| usr/libexec/mios/win/xbox/worker.py | build | DISM build worker |
| usr/share/mios/windows/build/MiOS-Xbox-Capture.ps1 | build | worker-side layout capture |
| usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1 | build | worker build job |
| usr/share/mios/windows/build/New-MiOSXboxImage.ps1 | build | DISM servicing |
| usr/lib/mios/blade.sh | node | Blade archetype and capability resolution |
| usr/libexec/mios/reconcile-blade.py | node | Blade database reconcile |
| usr/libexec/mios/cluster/raft_coordinator.py | node | cluster consensus coordinator |
| usr/share/mios/windows/mios-tailscale-serve.ps1 | node | mesh VPN serve exposure |
| usr/lib/mios/mios_fleet_peers.py | node | mesh peer eligibility for AI lane discovery |
| usr/share/mios/windows/mios-ai.ps1 | apps | Windows terminal entry |
| usr/share/mios/windows/mios-native-shell.ps1 | apps | Windows terminal shell |
| usr/share/mios/windows/mios-window-foreground.ps1 | apps | launcher window foregrounding |
| usr/libexec/mios/desktop/gpu_terminal.py | apps | terminal client configuration |
| usr/libexec/mios/display/looking_glass.py | apps | display client configuration |
| usr/libexec/mios/display/multimonitor_sync.py | displays | monitor geometry |
| usr/share/mios/windows/Set-MiOSWallpaper.ps1 | wallpaperd | wallpaper URL for the wallpaper service |
| usr/libexec/mios/ui/libei_input.py | input | emulated input injector |
| usr/lib/mios/cli/__init__.py, formatter.py, plugin_loader.py | daemon_meta | meta-CLI engine |
| usr/libexec/mios/plugins/plugin-demo.py | daemon_meta | sample CLI plugin |
| usr/libexec/mios/mios_window_region.py | pip_gravity (new) | window-snap region geometry, used by mios-window |
| usr/lib/mios/ai/** (13 files) | ai-plane | inference-engine Python, part of the AI plane |
| usr/lib/mios/crawl4ai/mios-crawl4ai-service.py | ai-plane | backend that turns pages into LLM-ready markdown |
| usr/lib/mios/mios_translate.py | ai-plane | loop and Responses event translation |
| usr/libexec/mios/mios-codemode-api.py | ai-plane | in-sandbox Python tool API imported by model code |
| usr/libexec/mios/prompt/pruning.py | ai-plane | prompt compression |
| usr/libexec/mios/rag/memory-compact.py | ai-plane | memory compaction |
| usr/libexec/mios/graph/traversal.py | ai-plane | knowledge graph for retrieval |
| automation/cicd/02-distill-agent-weights.py | ai-plane | agent weight distillation |

## Left unowned (5)

| script | reason |
|---|---|
| tools/fix-token-input.ps1 | one-shot migration of a bootstrap-owned file that is not in this repo; candidate for deletion |
| tools/journal-sync.py | one-shot migration of legacy memory logs |
| tools/lib/path-refactor.py | one-shot source refactor |
| tools/lib/quote-mios.py | one-shot source refactor |
| usr/lib/mios/log.sh | shared bash logging template; dissolves into each binary rather than porting to one |
