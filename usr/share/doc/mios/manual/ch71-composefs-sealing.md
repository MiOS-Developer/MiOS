<!-- AI-hint: Chapter 71: Composefs fs-verity Root Filesystem Sealing and Atomic Validation (task_471, task_2704). Details kernel-level fs-verity digest verification, prepare-root composefs mount execution, descriptor integrity validation, and bootc kargs drop-in configuration. -->

# Chapter 71: Composefs fs-verity Root Filesystem Sealing and Atomic Validation

> Part VIII: Substrate Daemons, Resilient Clustering & Hardware Acceleration of the [MiOS manual](../manual.md).

This chapter documents the architecture, cryptographic foundations, and operational tooling for **Composefs fs-verity Root Filesystem Sealing and Atomic Image Descriptor Validation** (task_471, task_2704).

```mermaid
flowchart TD
    Build["OCI Build Bake (Containerfile)"] --> Conf["automation/77-composefs-verity.sh writes prepare-root.conf (enabled=verity)"]
    Conf --> Deploy["ostree/bootc deployment creates the composefs descriptor (.ostree.cfs)"]
    Deploy --> Boot["Initramfs / prepare-root Mount with Kernel fs-verity Sealing"]
    Boot --> Check["mios-boot-chain-verify and greenboot measure the mounted root"]
```

---

### <a name="71_composefs_architecture"></a>71.Composefs Architecture: Immutable Root Sealing Architecture

> Path Reference: `/usr/share/doc/mios/manual.md#71_composefs_architecture`

#### Overview

Composefs separates filesystem metadata from underlying file content:
- **Descriptor Image (`.cfs`)**: An atomic, read-only binary filesystem image containing all directory hierarchies, file modes, permissions, timestamps, extended attributes (xattrs), and pointers to content chunks.
- **Content Store**: Content files are stored content-addressed or in underlying OSTree/OCI storage repositories.
- **Kernel Mount**: The Linux kernel mounts the composefs descriptor as an overlay filesystem atop the backing content store, enforcing strict immutability.

#### Key Security Properties

1. **Kernel-Enforced Read-Only Root**: The `/usr` filesystem tree is mounted read-only and backed by an immutable composefs block descriptor, preventing runtime tampering or unauthorized persistence even under privileged execution.
2. **Deterministic Deduplication**: Multiple system deployments and containers share underlying content blobs while maintaining completely independent, cryptographically sealed directory structures.
3. **Atomic State Transition**: Descriptor images are swapped transactionally across reboots by updating bootloader pointers without modifying underlying storage blocks in place.

---

### <a name="71_fsverity_integrity"></a>71.Fs-Verity Integrity: Cryptographic Merkle Tree Verification

> Path Reference: `/usr/share/doc/mios/manual.md#71_fsverity_integrity`

#### Overview

Linux fs-verity provides kernel-level transparent integrity verification for files. In MiOS, composefs descriptors are sealed using fs-verity digests:
- **Block-Level Merkle Tree**: Descriptors are partitioned into 4096-byte blocks. Each block is hashed using SHA-256, and parent hashes are recursively aggregated into a Merkle root hash.
- **Root Descriptor**: A 256-byte `fsverity_descriptor` struct captures the Merkle root, block size, algorithm ID, and payload size. The final fs-verity digest is the SHA-256 hash of this descriptor.
- **Kernel Interception**: The kernel intercepts every page read from the sealed filesystem. If any bit has been modified, corrupted, or tampered with on physical media, the page read fails immediately with an I/O error (`EIO`), preventing compromised code from reaching execution buffers.

```mermaid
sequenceDiagram
    autonumber
    participant Kernel as Linux Kernel / VFS
    participant Composefs as Composefs Driver
    participant Disk as Physical Storage (.cfs)

    Kernel->>Composefs: Read file metadata / inode
    Composefs->>Disk: Fetch 4096B block
    Disk-->>Composefs: Return block data
    Composefs->>Kernel: Validate against fs-verity Merkle Tree
    alt Hash Matches
        Kernel-->>Composefs: Data verified (OK)
    else Hash Corrupted or Tampered
        Kernel-->>Composefs: Hash Mismatch! Trigger EIO
    end
```

---

### <a name="71_atomic_validator"></a>71.Descriptor Verification: Checks on the Sealed Root

> Path Reference: `/usr/share/doc/mios/manual.md#71_atomic_validator`

#### Overview

- **At boot**: `mios-boot-chain-verify` measures the mounted root, the booted `.ostree.cfs` and its backing objects ([Boot Chain Verification](#boot-chain-verification-task_3245) below). The greenboot checks `10-mios-composefs.sh` and `52-mios-composefs.sh` in `usr/lib/greenboot/check/required.d/` gate the boot on it.
- **One image file**: `mios-boot-chain-verify objects --image <image.cfs> --basedir <objects/>` checks a descriptor's backing objects.
- **The configured mode**: `automation/77-composefs-verity.sh --check` compares `prepare-root.conf` with `mios.toml`.

---

### <a name="71_sealing_automation"></a>71.Sealing Automation: The Bake Step

> Path Reference: `/usr/share/doc/mios/manual.md#71_sealing_automation`

#### Overview

`automation/77-composefs-verity.sh` runs during the bake. It reads `[security].composefs_mode` from `mios.toml` (`verity`, `yes` or `off`) and writes `/usr/lib/ostree/prepare-root.conf`:

```ini
[composefs]
enabled = verity
```

With `off` it leaves the base image's file alone. With `[security].mask_systemd_remount_fs` on, it also masks `systemd-remount-fs.service`, which cannot remount a composefs root. With `[security].composefs_native` on, `miosd seal-composefs` does the same work.

ostree creates the descriptor and measures its digest when it deploys the image. MiOS ships the kernel arguments of `usr/lib/bootc/kargs.d/50-composefs.toml` as a fixed file; no bake step generates it.

#### Failure Modes and Diagnostics

| Symptom / Error | Root Cause | Remediation |
|---|---|---|
| `EIO: Input/output error` on boot | Physical block tampering or bit-rot in the descriptor or a backing object | Re-deploy via `bootc switch` or boot the previous ostree deployment |
| `mios-boot-chain-verify report` fails `composefs` | The root was not mounted as `prepare-root.conf` asks | Run `automation/77-composefs-verity.sh --check`, then rebuild and redeploy |
| `mios-boot-chain-verify report` fails `fsverity` | The kernel's digest does not match the commit, or a backing object changed | Boot the previous deployment, then re-deploy the image |

#### Guidelines & Best Practices

1. **Verify After Deploying**: Run `mios-boot-chain-verify report` on the booted host.
2. **Preserve Immutability**: Do not enable a transient root on production nodes.
3. **Automated Testing**: `src/mios-rs/mios-tests/src/units_and_boot/boot_trust.rs` and the tests in `src/mios-rs/miosd/src/seal_composefs.rs` cover the checks and the bake step.

#### Boot Chain Verification (task_3245)

A signed UKI shows that firmware accepted the kernel, initramfs and command line. It does not show that the deployed OSTree commit, or the objects behind it, were verified. `mios-boot-chain-verify report` measures each trust boundary on the running host and reports them separately:

| Boundary | What is measured | Passes when |
|---|---|---|
| `secure_boot` | The `SecureBoot` and `SetupMode` EFI variables | Secure Boot is on and firmware is in user mode |
| `uki` | The `StubInfo` EFI variable; the booted UKI's sections, baked command line and, with `uki_cert`, its signature | The kernel was started by systemd-stub and the running command line is the baked one |
| `composefs` | `prepare-root.conf` against the root mount | `/` is a composefs mount, with `verity=require` when `enabled = verity` or `signed` |
| `commit_signature` | The `composefs.signed` key ostree-prepare-root records in `/run/ostree-booted` | The boot recorded a verified commit signature |
| `fsverity` | `FS_IOC_MEASURE_VERITY` on the booted `.ostree.cfs` and on its backing objects, against the commit's `ostree.composefs.digest.v0` | The kernel holds the digest, it matches the commit, and the objects match the image |

Each boundary is `pass`, `fail`, `inactive` (not configured), `unmeasurable` (no EFI, no permission, no tool) or `not-applicable` (not a booted bootc/ostree deployment). A `pass` is always a measurement. A digest recomputed in userspace (`--userspace-digest`) is reported but never counts as a pass: it is not kernel enforcement.

With the shipped `enabled = verity`, `commit_signature` is `inactive`: the composefs digest is not bound to a signed commit. The report says so rather than letting the UKI signature stand in for it.

Policy lives in `mios.toml`:

```toml
[security.boot_chain]
require = ["composefs", "fsverity"]   # boundaries a boot must hold
strict = false                        # true: an unmeasurable required boundary also fails
uki_cert = ""                         # PEM the booted UKI's signature must verify against
object_sample = 64                    # backing objects measured per boot (0 = all)
```

The greenboot check `52-mios-composefs.sh` runs `report --enforce`. A required boundary that is measured and does not hold (or is switched off) fails the boot, so greenboot retries and rolls back. A verifier that cannot measure logs a warning and does not roll back.

Off a bootc host (package mode, a container, WSL) the report is headed `SUBSTRATE-ONLY OBSERVATION`, the ostree boundaries are `not-applicable`, and nothing is enforced. Such a report is not evidence about a deployed host.

Out-of-tree module signing (MOK) is a separate trust path. The report shows `module.sig_enforce` and whether a MOK list is enrolled, and never folds them into the chain verdict.

MiOS does not stage or sign a UKI itself: task_3575 removed the hand-rolled staging path, and the bake-time `[uki].verity_uki_build` artifact is unsigned and not installed. The `uki` boundary therefore only observes the boot that happened; it is not in the default `require`, and `uki_cert` stays empty until an operator boots a UKI signed outside the image build. The `composefs`, `commit_signature` and `fsverity` boundaries read the ostree backend recorded in `[security.composefs]` (task_3574): `prepare-root.conf`, the overlay-backed composefs root, the booted deployment's `.ostree.cfs` and the ostree object store.

Negative controls, each failing at one named boundary:

```sh
# wrong key: a UKI checked against a certificate that did not sign it -> uki-signature
mios-boot-chain-verify uki-verify --uki /boot/EFI/Linux/mios.efi --cert other.crt
# corrupted object: a backing object altered under an intact image -> backing-objects
mios-boot-chain-verify objects --image image.cfs --basedir objects/
```

`src/mios-rs/mios-tests/src/units_and_boot/boot_trust.rs` runs both with real tools (the system `ukify`, `sbsign`, `sbverify`, `mkcomposefs`) on unprivileged files, and the per-boundary verdict logic over fixture hosts.
