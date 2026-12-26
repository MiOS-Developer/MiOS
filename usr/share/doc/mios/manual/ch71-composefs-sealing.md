<!-- AI-hint: Chapter 71: Composefs fs-verity Root Filesystem Sealing and Atomic Validation (task_471, task_2704). Details kernel-level fs-verity digest verification, prepare-root composefs mount execution, descriptor integrity validation, and bootc kargs drop-in configuration. -->

# Chapter 71: Composefs fs-verity Root Filesystem Sealing and Atomic Validation

> Part VIII: Substrate Daemons, Resilient Clustering & Hardware Acceleration of the [MiOS manual](../manual.md).

This chapter documents the architecture, cryptographic foundations, and operational tooling for **Composefs fs-verity Root Filesystem Sealing and Atomic Image Descriptor Validation** (task_471, task_2704).

```mermaid
flowchart TD
    Build["OCI Build Bake (Containerfile)"] --> Generate["mkcomposefs Descriptor Generation (/usr)"]
    Generate --> Verity["Compute fs-verity Merkle Root Digest (SHA-256)"]
    Verity --> Validate["Validate Descriptor: usr/libexec/mios/mios-composefs-validator"]
    Validate --> Conf["Configure prepare-root.conf (enabled=verity)"]
    Conf --> Kargs["Generate usr/lib/bootc/kargs.d/50-composefs.toml"]
    Kargs --> Boot["Initramfs / prepare-root Mount with Kernel fs-verity Sealing"]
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

### <a name="71_atomic_validator"></a>71.Atomic Validator: Image Descriptor Validation Tooling

> Path Reference: `/usr/share/doc/mios/manual.md#71_atomic_validator`

#### Overview

MiOS provides `usr/libexec/mios/mios-composefs-validator`, a native binary parser and cryptographic verifier for `.cfs` descriptor images.

#### Supported Commands and Options

- `verify <file.cfs> [--digest <sha256>]`:
  Validates header magic, binary structure, and inode tables. If `--digest` is provided, asserts that the file's computed fs-verity or SHA-256 digest exactly matches the expected hash. Rejects corrupt or tampered files with exit code `5` (`EIO`).
- `inspect <file.cfs>`:
  Parses and reports file dimensions, magic header type, format version, fs-verity digest, and SHA-256 checksum. If `composefs-info` is available, dumps inode tables and referenced object hashes.
- `-v, --verbose`: Enables verbose diagnostic output.
- `-h, --help`: Displays CLI usage syntax.

#### Header Magic Recognition

The validator recognizes both standard and specification magic identifiers:
- `0xd078629a`: Standard `libcomposefs` magic (`b'\x9a\x62\x78\xd0'`)
- `0x00736663`: `cfs\0` in little-endian format
- `0x00534643`: `CFS\0` in little-endian format
- `0x66706d63` / `0x636d7066`: `cmpf`

---

### <a name="71_sealing_automation"></a>71.Sealing Automation: Boot Sealing and Drop-In Generation

> Path Reference: `/usr/share/doc/mios/manual.md#71_sealing_automation`

#### Overview

The build pipeline script `automation/77-composefs-verity.sh` (a toggle shim
over `miosd seal-composefs` when `[security].composefs_native` is true)
configures composefs verity during bake:
1. **prepare-root.conf Configuration**:
   Writes `/usr/lib/ostree/prepare-root.conf` from `[security].composefs_mode`
   (default `verity`; rendered via `[dotfiles.registry.prepare-root]`):
   ```ini
   [composefs]
   enabled = verity

   [root]
   transient = false

   [etc]
   transient = false
   ```
   When `mode = verity` and `[security].mask_systemd_remount_fs` is true, it
   also masks `systemd-remount-fs.service` under `/etc/systemd/system` on
   ostree/container roots. `--check` verifies the sealed posture via `miosd
   seal-composefs --check`.
2. **Static kargs drop-in**:
   `usr/lib/bootc/kargs.d/50-composefs.toml` is a static `kargs.d` drop-in (not
   generated or rewritten by `automation/77-composefs-verity.sh`). Runtime
   fs-verity verification in `mios-boot-chain-verify` measures the booted
   `.ostree.cfs` and its backing objects against the deployed OSTree commit's
   `ostree.composefs.digest.v0` metadata.

#### Failure Modes and Diagnostics

| Symptom / Error | Root Cause | Remediation |
|---|---|---|
| `EIO: Input/output error` on boot | Physical block tampering or bit-rot in `.cfs` descriptor | Re-deploy via `bootc switch` or boot previous ostree deployment |
| `Invalid magic header (0x...)` | Truncated image or non-composefs format file | Run `mios-composefs-validator inspect` to check header bytes |

#### Guidelines & Best Practices

1. **Verify Before Deploying**: Always run `mios-composefs-validator verify <image.cfs> --digest <hash>` before committing images into OCI registries.
2. **Preserve Immutability**: Maintain `transient = false` in `prepare-root.conf` to avoid ephemeral writable overlays on production nodes.
3. **Automated Testing**: Execute `tests/test-composefs-seal.sh` in preflight CI to catch corrupt inode tables or regression in tooling.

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

`tests/test-boot-chain-verify.py` runs both with real tools (the system `ukify`, `sbsign`, `sbverify`, `mkcomposefs`) on unprivileged files, and the per-boundary verdict logic over fixture hosts.
