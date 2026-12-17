<!-- AI-hint: Q15 design evidence for task_3569; this is research only and contains no credential material. -->
# Q15 — systemd-creds design for MiOS secrets

**Date:** 2026-12-16

**Status:** recommendation for task_3570; not an implementation authorization

**Scope:** Linux service credentials, the configurator's write-only contract, rotation/recovery, and the Windows provisioning counterpart.

## Recommendation

Task_3570 should move service credentials out of every TOML tier and into systemd's encrypted credential store. Store ciphertext under `/etc/credstore.encrypted/` and bind each required credential directly to its consuming unit with `LoadCredentialEncrypted=NAME:/etc/credstore.encrypted/NAME`. Let `systemd-creds --with-key=auto` choose host and TPM2 protection only when the target system actually exposes both; use the host key when TPM2 is unavailable. Do not weaken this to `--with-key=null`.

Use `ImportCredential=` only where the service manager deliberately passes a credential across its boundary. It is not the fail-closed source for a required service credential: systemd 262 documents that an import which cannot be decrypted is skipped with a warning, while a failed `LoadCredentialEncrypted=` prevents service startup. The current MiOS Portal pattern imports plaintext staged under `/run/credstore`; it is a runtime handoff, not encryption at rest.

Keep the configurator write-only: GET returns only redaction/set-state, a save sends a replacement once, and success or error responses never echo it. The save path should encrypt the request in process memory and atomically replace the ciphertext file; it must not write the value to an operator TOML tier, environment, command argument, log, or response. Windows keeps a platform-specific adapter under `mios-bootstrap`; share `secret_ref` and write-only semantics, not Linux ciphertext or assumptions about TPM access.

## Evidence table

| Source | Verified fact | MiOS relevance |
|---|---|---|
| [systemd-creds(1)](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html), local packaged manual for systemd 262.2-1.fc45, inspected 2026-12-16 | Host-key, TPM2, and combined host+TPM2 modes are supported. The host key is `/var/lib/systemd/credential.secret`; TPM2-derived material is not stored on the host. `auto` uses TPM2 when available outside a container and the host key when `/var/lib/systemd` is persistent; on a typical system both are used. `--not-after` can embed an expiry. | Matches host-only fallback and hardware-bound protection when actually available. MiOS must not assume its guest can access the Blade's TPM. |
| [systemd.exec(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html), local packaged manual for systemd 262.2-1.fc45, inspected 2026-12-16 | `LoadCredentialEncrypted=` decrypts and authenticates before handoff. System-manager lookup supports `/etc/credstore.encrypted/`, `/run/credstore.encrypted/`, and `/usr/lib/credstore.encrypted/`. `$CREDENTIALS_DIRECTORY` is read-only, per-unit, and accessible to the unit UID and root; memory backing is unswappable when supported and permitted. `ImportCredential=` is available from v254 and skips credentials it cannot decrypt; direct `LoadCredentialEncrypted=` failure fails unit setup. | Use explicit paths and required-load semantics for secrets. Do not describe service credentials as inaccessible to root or to the consuming service. |
| [System and Service Credentials](https://systemd.io/CREDENTIALS/), linked by the installed `systemd-creds(1)` manual | Upstream overview of the credential mechanism. | Public reference for the manager-to-unit boundary. The local manual was the versioned evidence used here because live page-fetch tools were unavailable. |
| [Tracked secret-transport research](../../.research/secret-transport-llm-prompts-2026-09.md) | Requires secret references, short plaintext lifetime, redaction, no plaintext in arguments, logs, workspaces, images, or caches; calls for positive/negative lifecycle tests. | Carries forward the repository's existing threat model. |
| [Tracked separate-repository research](../../.research/separate-dotfiles-secrets-repository-pattern-2026-09.md) | Keeps non-secret `secret_ref` metadata in the operator overlay and encrypted secret data outside the system source; runtime sink is OS-managed and permission-protected. | Keeps this design inside MiOS's existing repository boundary. |
| [Tracked harness/secrets research prompt](../../.research/gemini-deep-research-foss-harness-secrets-2026-09.md) | Prohibits real credentials in research, asks for separate transport/decryption/application-auth boundaries, and requires rotation/recovery analysis. | This note uses no private credentials or live secret stores. |
| [Current SSOT and units](../../usr/share/mios/mios.toml) and [`mios-credential-apply.service`](../../usr/lib/systemd/system/mios-credential-apply.service) | `mios-credential apply` reconciles operator-tier values to runtime surfaces; the Portal path writes mode-0400 files under `/run/credstore`, and `mios-agent-pipe.service` uses `ImportCredential=`. | Describes current behavior, which task_3570 must replace for secrets that are service credentials. |
| [Current configurator](../../usr/share/mios/portal/home.js), [config API redaction tests](../../src/mios-rs/miosd/src/lib.rs), and [`miosd secret` command](../../src/mios-rs/miosd/src/main.rs) | UI fields use password inputs and blank values for redacted secrets; API redaction tests assert that GET omits the value and save validation does not echo it. The existing `miosd secret set` backend stores in the Linux keyring, not systemd-creds. | Preserve the no-readback contract; task_3570 needs a systemd-creds sink rather than silently treating the existing keyring command as equivalent. |
| [Windows secret prompt and DPAPI helper](../../installation/mios-common.ps1) | `Read-MiosSecret` masks interactive input and optionally persists `ConvertFrom-SecureString` output under the current profile's LocalAppData with an ACL attempt; the helper also converts the secure input to a plaintext string for its caller. | Existing Windows behavior is user-profile scoped and separate from systemd credentials. The ACL write is best-effort, and this code does not establish TPM binding or a service-account handoff. Installer/profile ownership remains in `mios-bootstrap`. |

**Source-access note:** web search and direct public-page fetch returned an approval-required error under the current tool policy. The systemd claims above were checked against the locally installed upstream manuals (systemd 262.2-1.fc45, TPM2 enabled), not inferred from an unverified live fetch. Microsoft API documentation was not fetched; the Windows comparison is limited to tracked source evidence and explicit design recommendations.

## Protection choices

| Mode | Decryption material and failure domain | Recovery/portability | MiOS use |
|---|---|---|---|
| `--with-key=host` | Root-only host key at `/var/lib/systemd/credential.secret`. Anyone who can obtain both the encrypted file and that key with sufficient privilege can decrypt it. | Can be restored with the same OS installation/key backup; copying the key also copies the decryption capability. Not suitable as a fleet-wide shared key. | Works when the system has persistent `/var` but no TPM2 device is available to the MiOS environment. Keep the key out of the image and source tree. |
| `--with-key=tpm2` | Key is derived from the TPM2 chip and is not stored on the host filesystem. | Bound to the target TPM; replacing/clearing it requires re-provisioning. Not portable as one ciphertext across unrelated machines. | Use only when systemd on the target can access the intended TPM and the operator accepts the hardware-loss recovery procedure. |
| `--with-key=host+tpm2` / `auto` | Requires the original TPM2 and the original host installation key when both were selected. On systemd 262, `auto` selects TPM2 outside containers when available and selects the host key on persistent `/var`; both are used on typical hardware. | Stronger binding but least portable: OS reinstall/key loss and TPM replacement each interrupt decryption. v262 additionally pins TPM credentials to the TPM's SRK, which is incompatible with older systemd releases. | Preferred when the target itself has both facilities and stable systemd support. In MiOS's Blade/guest layout, TPM access is not assumed; a hidden Blade TPM is not “available” to the guest. |

The installed MiOS systemd is TPM2-capable, but capability in the binary is not evidence that a given guest receives `/dev/tpmrm0`. MiOS's hardware boundary keeps Blade hardware, including its TPM, outside the guest. Do not pass through hardware or relax that boundary to make `auto` select TPM2. For an environment where the guest cannot see TPM2, `auto` uses the persistent host key. Per-host encrypted files are required when each Blade has its own TPM; shared fleet credentials need an independently approved provisioning/recovery design.

## Credstore and unit pattern

| Item | Recommendation |
|---|---|
| Persistent encrypted source | `/etc/credstore.encrypted/<stable-credential-id>`; root owns and controls updates. Keep IDs non-secret and stable. Do not put encrypted blobs or host keys in the OCI image or Git. |
| Required system service | `LoadCredentialEncrypted=<id>:/etc/credstore.encrypted/<id>` in the unit. This makes the source path explicit and makes decryption/authentication failure visible as unit setup failure. |
| Runtime access | Read `${CREDENTIALS_DIRECTORY}/<id>`; let systemd provide the per-unit read-only directory. Do not convert it into `Environment=` or a command-line argument. The consuming process and root can read it, so assign a dedicated service UID and keep unit access narrow. |
| `ImportCredential=` | Reserve for an intentional manager/container credential import or optional dynamic input. Do not use it as the only required secret: upstream documents missing or undecryptable imports as warnings/skips. Also avoid ambiguous same-name inputs across plaintext and encrypted credstores. |
| Plaintext credstore | `/etc/credstore/`, `/run/credstore/`, and `/usr/lib/credstore/` are supported for unencrypted credentials. Do not place service secrets there as the durable source. `/run/credstore` remains a temporary plaintext compatibility path in current MiOS code. |

`systemd-creds` embeds the credential name in encrypted data and checks it during decryption. Keep the filename/ID stable; renaming needs a deliberate re-encryption, not just a file rename. `--not-after` can impose an expiry, but it is not a rotation mechanism and relies on a correct system clock.

## Save, redaction, and lifetime

1. The authenticated configurator GET returns a redaction marker or a set/unset state, never plaintext. The input is blank and shown as a password field. Existing API tests already check GET redaction and response non-echo behavior; task_3570 should extend those tests to the encrypted-store write path.
2. A user supplies a replacement once. The POST response says only accepted/rejected and, if useful, whether a credential is set. It does not echo the value or include it in validation text, audit records, crash reports, or telemetry.
3. Server code validates `secret_ref` against `[security.secret_keys]`, then calls the platform credential adapter. On Linux, hand bytes to `systemd-creds encrypt` through stdin or a protected pipe/descriptor; never pass the value as an argument or environment variable. Write ciphertext to a root-owned temporary file on the destination filesystem and atomically rename it to the stable encrypted path. Restrict temporary permissions and clean up on every error. No decrypted fixture or live secret is needed for tests.
4. systemd decrypts at unit start and exposes the credential only in that unit's `$CREDENTIALS_DIRECTORY`. A service restart/re-exec is needed for a running process to receive a rotated credential. The apply path should report pending activation rather than silently restarting active sessions when policy says not to restart.
5. The value must never enter a TOML layer, `/etc/mios/install.env`, generated `MIOS_RESOLVED_JSON`, Git, image layers, `/run/credstore` as a durable copy, logs, browser storage, or backups as plaintext. The host key stays in the target's persistent system state; TPM private material stays inside the TPM.

## Rotation and recovery

Treat **application-secret rotation** and **encryption-key rotation** as different operations.

| Operation | Procedure | Consequence |
|---|---|---|
| Rotate an application credential | Create/replace the upstream account credential through its supported owner; submit it once through the write-only UI; atomically replace the encrypted file; verify the file is accepted by systemd; restart/reload only its consumer; revoke the old credential after health confirmation. | A successful UI response is not proof that the remote service accepted the replacement. Use the consumer's health/verification path without logging the secret. |
| Re-encrypt with a new host key or TPM policy | Preserve ciphertext and existing decryption capability until every required payload has been decrypted in a trusted provisioning context and re-encrypted for the new key/policy. Verify each target unit before revoking old material. | Losing `/var/lib/systemd/credential.secret` or replacing/clearing the TPM before re-encryption makes affected credentials unavailable. The generic `setup` command creates a missing host key; it is not a transparent rekey/rotation protocol. |
| Recover a host | Restore the protected host key only under an operator-approved backup policy, or obtain each application credential again and re-encrypt on the replacement installation. Re-seal TPM-bound data on the replacement TPM. | A backup of the host key restores decryption but also restores the old host-key trust domain; protect and audit that backup as a high-value secret. |

Do not write a key-rotation mechanism into task_3570 without an explicit recovery policy. Missing required credentials and decryption errors must fail closed with a redacted diagnostic. Optional services may remain stopped/degraded only when the service is explicitly optional.

## Windows counterpart

The Linux design does not port systemd-creds files to Windows. Current tracked PowerShell uses `Read-Host -MaskInput -AsSecureString`; its optional `PersistDpapi` branch calls `ConvertFrom-SecureString` and writes a user-profile file under `%LOCALAPPDATA%\MiOS`. The same helper converts the secure string into a plaintext managed string before returning it, and its ACL adjustment is wrapped in a catch that ignores failure. This is useful evidence of a user-scoped Windows path, but it is not a systemd-like per-service credential directory, does not prove TPM binding, and does not prove ACL setup succeeded.

For task_3570, keep Windows storage behind the same non-secret `secret_ref` and write-only UI contract, but let the `mios-bootstrap` owner select the Windows primitive and service identity. A user-scoped profile secret and a machine/service secret are different scopes; do not make the interactive user's DPAPI blob implicitly available to a service. Do not claim that DPAPI or Windows Credential Manager is TPM-backed unless the chosen API explicitly binds the key to a TPM-backed provider and the target policy verifies that binding. Keep plaintext out of `install.env`, TOML, registry values, process arguments, and generated `MIOS_RESOLVED_JSON`; pass it to the child through a protected handle/pipe or supported Windows credential API.

**Maintainer verification references (not fetched in this run):** [ConvertFrom-SecureString](https://learn.microsoft.com/powershell/module/microsoft.powershell.security/convertfrom-securestring) and [Windows Credential Management](https://learn.microsoft.com/windows/win32/secauthn/credentials-management). The Windows implementation decision belongs in `mios-bootstrap`, which is outside this task's writable scope.

## Next maintainer decisions for task_3570

1. Inventory which `[security.secret_keys]` entries are consumed by systemd units and which are interactive-only; provision one credential per consumer with a stable, non-secret ID.
2. Confirm which MiOS targets intentionally expose a TPM to the guest. Use `auto` only when the target supports the chosen mode; never infer TPM access from build-host capability.
3. Choose host-key backup/recovery policy and the procedure after reinstall, TPM clear, board replacement, or systemd downgrade. Account for the v262 SRK compatibility note before distributing ciphertext to older images.
4. Implement the Linux save adapter so plaintext never lands in TOML: encrypt to `/etc/credstore.encrypted`, use `LoadCredentialEncrypted=` for required consumers, preserve redacted GET/POST, and define per-unit activation behavior.
5. Have the `mios-bootstrap` maintainers select the Windows per-user/service-store counterpart and verify its Microsoft API behavior, ACL failure handling, rotation, and plaintext lifetime. Preserve one shared `secret_ref` contract without pretending the storage backends are identical.

## References

- [systemd-creds(1), current upstream manual](https://www.freedesktop.org/software/systemd/man/latest/systemd-creds.html) — locally checked packaged version 262.2-1.fc45 on 2026-12-16.
- [systemd.exec(5), current upstream manual](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html) — locally checked packaged version 262.2-1.fc45 on 2026-12-16.
- [System and Service Credentials](https://systemd.io/CREDENTIALS/) — linked by the installed systemd manual; live retrieval was unavailable.
- [secret transport prompts](../../.research/secret-transport-llm-prompts-2026-09.md).
- [separate dotfiles/secrets research](../../.research/separate-dotfiles-secrets-repository-pattern-2026-09.md).
- [existing FOSS/secrets research brief](../../.research/gemini-deep-research-foss-harness-secrets-2026-09.md).
- [MiOS secrets SSOT and service credential imports](../../usr/share/mios/mios.toml).
- [PowerShell DPAPI helper](../../installation/mios-common.ps1).

## Recommendation for task_3570 to adopt

Implement `systemd-creds` as the Linux service-secret backend: encrypt values into `/etc/credstore.encrypted/` at target provisioning/save time, bind required secrets to individual units with `LoadCredentialEncrypted=`, and expose them only in that unit's `$CREDENTIALS_DIRECTORY`. Use `--with-key=auto` without crossing MiOS's guest hardware boundary; preserve host-key fallback where TPM2 is not visible. Keep secrets out of TOML and make the configurator write-only. Treat Windows as a separate `mios-bootstrap` adapter with an explicitly chosen user or service scope. Before rollout, the maintainers must settle TPM exposure, host-key backup/recovery, service-to-secret mapping, activation policy, and Windows store ownership; task_3570 should not fabricate those policy decisions.
