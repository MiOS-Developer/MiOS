<!-- AI-hint: Says where the embedded RomM and PostgreSQL publisher records come from and how to check them again when a release is updated. -->
<!-- AI-related: tools/native/mios-gen/src/romm_provenance.rs -->
# Offline RomM publisher checks

These are public, immutable records for the reviewed releases. Recheck the
published digests and signatures when updating them. The generator reads
the embedded bytes and its own pinned identities. Operator JSON, environment
variables and cached verification output cannot supply a trust root.

## RomM 5.5.2

The [release workflow](https://github.com/rommapp/romm/blob/5c58486bfbf647878f23812c6e1919d7b63fe6ed/.github/workflows/build.yml)
publishes GitHub build provenance for the full GHCR image index. Its separate
Cosign step signs Docker Hub. For GHCR, retrieve the SLSA statement through
[GitHub’s attestations API](https://api.github.com/repos/rommapp/romm/attestations/sha256:2a25d29b01e74189b6d64565a9a71ca4c5bd578a2acf45abdc13477599da7076).
The JSONL file contains the unmodified signed bundle. Compare parsed JSON for
transport encodings, and use the hash of the exact committed bytes for the build.

Fetch the raw OCI index and Linux amd64 manifest by digest under
`ghcr.io/v2/rommapp/romm/manifests/`. Keep the original byte encoding.
The release lock in `../romm_provenance.rs` binds the index to the unique
Linux amd64 descriptor and the image configuration digest. The GitHub
workflow identity, source and signer commit, release tag, runner, GitHub OIDC
issuer and public Rekor entry must all match.

## CloudNativePG PostgreSQL 18.7 minimal Bookworm

The [publisher's workflow](https://github.com/cloudnative-pg/postgres-containers/blob/e3de366a7cc26f33ea7c9db2a06e3f9e12d8b759/.github/workflows/bake_targets.yml)
signs the OCI index using Cosign. Its signature makes no SLSA build claim.
Under `ghcr.io/v2/cloudnative-pg/postgresql/`, retrieve the index and child
by digest from `manifests/`, and the child configuration from `blobs/`.
The signature manifest at
`manifests/sha256:f5f6419c71b2b2abf837406c9333e1bb4ddef4760cff147ff3a3431b3d4a14c0`
refers to that index and the `blobs/` layer recorded as
`postgres/bundle.jsonl`. The exact version tag selects the audited release.
Any declared host database must use the verified Linux amd64 child digest.

## Verification

The public Sigstore roots were exported using
`gh attestation trusted-root` for offline use. Do not update them from a
request or install them into host trust stores. The packaged Linux GitHub CLI
checks the signed bundles using the pinned roots without authentication or
a network connection. Missing evidence or a missing verifier fails closed.

From `tools/native`, run the following with the packaged verifier present.

```sh
cargo test --offline --locked -p mios-gen --bin mios-gen -- romm --include-ignored
mios-gen romm-preview --root / --action verify-digest
```

The second command requires a host declaration. The alias
`game-offload-audit` and the bounded `--stdin-json` mode use the same checks.
A successful audit confirms publisher evidence only. Running container
identity, additional dependencies, single-writer fencing and rollout approval
remain separate requirements. The generator will not emit a RomM workload.
