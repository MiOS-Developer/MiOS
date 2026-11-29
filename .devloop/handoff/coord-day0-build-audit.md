# Day-0 build audit: from a fresh clone of MiOS main to a full image

- Audited tree: `mios-dev/MiOS` main `ac3ccbbdd` (fresh fetch, clean checkout), 2026-11-29.
- Requested by the fleet coordinator ("Local browser handoff", ADR-0029 lease holder) on the operator's behalf.
- Method: read-only trace of the Containerfile, `automation/`, the SSOT `[image]`/`[ai]`/`[build]` sections, `.devcontainer/`, `.github/workflows/`, plus anonymous registry probes and the main-branch CI history. Nothing was built, pulled or changed. Every claim cites a file or a probe; anything not determined is marked.

## 0. Headline findings

1. **No main push has produced a green `mios-ci` run in the last 240 runs (2026-09-29 .. 2026-11-29): 240 of 240 are `failure` or `cancelled`.** The `build` job that bakes and publishes `ghcr.io/mios-developer/mios:latest` is gated `needs: [drift-gate, portal-artifact]` with `needs.drift-gate.result == 'success'` (`.github/workflows/mios-ci.yml` build job), so **the published image cannot have been refreshed from main in that window**. Whatever `mios:latest` holds predates every change since.
2. **Both MiOS packages on GHCR are private.** Probed 2026-11-29 from a cloud session:

   | ref | anonymous manifest | anonymous pull token | manifest with that token |
   |---|---|---|---|
   | `ghcr.io/mios-developer/mios:latest` | 401 | **403** | 403 |
   | `ghcr.io/mios-developer/machine-os:6.2` | 401 | 401 | 403 |
   | `ghcr.io/ublue-os/ucore-hci:stable-nvidia` | 401 | 200 | 200 |
   | `ghcr.io/ublue-os/ucore-hci:stable` | 401 | 200 | 200 |
   | `quay.io/podman/machine-os:6.2` | 200 | n/a | n/a |

   A public package answers the token endpoint with 200 and then serves the manifest; both MiOS packages refuse the token itself. So the devcontainer (`FROM ${MIOS_IMAGE_REF}` = `[image].ref`) and the drift-gate CI container (`image: ghcr.io/mios-developer/machine-os:6.2`) only work where a credential with `packages: read` on the MiOS-Developer organization is injected. CI gets one (`credentials: ${{ secrets.GITHUB_TOKEN }}`, `permissions: packages: read`); a Codespace or a cloud session does not.
3. **GitHub Actions on the MiOS-Developer organization is billing-locked** (since ~05:44Z 2026-11-29, per the Monitor session; every job fails at start). Until the operator clears it, nothing in this plan can be verified by CI.
4. **The core image profile the operator chose on 2026-11-21 is implemented on main but has never been published.** `[profiles.core]` (`floor = true`, `targets = ["cloud"]`, 8 package sections, 18 phases; `usr/share/mios/mios.toml:20859`), `[image].core_ref = "ghcr.io/mios-developer/mios:core"` (`mios.toml:9093`), the `build-core` CI job (`mios-ci.yml`, "The core profile of the SAME pipeline run"), the `mios-gate` profiles closure (`src/mios-rs/mios-gate/src/profiles.rs`), and the cloud preflight that picks `core_ref` when the store is between `core_min_free_gb` and `min_free_gb` (`.devcontainer/cloud-shell/bootstrap.sh:170-205`). `build-core` carries the same gate as `build` (`needs: [drift-gate, portal-artifact]`, both `success`), so with 240 red main runs **`mios:core` has never been pushed**, and a cloud session's preflight will now choose a ref that does not exist in the registry.

