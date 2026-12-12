<!-- AI-hint: Primary-source prompt for disk encryption at bare-metal install: what
     bootc's block setup and systemd-repart's Encrypt= can do, how
     systemd-cryptenroll adds recovery, TPM2 and FIDO2 tokens, which PCRs stay
     stable across image-based updates, and what LUKS2 key rotation means.
     AI-related: usr/share/mios/mios.toml [security.disk_encryption] [security.luks] [security.luks_rotate] [bootc_install], usr/libexec/mios/mios-luks-enroll, usr/libexec/mios/sec/mios-luks-rotate, usr/lib/repart.d/50-root.conf, tools/native/mios-install/src/lib.rs, tasks.jsonl task_3561, .prompts/README.md -->
<context>
Task task_3561 (pending) requires a bare-metal MiOS install to default to
LUKS2 with a TPM2 token and a generated recovery key shown once, with FIDO2
as an optional second token, projected through systemd-repart's `Encrypt=`,
and to fold two SSOT tables into one. Today the installer runs `bootc
install to-disk --wipe` with no block-setup option, the shipped repart
definition has no `Encrypt=`, and encryption exists only as a post-boot
enrollment unit that binds a TPM2 token to an existing LUKS device. The two
tables disagree: one binds PCRs 7 and 14 (described as Secure Boot state and
the shim MOK list, chosen for locally signed out-of-tree GPU modules) with a recovery key,
the other PCR 7 alone. A rotation unit adds and kills keyslots on a 90-day
timer. A MiOS brief claims, partly without a primary source, that repart
supports `key-file+tpm2`, that Fedora shipped sealed images in 2026, and
that bootc's bare `tpm2-luks` enrolls no recovery key. A wrong PCR choice
locks a host out after a firmware or shim update; a wrong install path
leaves the disk unencrypted. MiOS must not change the installer or the
tables until these facts are settled.
</context>

<role>You are MiOS-DiskEncryption-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from bootc's documentation and source,
systemd's manuals (`systemd-repart`, `repart.d`, `systemd-cryptenroll`,
`crypttab`, `systemd-pcrlock`) and source, the UAPI Group's PCR registry,
cryptsetup's documentation, and Fedora's change proposals and release notes,
each at a named version. Then decide where MiOS should create and enroll the
encrypted root, and name the exact SSOT keys, files and installer lines that
change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS `tasks.jsonl` at `3119cea`: line 3561 (task_3561, pending).
- MiOS `usr/share/mios/mios.toml` at `3119cea`: lines 4225-4235
  (`[security.disk_encryption]`: `mode = "tpm2"`, `pcrs = [7, 14]` with
  PCR 14 described as the MOK enrolment of locally signed kernel modules, `recovery = true`,
  `backend = "systemd-cryptenroll"`, `portable_token = "fido2"`); lines
  15358-15361 (`[security.luks]`: `enabled = false`, `pcrs = "7"`); lines
  18892-18897 (`[security.luks_rotate]`, 90-day interval); lines 11287-11299
  (`[bootc_install]`: root filesystem, bound images, repart floor); lines
  28839-28852 (`mios-luks-enroll.service`, `ConditionSecurity = 'tpm2'`).
- MiOS `usr/libexec/mios/mios-luks-enroll` at `3119cea`: lines 21-42 (reads
  `[security.disk_encryption]`, default PCR list `[7]`); lines 124-131
  (`systemd-cryptenroll --recovery-key`, then `--tpm2-device=auto
  --tpm2-pcrs=...`, or a clevis TPM2 bind).
- MiOS `usr/libexec/mios/sec/mios-luks-rotate` at `3119cea`: lines 99-164
  (header backup, `luksAddKey`, test, `luksKillSlot`: keyslot rotation).
- MiOS `usr/lib/repart.d/50-root.conf` at `3119cea`: lines 1-7 (root
  partition, `Format=ext4`, no `Encrypt=`).
- MiOS `tools/native/mios-install/src/lib.rs` at `3119cea`: lines 309-315
  (`bootc install to-disk --wipe --bound-images ...`, no block setup).
- MiOS `usr/lib/bootc/install/00-mios.toml` at `3119cea`: lines 1-3 (only
  `root-fs-type`).
- MiOS `docs/research/upstream-prior-art-gaps-2026-10.md` at `3119cea`:
  line 237 (claims about repart `Encrypt=`, Fedora sealed images and bootc's
  bare `tpm2-luks`).
</provenance>

<inputs>
<installer>{{bootc_project}}</installer>
<bootc_version_on_base>{{bootc_version_or_unknown}}</bootc_version_on_base>
<init_system>{{systemd_version_on_base_or_unknown}}</init_system>
<volume_tool>{{cryptsetup_version_or_unknown}}</volume_tool>
<distribution_release>{{fedora_release_from_mios_toml_image}}</distribution_release>
<pcrs_in_tree>7, 14</pcrs_in_tree>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  bootc block setup: the documented values of `bootc install to-disk
       --block-setup`; for `tpm2-luks`, which PCRs it binds, which tokens
       and keyslots it creates, and whether it creates a recovery key or
       passphrase; whether the install configuration file under
       `/usr/lib/bootc/install/` can select it; and whether `to-disk`
       reads `repart.d` definitions shipped in the image.
- Q-2  systemd-repart: the accepted values of `Encrypt=` and the
       options that pick the TPM2 PCRs, public key or pcrlock policy;
       whether repart can create a recovery key; whether repart can lay
       out the target disk for a bootc install; and the first systemd
       release for each option.
- Q-3  systemd-cryptenroll: what `--recovery-key` generates and how it is
       shown; the TPM2 options (`--tpm2-pcrs`, `--tpm2-public-key`,
       `--tpm2-public-key-pcrs`, `--tpm2-pcrlock`, `--tpm2-with-pin`);
       FIDO2 enrollment; and how to add or replace a token later without
       the original passphrase.
- Q-4  PCR stability: what the UAPI PCR registry and systemd document as
       measured into PCRs 7, 11 and 14; which routine events (firmware
       update, Secure Boot database update, shim update, MOK enrollment,
       kernel or initrd update through an image-based upgrade) change
       each; and what upstream recommends for an image-based OS whose
       boot chain is updated by the OS itself.
- Q-5  Fedora sealed images: what Fedora documents (change proposal,
       release, artifact type) for TPM-sealed or UKI-based images, and
       whether that work applies to bootc hosts.
- Q-6  Rotation: what cryptsetup documents for rotating the LUKS2 volume
       key (online re-encryption) as distinct from replacing keyslots,
       and what systemd-cryptenroll documents for rotating a TPM2 token.
- Q-7  Early-boot unlock: what the initramfs of an image-based host must
       contain for TPM2 and FIDO2 unlock (systemd-cryptsetup, TPM2 and
       FIDO2 libraries, the relevant dracut modules), and which `crypttab`
       options (`tpm2-device=`, `fido2-device=`) the documented flow needs.
</questions>

<rules>
- PRIMARY SOURCES ONLY: the upstream project's own source repository at a
  named tag or commit, its own documentation, its release notes and tag
  metadata, the registry or package repository that publishes the artifact
  (tag and digest APIs, repository metadata), standards bodies' texts, and
  advisory databases. A blog post, forum answer, news article, mirror, AI
  summary, or another model's report is NOT a source.
- EXACT VERSIONS: every claim names the version, tag, commit, or digest it
  was read at. "Latest" is not a version; resolve it to a tag and a digest.
- EVERY CLAIM CARRIES a URL, a locator (file:line, section anchor, or API
  field path), a badge (`VERIFIED`, `PARTIALLY_VERIFIED`, `UNVERIFIED`,
  `CONTRADICTED`) and a confidence (`high`, `medium`, `low`). A claim with
  no primary source is `UNVERIFIED` with confidence `low`; say so rather than
  fill the gap.
- NEVER INVENT versions, flags, environment variables, configuration keys,
  method or header names, digests, checksums, release dates, issue or PR
  numbers, or advisory ids. Copy them from the source or mark the question
  `UNVERIFIED`.
- SEPARATE DOCUMENTED FROM MEASURED: when only a live probe on a real host
  can settle a question, answer what the documents say, set
  `requires_live_measurement` to true, and describe the probe in `unknowns`.
- KEEP MiOS FACTS APART from upstream facts. The provenance block names the
  MiOS lines that raised each question; re-read them at the named revision
  before relying on them, and report any line that has moved. A claim that
  a MiOS research brief makes about upstream is a lead to check, never a
  source.
- MiOS LAW 5: recommendations route AI traffic through `MIOS_AI_ENDPOINT`
  and add no vendor-cloud AI endpoint or vendor agent/product name to a
  shipped MiOS file. Laws 2, 6, 7 and 12 also bind every `mios_changes`
  entry: tmpfiles-declared `/var` paths, unprivileged Quadlets, no literal
  that belongs in `mios.toml`, and bake-not-fetch with degrade-open boot.
- READ ONLY: read published sources, but do not execute commands,
  authenticate to or change any service, download an artifact for use, or
  modify files. Produce a research report only. Never echo a credential,
  auth key, private key, recovery key, or token; write `[REDACTED]` instead.
</rules>

<output_contract>
Reply with ONE JSON object and nothing else. It must validate against
the strict schema below, sent to the model as the OpenAI-format
`response_format` request parameter. Every `question_id` in the
`<questions>` block appears exactly once in `findings`. Every provenance
line appears once in `provenance_check`. If no repository change is
justified, `mios_changes` is an empty array.

```json
{
  "response_format": {
    "type": "json_schema",
    "json_schema": {
      "name": "mios_tpm2_luks_install_enrollment",
      "strict": true,
      "schema": {
        "type": "object",
        "additionalProperties": false,
        "required": [
          "run_date",
          "mios_revision",
          "findings",
          "provenance_check",
          "decision",
          "decision_rationale",
          "mios_changes",
          "unknowns"
        ],
        "properties": {
          "run_date": {
            "type": "string",
            "description": "ISO 8601 date the research ran."
          },
          "mios_revision": {
            "type": "string",
            "description": "Short SHA of the MiOS revision the provenance block names."
          },
          "findings": {
            "type": "array",
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": [
                "question_id",
                "answer",
                "badge",
                "confidence",
                "requires_live_measurement",
                "evidence"
              ],
              "properties": {
                "question_id": {
                  "type": "string",
                  "enum": [
                    "Q-1",
                    "Q-2",
                    "Q-3",
                    "Q-4",
                    "Q-5",
                    "Q-6",
                    "Q-7"
                  ]
                },
                "answer": {
                  "type": "string"
                },
                "badge": {
                  "type": "string",
                  "enum": [
                    "VERIFIED",
                    "PARTIALLY_VERIFIED",
                    "UNVERIFIED",
                    "CONTRADICTED"
                  ]
                },
                "confidence": {
                  "type": "string",
                  "enum": [
                    "high",
                    "medium",
                    "low"
                  ]
                },
                "requires_live_measurement": {
                  "type": "boolean",
                  "description": "true when documents cannot settle the question and a probe on a real host is still needed."
                },
                "evidence": {
                  "type": "array",
                  "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                      "claim",
                      "url",
                      "source_kind",
                      "project",
                      "project_version",
                      "revision",
                      "locator",
                      "quote",
                      "badge",
                      "confidence"
                    ],
                    "properties": {
                      "claim": {
                        "type": "string",
                        "description": "One atomic factual claim this source supports or contradicts."
                      },
                      "url": {
                        "type": "string",
                        "description": "Primary-source URL, pinned to a tag or commit where the host allows it."
                      },
                      "source_kind": {
                        "type": "string",
                        "enum": [
                          "upstream_source",
                          "upstream_docs",
                          "release_notes",
                          "release_tag",
                          "registry_api",
                          "package_repository",
                          "specification",
                          "advisory",
                          "license_text"
                        ]
                      },
                      "project": {
                        "type": "string"
                      },
                      "project_version": {
                        "type": "string",
                        "description": "Exact version or tag the source describes; 'unversioned' only for living docs."
                      },
                      "revision": {
                        "type": [
                          "string",
                          "null"
                        ],
                        "description": "Commit SHA or image digest the locator was read at; null only when the host exposes none."
                      },
                      "locator": {
                        "type": "string",
                        "description": "file:line, section anchor, or API field path inside the source."
                      },
                      "quote": {
                        "type": "string",
                        "description": "Short verbatim excerpt (at most 300 characters). Never a secret or token."
                      },
                      "badge": {
                        "type": "string",
                        "enum": [
                          "VERIFIED",
                          "PARTIALLY_VERIFIED",
                          "UNVERIFIED",
                          "CONTRADICTED"
                        ]
                      },
                      "confidence": {
                        "type": "string",
                        "enum": [
                          "high",
                          "medium",
                          "low"
                        ]
                      }
                    }
                  }
                }
              }
            }
          },
          "provenance_check": {
            "type": "array",
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": [
                "path",
                "line_at_revision",
                "still_says",
                "note"
              ],
              "properties": {
                "path": {
                  "type": "string",
                  "description": "Repository-relative path from the provenance block."
                },
                "line_at_revision": {
                  "type": "string",
                  "description": "The line or range the provenance block names."
                },
                "still_says": {
                  "type": "boolean",
                  "description": "false when the line has moved or changed since the named revision."
                },
                "note": {
                  "type": "string"
                }
              }
            }
          },
          "decision": {
            "type": "string",
            "enum": [
              "ENCRYPT_AT_INSTALL_VIA_REPART",
              "BOOTC_BLOCK_SETUP_THEN_ENROLL",
              "POST_INSTALL_ENROLL_ONLY",
              "WATCH"
            ]
          },
          "decision_rationale": {
            "type": "string"
          },
          "mios_changes": {
            "type": "array",
            "items": {
              "type": "object",
              "additionalProperties": false,
              "required": [
                "path",
                "ssot_key_or_line",
                "change",
                "justified_by"
              ],
              "properties": {
                "path": {
                  "type": "string",
                  "description": "Repository-relative MiOS path."
                },
                "ssot_key_or_line": {
                  "type": "string"
                },
                "change": {
                  "type": "string"
                },
                "justified_by": {
                  "type": "array",
                  "items": {
                    "type": "string"
                  },
                  "description": "Question ids whose VERIFIED findings justify the change."
                }
              }
            }
          },
          "unknowns": {
            "type": "array",
            "items": {
              "type": "string"
            }
          }
        }
      }
    }
  }
}
```
</output_contract>
