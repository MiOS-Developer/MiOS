<!-- AI-hint: Chapter 16: Immutable Root and Composefs Sealing. Explains composefs structures, /usr replacement, /etc reconciliation, and /var runtime-state retention across bootc updates. Covers tracked tmpfiles, systemd directories and Quadlet data paths, with volatile and unverified path classes. -->

# Chapter 16: Immutable Root and Composefs Sealing

> Part V: Deep Security, Cryptography & Hardware of the [MiOS manual](../manual.md).

This chapter covers the documentation for **Immutable Root and Composefs Sealing** under MiOS.

### <a name="16_composefs_read_only_mounts"></a>16.Composefs Read-Only Mounts: Composefs Read-Only Mounts

> Path Reference: `/usr/share/doc/mios/manual.md#16_composefs_read_only_mounts`

#### Overview

The system root `/usr` is mounted as a read-only composefs image to prevent run-time modification.

## Features
- **Integrity**: Block device files are read-only at the kernel level.
- **Storage**: System files are stored inside content-addressed OCI indexes.
- **Baking**: Composefs files are rendered during the OCI build.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="16_fs_verity_signature_verification"></a>16.Fs-Verity Signature Verification: fs-verity Signature Verification

> Path Reference: `/usr/share/doc/mios/manual.md#16_fs_verity_signature_verification`

#### Overview

fs-verity protects binaries from offline tampering.

## Operations
- **Hashes**: Cryptographic signature blocks are generated for system files.
- **Verification**: The kernel verifies hashes on open operations.
- **Enforcement**: Any modification to signed binaries triggers block errors.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.

---

### <a name="16_host_upgrade_reconciliation"></a>16.Host Upgrade Reconciliation: Host Upgrade Reconciliation

> Path Reference: `/usr/share/doc/mios/manual.md#16_host_upgrade_reconciliation`

#### Overview

System updates are applied transactionally on booted hosts.

## Process
1. **Trigger**: Run `bootc upgrade` to fetch updated image layers.
2. **Reconciliation**: System files under `/usr` are replaced by the new image, while host settings in `/etc` are merged.
3. **Activation**: Cleans inactive files and switches to the new index on reboot.

#### <a name="16_runtime_state_and_update_retention"></a>Runtime state and update retention

The deployment boundary determines whether runtime data survives an image
update. Apply these expectations to paths declared by tracked tmpfiles,
systemd directory directives, and Quadlet host volumes:

| Host path | Update expectation | Tracked examples |
| --- | --- | --- |
| `/var/**` | Persists when the image deployment is replaced. | `50-mios.conf` provisions `/var/lib/mios/agent-pipe`, `/var/lib/mios/llamacpp`, `/var/lib/mios/pgvector`, `/var/cache/mios`, and `/var/log/mios`. The pgvector and llama.cpp Quadlets (`[containers.*]` in `mios.toml`) bind their data from `/var/lib/mios`. `StateDirectory=`, `CacheDirectory=` and `LogsDirectory=` map into `/var/lib`, `/var/cache` and `/var/log`. |
| `/home/**`, `%h` | Maps to `/var/home` on the local fallback; may be CephFS when `var-home.mount` is active. | Operator home state. Check the mount state before attributing a marker to local disk or CephFS. |
| `/nix/**` | Persists through the `/nix` symlink to `/var/nix`. | `50-mios.conf` links `/nix` to `/var/nix`. |
| `/etc/**` | Host configuration follows ostree's three-way merge rules; this is not application-state storage. | Service and operator configuration such as `/etc/mios`. |
| `/usr/local/**` | Writable local overlay (`/usr/local` links to `/var/usrlocal` on ostree/bootc); used for CLI symlinks, not durable service databases. | `50-mios.conf` links `/usr/local/bin/mios-*` and `/usr/local/sbin/mios-*` to `/usr/libexec/mios/*`. |
| `/usr/**` | Image-owned content is replaced by the selected deployment; immutable at runtime under composefs. | Units, Quadlets and read-only (`:ro`) model/config inputs shipped in `/usr/share`. Services must never write persistent runtime state under `/usr`. |
| `/run/**`, `%t`, `/tmp/**`, `/dev/**`, `/sys/**` | Runtime, temporary, device and kernel state; do not expect it to survive reboot or image replacement. | `RuntimeDirectory=` maps to `/run` and is recreated for the service; `%t` resolves to the user's runtime directory below `/run`. Tracked tmpfiles also declare `/run` and `/tmp` entries. |
| `/mnt/**` | External mount lifetime is controlled by its host or device, not the image. | Writable access in a unit does not establish that the mounted data survives an image update. |
| `/srv/**` | Retention is unverified until the target's `/srv` backing is inspected. | Tracked tmpfiles and Quadlets create or bind `/srv/mios/forge`, `/srv/mios/forge-runner` and `/srv/mios/share`; the repository does not declare their deployment backing. |
| `/.git` (optional `-/.git`) | Mutable git-root FHS deployment only; absent on immutable bootc hosts. | `mios-credential-apply.service` declares optional `-/.git` for git-root FHS hosts. |
| `/` bind-mounted into a container | Each path inherits the host path's rule above. | The IDE Quadlet exposes the host tree as a workspace; a broad bind is not itself a persistence guarantee. |

Do not put durable state in `/run`, `/tmp`, or `/usr`; use `/var` paths
provisioned by tmpfiles or systemd directory directives (`StateDirectory=`,
`CacheDirectory=`, `LogsDirectory=`). A `ReadWritePaths=` allowance only grants
access and does not prove the application writes there or that the path is
persistent.

Shipped systemd units enforce the immutable-`/usr` boundary as follows:
- No service may point `StateDirectory=`, `CacheDirectory=`, `LogsDirectory=`,
  or `WorkingDirectory=` under `/usr`.
- No service may declare `ReadWritePaths=` under `/usr` except two narrow
  `Type=oneshot` permission-repair units (`mios-additionalimagestores-perms.service`
  and `mios-libexec-perms.service`), which run idempotent `/usr/bin/chmod -R go+rX`
  for legacy/git-root hosts and write no runtime state.
- No `usr/lib/tmpfiles.d/*.conf` rule may write runtime files (`f`, `F`, `w`,
  `w+`) under `/usr` outside `/usr/local/**`.
- Every `[containers.*]` Quadlet volume sourced from `/usr/**` (outside
  `/usr/local/**`) must mount read-only (`:ro`).

The offline contract fixture (`src/mios-rs/mios-tests/src/units_and_boot/machine.rs`) audits
tracked tmpfiles, systemd units (`StateDirectory=`, `CacheDirectory=`,
`LogsDirectory=`, `RuntimeDirectory=`, `ReadWritePaths=`, `WorkingDirectory=`),
and SSOT Quadlet volumes, verifies planted-negative rejection of `/usr` writes,
and simulates replacing `/usr` while carrying `/var` forward. That fixture
verifies the declared path contract only. Acceptance of actual survival still
requires a controlled bootc update cycle with markers in the listed target
paths, followed by inspection of each marker after reboot.

#### System References

- Relevant configurations: `mios.toml`
- Runtime services: ``MIOS_AI_ENDPOINT``

#### Guidelines & Best Practices

1. Adhere to the Architectural Laws of MiOS at all times.
2. All configurations should be resolved using the three-layer override structure.
3. System state updates must be atomic and verified before reboot.
