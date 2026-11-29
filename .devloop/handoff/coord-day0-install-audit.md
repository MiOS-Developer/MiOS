# Day-0 install audit: four routes onto a brand-new machine

Scope: MiOS `ac3ccbbdd` and mios-bootstrap `bf7b1ba`, read only. This is an audit and a
plan: no code is changed here. `M/` is MiOS and `B/` is mios-bootstrap. `T` is
`M/usr/share/mios/mios.toml`. Three files are byte-identical in both repos:
`installation/mios-install.sh`, `Get-MiOS.ps1` and `build-mios.ps1`. Secrets are named by key
only. [spec] marks a claim inferred from upstream behaviour and not run here.

Verified by re-reading the source: the default image refs, the cargo prereq gate, composefs
`verity`, the `discard=async` karg, the luks-enroll unit conditions, the CI secret mounts plus
the `11-user.sh` hash fallback, Windows B1 and B2, and the cloud route. Live registry checks
(2026-11-29): `ghcr.io/mios-developer/mios` and `ghcr.io/mios-developer/machine-os` return
DENIED to anonymous pulls. `ghcr.io/mios-dev/mios:latest` is public, built 2026-08-21 from
`eb7f222` (v0.3.0). `ghcr.io/mios-dev/mios-node:latest` returns 403.

## 0. Cross-cutting findings (fix these first)

| # | Finding | Evidence | Effect |
|---|---|---|---|
| X1 | **Published images carry the vendor default login password.** CI mounts only `mios_github_token`, not `mios_user_password_hash`. `11-user.sh` calls `mios-credential hash`, which falls back to sha512 of `[identity].default_password`. The account is expired (`chage -d 0`), so a password change is forced, but that default opens the first login. | `M/.github/workflows/mios-ci.yml:387,597,778,925`; `M/automation/11-user.sh:112`; `M/usr/lib/mios/mios_credentials.py` `password_hash()` | Every published image has a known first-login password. |
| X2 | **Two image namespaces.** The SSOT `[image].ref` is `ghcr.io/mios-developer/mios:latest` (DENIED anonymously). The bootstrap layer, the profiles and the installer defaults still name `ghcr.io/mios-dev/mios:latest` (public, but the Aug-21 image), and they outrank the vendor ref. | `T:9087`; `B/mios.toml:563,569,574`; `B/installation/mios-install.sh:124,320`; `M/usr/share/mios/profile.toml:52`; `B/etc/mios/profile.toml:91` | A bootstrap install switches to a three-month-old image. Pointing it at the new ref gets a 403. |
| X3 | **No bootc registry auth outside GCE.** `podman login` writes podman's auth file; bootc reads `/etc/ostree/auth.json` (or `/run/ostree/auth.json`) [spec, from bootc docs]. Only the GCE path writes `/etc/ostree/auth.json`, and `88-finalize.sh` removes container auth files from the image. Windows `Invoke-GhcrLogin` is never called. | `B/installation/mios-install.sh:1642-1645`; `T:9259`; `M/automation/88-finalize.sh:21-23`; `B/build-mios.ps1:3809` | A private image can't be installed or upgraded from bare metal or the bootstrap. |
| X4 | **Old-org refs at firstboot.** `mios-micro` and `mios-node` are pulled from `ghcr.io/mios-dev`, and `mios-node` returns 403. `policy.json` requires a MiOS cosign signature for both namespaces. | `M/usr/lib/mios/bake/plan.d/firstboot.list:1-2`; `M/usr/share/containers/systemd/mios-node.container:16`; `M/usr/lib/containers/policy.json:9,21` | The firstboot pre-stage logs a WARN, and `mios-node` never runs. |
| X5 | **Signed-image policy vs publishing.** `policy.json` requires `sigstoreSigned` with `mios-cosign.pub`; the docs describe keyless cosign. | `M/usr/lib/containers/policy.json`; `M/usr/share/doc/mios/guides/deploy.md:113-119` | [spec] `bootc upgrade` refuses the image if it isn't signed with the shipped key. |
| X6 | **Generated service passwords are unused.** `rotate-quadlet-secrets.py` generates `POSTGRES_PASSWORD`, `HA_PASSWORD`, `POSTGRESQL_PASSWORD`, `K3S_TOKEN`, `RAG_OPENAI_API_KEY` and `WEBUI_SECRET_KEY`, but pgvector, guacamole and open-webui still read their literal defaults from `install.env`. | `M/usr/libexec/mios/sec/rotate-quadlet-secrets.py:53-95`; `T:2097-2103` | Service passwords are well known. |
| X7 | **Source URLs still name `mios-dev`.** The installer one-liners, `[bootstrap].mios_repo`/`bootstrap_repo` and the ghcr login user all use `mios-dev`, while `[urls]` already says `mios-developer`. | `T:12830-12831` vs `T:11758-11759`; `B/install.sh:12`; `B/build-mios.ps1:516` | Today this works only through GitHub's transfer redirect. |

## 1. `bootc switch` from an image-mode host

**Steps as coded:** `curl …/mios-bootstrap/main/install.sh | sudo bash` clones the bootstrap
(`B/install.sh:12-37`) and runs `field/MiOS-Field.sh install`. `Invoke_MiOSFieldInstall`
(`B/field/lib/field.sh:45-57`) sees `bootc status` report "booted" and runs
`mios-install.sh bootc`. That path is `resolve_bootc` (`:148-153`), then `resolve_build_mios_sh`
(`:111-129`, `CMD=(bootc switch "$img")`), then `resolve_target_prereqs` (`:1946-1971`), then
`exec bootc switch <ref>` (`:2015`). It does no reboot, passes no `--apply` and appends no
passthrough args.

**Prerequisites:** root; git, curl and podman visible to rpm; cargo or rustup (required by the
gate, but unused); an image the host can pull.

**Prompted secrets:** none on this path. The Phase-0..4 prompts in the docs never run (see break 4).

**Breaks today**
1. The prereq gate requires cargo/rust for `bootc` and runs `dnf install -y`, which can't
   write a bootc host's read-only `/usr`. The installer dies before switching
   (`mios-install.sh:1961-1970`).
2. The image is `ghcr.io/mios-dev/mios:latest` (X2). Overriding to the SSOT ref gets a 403
   with no auth (X3). The `podman login` at `:1644` is on a different path anyway.
3. The `curl …/build-mios.sh | bash` one-liner in `B/README.md:122` exits 1: an empty
   `BASH_SOURCE` means `installation/mios-install.sh` can't be found (`B/build-mios.sh:6-11`).
4. `M/usr/share/doc/mios/guides/deploy.md:58-69` and `B/README.md:130-145` promise
   identity prompts plus switch and reboot. The bootc path skips `do_install_core` (`:1873-1916`).
5. `resolve_profile_layers` (`:382-392`) and the `.env.mios` fallback (`:461`) resolve
   from `installation/`, so `B/mios.toml` and the profiles are never layered in
   `do_install_core`.
6. [spec] 27 bound images, including `localhost/mios-piper` and `localhost/mios-coderun-sandbox`,
   must resolve at switch time. Whether bootc reads the baked
   `/usr/lib/containers/storage` (`additionalimagestores`) is unverified.

**Fix plan**
- Drop cargo from the `bootc` prereqs. On an image-mode host, never `dnf install`. Check for
  git, curl and podman only, or fetch the bootstrap as a tarball.
- Resolve the image ref from the vendor SSOT only. Remove the `[image]` table from
  `B/mios.toml` (it's MiOS-owned: Law 15), and from the profiles and `DEFAULT_IMAGE`.
- Add `--authfile`: write `/etc/ostree/auth.json` (0600) from a token prompt or a provided file
  before `bootc switch`, and keep it for `bootc upgrade` (X3).
- Pass `--apply` behind an explicit reboot confirmation, and pass the extra args through.
- Fix the `build-mios.sh` one-liner to clone the repo the way `install.sh` does, and align the
  docs with the coded path.
- Test `bootc switch` on a bootc VM against the published image and its bound images.

## 2. `bootc install to-existing-root` from package-mode Fedora (B550: LUKS2 → LVM → xfs, TPM2 PCR 7+14)

**Steps as coded:** the bootstrap does **not** take this route. On Fedora, `mios-install.sh fedora`
runs `resolve_fedora` (`:142-146`), then `do_install_core`, then `trigger_mios_install fhs`
(`:1653-1856`). That path does `git init /` plus `reset --hard` over the host, then dnf
packages: a package-mode overlay, not image mode. The only real implementation is the native
`mios-install existing-root` (`M/tools/native/mios-install/src/main.rs:22,197-221`,
`lib.rs:331-385`). It checks for UEFI and, with `--yes`, runs
`podman run --privileged --pid=host -v /:/target … <ref> bootc install to-existing-root --acknowledge-destructive --bound-images <stored|pull>`.
It ships only inside the image, and nothing tells a Fedora host how to obtain it.

**Prerequisites:** UEFI; a host image the target can pull; podman; enough free space on the
existing root and on `/boot`, neither of which is checked; the MOK enrollment password at the
next boot.

**Prompted secrets:** none by `mios-install`. After install, `mios-mok-enroll.service` runs
`mokutil --import … --root-pw` (`M/usr/lib/systemd/system/mios-mok-enroll.service:29-44`), and
`mios-luks-enroll` uses `[security.disk_encryption]` (mode `tpm2`, PCRs 7,14, `recovery=true`;
`T:3299-3309`). Nothing reads `[auth].luks_passphrase` (`T:2588`).

**Breaks today**
1. The default ref is the 403 `mios-developer` image, and no `--authfile` is passed (X2, X3).
   Later `bootc upgrade` has no `/etc/ostree/auth.json`.
2. No front end: a Fedora host can't get `mios-install` without building it with cargo from
   `M/tools/native`.
3. **composefs `verity` on an xfs root:** `M/usr/lib/ostree/prepare-root.conf` sets
   `[composefs] enabled = verity`. `M/usr/share/doc/mios/upstream/bib.md:182-187` records
   "Filesystem does not support fs-verity" on xfs. This is a likely hard stop for the B550's
   existing xfs root.
4. **`rootflags=discard=async,noatime`** (`M/usr/lib/bootc/kargs.d/15-rootflags.toml:5`):
   `discard=async` is btrfs syntax. [spec] xfs rejects it, and mounting the root fails.
5. `bound_images="stored"` (`T:9130`) needs every bound image already in storage
   (`bib.md:175-180` shows the failure).
6. **LUKS2/LVM:** nothing inspects or preserves `/etc/crypttab`, `rd.luks.uuid` or
   `rd.lvm.lv`. No `--karg` is passed. dracut is `hostonly="no"` with no explicit
   crypt/lvm/tpm2 modules, and `clevis-dracut` isn't in the package list. [spec] bootc
   infers the root kargs, but the TPM2 token may not be tried in the initrd.
7. **TPM2 lifecycle:** `mios-luks-enroll` (`M/usr/libexec/mios/mios-luks-enroll:67-92`):
   - reads only the vendor TOML, so `/etc` overrides are ignored;
   - is a no-op without crypttab;
   - runs every boot, because the unit has only `ConditionSecurity=tpm2` and no done-marker;
   - passes `--tpm2-device` and `--recovery-key` in one call [spec: one enroll type per call];
   - has no `--wipe-slot` and no unlock key, so it needs an interactive passphrase;
   - prints the recovery key to the journal.

   MOK enrollment then changes **PCR 14** (`T:3301` says so). A PCR 7+14 policy sealed before
   that reboot stops auto-unlocking, and nothing re-seals or removes the Fedora-era slot.
8. **Console:** `console=ttyS0,115200n8` is last, and `plymouth.enable=0`
   (`00-mios.toml:12`, `10-mios-console.toml:4`). [spec] On a desktop the LUKS fallback
   prompt goes only to serial.
9. Conflicting kargs:
   - `lockdown=integrity` (`10-mios.toml:5`) vs `confidentiality` (`30-security.toml:6`).
   - `iommu=pt` vs `iommu=force`/`iommu.passthrough=0` (`31-secureblue-extended.toml:9`).
   - A fixed `ramoops.mem_address` (`40-mios-ramoops.toml:5`).
   - A committed composefs digest (`50-composefs.toml`) that only `93-composefs-seal.sh`
     rewrites.
10. The legacy `M/automation/build-mios.sh:452` (`--source-imgref localhost/mios:latest`) has
    no transport, omits `--acknowledge-destructive` and only warns on failure. ADR-0014
    (`:105-106`) says existing-root on real hardware is "not yet verified".

**Fix plan** (in order; the B550 is the acceptance target)
1. A preflight in `mios-install existing-root` that **refuses** with a named reason before
   anything destructive. It should check:
   - the root fs type against `[security].composefs_mode`, refusing `verity` on xfs or
     choosing `composefs=signed` or `yes` per SSOT;
   - free space on `/` and `/boot`, and the ESP;
   - whether the root sits on LUKS or LVM;
   - TPM2 presence and Secure Boot state.
2. Per-host composefs mode: SSOT key `[bootc_install].composefs_mode_existing_root`, rendered
   into `prepare-root.conf` as a host override, or pick an image variant. Fix
   `15-rootflags.toml` to a per-fs value: drop `discard=async` and keep `noatime`.
3. Carry the crypt stack across:
   - copy `/etc/crypttab` into the new stateroot `/etc`;
   - pass `--karg rd.luks.uuid=… rd.lvm.lv=…` from the live system;
   - add `clevis-dracut` or the systemd `tpm2-tss` dracut module explicitly.
   Add a test on a LUKS2+LVM+xfs VM with swtpm.
4. Rework `mios-luks-enroll` into a one-shot with a done-marker that:
   - reads the layered TOML;
   - enrolls the TPM2 token and the recovery key in separate calls;
   - wipes the old TPM2 slot;
   - writes the recovery key to a 0600 file, not the journal.
   Order it **after** MOK enrollment, sealed on PCR 7 only until MOK has settled, then 7+14.
   Alternatively, use a systemd-pcrlock or signed policy so PCR 14 changes don't brick unlock.
5. Pass `--authfile`, write `/etc/ostree/auth.json`, and add `--target-imgref`/`--karg`
   pass-through. Drop the obsolete `-v /:/target` per bootc 1.16.
6. Ship a front end: a `install.sh existing-root` route that downloads the released
   static `mios-install` (signed) or runs it from the image with `podman run`, instead of the
   `fhs` git-merge.
7. Resolve the karg conflicts in one karg SSOT table, and make the console order put `tty0` last
   on desktops.

## 3. Windows + WSL (`Get-MiOS.ps1` → `bootstrap.ps1` → `build-mios.ps1`)

**Steps as coded:**
- `irm …/mios-bootstrap/main/Get-MiOS.ps1 | iex` re-runs itself as a file
  (`Get-MiOS.ps1:85-117`) and fetches the vendor TOML from `mios-dev/MiOS` (`:518-535`;
  works through the redirect).
- One UAC prompt runs the elevated machine prep (`:2521-2600`, `:6561-6587`): dism WSL/VMP,
  `wsl --update --pre-release`, Defender exclusions, firewall, the pinned Podman 6.2.0 MSI
  (sha256 plus signer), and LongPaths. If a reboot is pending, a `MiOS-Resume-Bootstrap`
  logon task is registered.
- User-scope tooling (`:6658-6755`), then a clone of mios-bootstrap, then `bootstrap.ps1`
  (`-FullBuild`), then `build-mios.ps1`.
- `build-mios.ps1` phases:
  - Phase 0: prereqs.
  - Phase 1/2: repos.
  - Phase 3: `podman machine init MiOS-DEV` from `quay.io/podman/machine-os:6.2` (public),
    then the native catalog.
  - Phase 6/7: identity.
  - Phase 9: `miosd image-build --target all` builds `localhost/mios:latest` **locally** on
    `ghcr.io/ublue-os/ucore-hci` (public).
  - Phase 10/11: WSL2 export and `wsl --import MiOS`.
  - Phase 12/13: BIB disk and Hyper-V VM (warn-only).
- Then the interactive auto-chain into `mios-build-driver` (`build-mios.ps1:9262-9325`).

**Prerequisites:** AMD64; VT-x/AMD-V enabled; one UAC prompt; possibly a reboot (resume task,
which means a second UAC prompt); disk for MiOS-DEV; Podman ≥ 6.2 (winget only has 5.8, so the
pinned MSI path is required).

**Prompted secrets:** the login credential, resolved through `Resolve-MiosLoginCredential` from
`[auth].password_hash`, then `[auth].password`, then `[identity].default_password`
(`build-mios.ps1:424-446`). It is written to `/etc/mios/secrets.env` (`:8721`). The token
`MIOS_GITHUB_TOKEN`/`GITHUB_TOKEN`/`[auth].github_pat` is collected (`:8696-8699`) and never
used. `M/tools/windows/Build-MiOS.ps1:91` uses an unmasked `Read-Host`.

**Breaks today**
1. **B1:** `irm bootstrap.ps1 | iex` forwards `-BootstrapOnly`/`-BuildOnly`
   (`B/bootstrap.ps1:50-54,82-83`), and `Get-MiOS.ps1`'s `param()` (`:54-63`) has neither,
   so parameter binding fails.
2. **B2:** the auto-chained `mios-build-driver` build has no `--build-arg BASE_IMAGE`
   (`M/usr/libexec/mios/mios-build-driver:420-426`). `M/Containerfile:6,50` declares
   `ARG BASE_IMAGE` with no default and then `FROM ${BASE_IMAGE}`, so the build fails at FROM.
   This also means a redundant second full build.
3. **Secrets on argv:** the password hash is passed base64-encoded on the
   `wsl.exe`/`podman run` argv, `secrets.env` is created with `>` before `chmod` (an umask
   race), and a re-run truncates it, wiping `K3S_TOKEN` and the other generated keys
   (`build-mios.ps1:8721`).
4. **B3:** `Ensure-MiosBootstrapRepo` (non-Default `-Action`) calls `Get-MiosTomlValue`
   without the mandatory `-Section`, and uses a URL as the directory (`Get-MiOS.ps1:254-258`).
5. **B4:** `install.ps1 | iex` pipes `MiOS-Field.ps1`, which needs `$PSScriptRoot`
   (`B/install.ps1:12-14`).
6. **B5:** there is no ghcr auth on Windows (`Invoke-GhcrLogin` is dead code). Day-0 doesn't
   need it today, because it builds locally on a public base.
7. **B7:** the Phase-0 Podman fallback (`build-mios.ps1:7650-7676`) installs a "latest"
   setup.exe without a hash or signer check, bypassing the pinned-MSI policy.
8. **B8:** `wsl --update --pre-release` is forced on every install (`Get-MiOS.ps1:5245`).
9. Stale docs and dead code:
   - the M:-drive shrink, `mios.bat` and `/mnt/m/` are described but gone;
   - `seed-merge.ps1` is orphaned and would install the `mios-dev` `[image]` as `/etc`;
   - the Phase 1/2 dashboard mismatch (`:7835/7933`);
   - unelevated `Restart-Service WslService` and `New-VM` fail softly;
   - the comment at `T:9112-9113` says 6.1, but the pinned value is 6.2.

**Fix plan**
- Add `BootstrapOnly`/`BuildOnly` switches to `Get-MiOS.ps1` (a mirror file, so fix it in MiOS
  and resync), or stop forwarding them.
- Make `mios-build-driver` pass `--build-arg BASE_IMAGE=<[image].base>` resolved from the SSOT,
  or call `miosd image-build`. Drop the auto-chain's second build.
- Pass the hash through a 0600 file or stdin, never argv. Create `secrets.env` under
  `umask 077` and **merge** keys instead of truncating.
- Delete the unverified Podman fallback, or give it the same sha256 plus signer checks.
- Make `--pre-release` an SSOT opt-in (default off).
- Fix B3/B4, remove `seed-merge.*` or wire it in deliberately, and correct the README.

## 4. Cloud VM (`bootstrap.sh gce-up`, merged in #72)

**Steps as coded:**
- `gce_up` (`M/.devcontainer/cloud-shell/bootstrap.sh:848-880`) checks the disk against
  2×`min_free_gb`.
- It renders `gce_ignition` (`:706-846`) with:
  - the core user's SSH keys;
  - the drop-ins `50-cloud.toml` and `55-cloud-gce.toml`;
  - Zincati masked;
  - `mios-cloud-rebase.service`;
  - `mios-cloud-report.service`.
- It runs `gcloud compute instances create` with
  `--image-project fedora-coreos-cloud --image-family fedora-coreos-stable --metadata-from-file user-data=…`,
  plus `--scopes cloud-platform` when there is a pull secret.
- On first boot, the rebase unit:
  - fetches `/etc/ostree/auth.json` from Secret Manager if `pull_secret` is set (`:740-752`);
  - runs `bootc switch [image].ref`, falling back to
    `rpm-ostree rebase ostree-unverified-registry:` (`:754-758`);
  - stamps `/etc/mios-cloud/rebased` and reboots.
- The report unit prints os-release and `bootc status` to serial on every boot.

**Prerequisites:** gcloud with project access; a pullable `[image].ref`, or a Secret Manager
secret holding a registry `auth.json`; quota for `n2-standard-8` with 250 GB pd-balanced.

**Prompted secrets:** none. Files supplied on the operator side, by SSOT key:
- `[deployment.cloud.gce].ssh_authorized_keys_file`.
- `tailscale_auth_key_file`: a one-use `tskey-` file, 0600. It lands at `node_auth_key_file`
  and is removed once the node runs on the tailnet. It stays in instance metadata until it is
  used or expires.
- `pull_secret`: a Secret Manager id.

**Breaks today**
1. The image is DENIED anonymously, so nothing has booted yet. The operator decided
   (2026-11-26) to wait for a public image.
2. The fallback uses `ostree-unverified-registry`: no signature check. That contradicts the
   `policy.json` sigstore requirement (X5).
3. MiOS sshd listens on `[ssh].port` 2222, and GCE's default firewall opens only 22. Access
   is by tailnet or a firewall rule.
4. [spec] Bound images must pull at switch time. A private image's bound images need the same
   `auth.json` (unverified that bootc reuses it for bound images).
5. Not live-tested: there was no `ignition-validate` run and no real Fedora CoreOS boot.

**Fix plan**
- Publish the image (X2), then run one live boot per the #72 plan: serial-console
  `bootc status` plus a tailnet join.
- Replace the unverified fallback with `ostree-image-signed:registry:` or a
  sigpolicy-enforced switch.
- Add an SSOT-driven firewall rule (`[deployment.cloud.gce].allow_ssh_port`) or document
  tailnet-only access.
- Run `ignition-validate` in CI.

## 5. Ordered plan (Day-0 sanitize)

1. **X1, security.** Make the published build fail closed without `mios_user_password_hash`
   (use `bake-hash`, or require the secret in CI), or ship a locked account plus firstboot
   provisioning. No shared default may ever open a login.
2. **X2/X7, one namespace.** Make `mios-developer` the only ref for image, mirror,
   mios-micro, mios-node and repos. Remove `[image]` from `B/mios.toml` and the profiles,
   update `DEFAULT_IMAGE`/the Justfile/`.env.mios`, and add a drift check: no `ghcr.io/mios-dev`
   or `github.com/mios-dev` outside history.
3. **Publish:** a green main build, signed with the shipped cosign key (X5), and make the
   ghcr package public. This unblocks routes 1, 2 and 4.
4. **X3, auth:** one helper that writes `/etc/ostree/auth.json` (0600) from a prompt or a file,
   used by routes 1, 2 and 4 and kept for upgrades.
5. **Route 1:** fix the prereq gate and the one-liner (§1).
6. **Route 3:** fix B1, B2 and the secrets.env handling (§3).
7. **Route 2 (B550):** preflight, composefs/rootflags per fs, crypt carry-over, and the
   TPM2 lifecycle (§2). Accept on a LUKS2+LVM+xfs+swtpm VM before the B550.
8. **X6:** wire the generated service secrets into the Quadlets.
9. **Route 4:** a live boot once step 3 lands.

Each step lands as its own PR with a positive and a negative control. None of them needs a
reboot or an install on a real node until the operator approves one.
