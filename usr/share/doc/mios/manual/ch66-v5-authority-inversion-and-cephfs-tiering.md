<!-- AI-hint: Chapter 66: V5 Database Authority Inversion, CephFS Storage Tiering & Disaster Recovery. -->
# <a name="66_v5_authority_inversion_and_cephfs_tiering"></a>Chapter 66: V5 Database Authority Inversion, CephFS Storage Tiering & Disaster Recovery

> Part III: Storage & Database Fabric of the [MiOS manual](../manual.md).
> Path Reference: `/usr/share/doc/mios/manual.md#66_v5_authority_inversion_and_cephfs_tiering`

#### Overview

The MiOS persistence plane reconciles declarative configuration with live runtime state through **V5 SSOT Authority Inversion**, **CephFS Multi-Tenant Storage**, and **Automated Disaster Recovery** (`WS-DURA` / `WS-STRG`).

#### <a name="66_v5_authority_inversion"></a>66.1 V5 SSOT Authority Inversion

In early architectures, static `mios.toml` on disk was the sole authority. Under V5:
* **PostgreSQL `config_kv` is the Live Runtime Authority**: Runtime API mutations and Portal edits update the database immediately.
* **Transactional Materialization**: `usr/libexec/mios/materialize-config-toml.py --output PATH` regenerates `mios.toml` from the database alone and renames it into place, so a reader sees the old file or the new one and never part of either. The text is parsed and compared with the database content before the rename; the replaced file keeps its mode and owner; a file that already matches is not rewritten.
* **What the database holds**: `config_kv` carries every table as written (layered, vendor layer seeded by `seed-db-config.py`). Three tables are the authority for their own columns and are laid over it: `verb` for the dispatch columns of `[verbs.*]`, `domain_verb` for `[routing.domains]` membership and descriptions, `package_set` for `pkgs`, `enable` and `base_image_ref` of `[packages.*]`. A verb or domain removed from its table is gone from the artifact.
* **Credentials stay out of the database**: `[security.secret_keys]` leaves are never rows. `--output` copies them forward from the file it replaces, and `--check` ignores them.
* **Drift gate**: `materialize-config-toml.py --check PATH` exits 1 when the file differs from the database and names each differing key (values withheld); it never writes. Both `--output` and `--check` exit 2 and leave the file alone when the database is unreachable: the file fallback serves the stdout mode only, never the artifact.
* **Build-time proof**: drift check 31 (`check_drift_projection`) seeds the vendor `mios.toml` into a throwaway PostgreSQL server and requires `--output` to reproduce it at every path, type-strictly, plus the atomic-replace, failure and `--check` behaviour above.
* **Boot-Time Reconciliation**: On system boot, if `mios.toml` carries a newer timestamp than the database (e.g. from offline editing), the seeder transactionally imports diffs with full audit logging before re-materializing.

#### <a name="66_cephfs_storage_tiering"></a>66.2 Tiered Storage & CephFS Quotas

* **Local NVMe Fast Tier**: High-IOPS transient data (`/var/tmp/mios`, `/var/lib/mios/scratch`, `/var/lib/mios/llamacpp/slots/`).
* **Distributed CephFS Persistent Tier**: Persistent state (`pgvector` data directories, model weight pools, user home directories).
* **Tenant Directory Quotas**: Extended attributes (`ceph.quota.max_bytes`) enforce subvolume storage boundaries per tenant automatically.

#### <a name="66_disaster_recovery"></a>66.3 Automated Disaster Recovery & Safe Migrations

* **Automated `zstd` Snapshotting**: `mios-backup-pgvector.timer` generates compressed database snapshots before upgrades and daily at midnight.
* **Transactional Migrations**: All schema updates run inside explicit transaction blocks (`BEGIN ... COMMIT`) with automatic rollback on error.
