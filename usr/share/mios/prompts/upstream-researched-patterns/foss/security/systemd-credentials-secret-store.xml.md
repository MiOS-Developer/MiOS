<!-- AI-hint: Primary-source prompt for storing MiOS secrets as systemd credentials:
     host-key versus TPM2 sealing, credstore search paths, the unit directives
     that import them, handing them to rootless Quadlet containers, rotation,
     hosts without a TPM, and the systemd release floor for each feature.
     AI-related: usr/share/mios/mios.toml [security.secret_keys] [security.credential_apply], usr/libexec/mios/mios-tpm-seal, usr/lib/systemd/system/mios-credential-apply.service, docs/research/upstream-prior-art-gaps-2026-10.md, .research/ssot-engine-prior-art-2026-10.md, tasks.jsonl task_3569 task_3570, .prompts/README.md -->
<context>
Task task_3569 (pending) is a research task that must land before task_3570
moves MiOS secrets into systemd credentials, TPM-bound where a TPM exists,
with write-only configurator fields that never return a secret on read. The
SSOT lists the secret keys that must never reach an environment file, and a
credential-apply unit hands some of them to services today: one unit imports
a Portal login from `/run/credstore` with `ImportCredential=`, another loads a
plain API key file with `LoadCredential=`, and a `DynamicUser` unit receives a
configuration file as a credential. A sealing helper calls `systemd-creds
encrypt --with-key=tpm2` against PCRs 7 and 11 and, when no TPM is present,
falls back to a simulated envelope around a placeholder secret. MiOS runs the
same image on bare metal, in VMs, in WSL2 and in hosted containers, several
of which have no TPM, no SMBIOS and no firmware configuration channel, and
most services run as rootless Quadlet containers. Which key, paths,
directives and fallbacks systemd documents decides whether task_3570 is
buildable as written; MiOS must not build it until they are settled. The
Windows-host counterpart named in task_3569 is out of scope for this
FOSS prompt; list it in `unknowns`.
</context>

<role>You are MiOS-SystemdCredentials-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from systemd's manuals
(`systemd-creds(1)`, `systemd.exec(5)`, `systemd.system-credentials(7)`,
`systemd.unit(5)`), source and release notes, podman's and Quadlet's manuals,
and the Fedora package metadata for the release MiOS builds on, each at a
named version. Then decide which credential-sealing model MiOS should adopt,
and name the exact SSOT keys, units and helpers that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS `tasks.jsonl` at `3119cea`: line 3569 (task_3569, pending: compare host
  key with TPM2 binding, credstore paths, `LoadCredentialEncrypted=` and
  `ImportCredential=`, rotation, write-only fields); line 3570 (task_3570,
  pending: secrets live in systemd-creds).
- MiOS `usr/share/mios/mios.toml` at `3119cea`: lines 4016-4030
  (`[security.secret_keys]`); lines 4068-4071 (`[security.credential_apply]`
  surfaces); lines 1064-1065 (`ImportCredential` of the Portal login written
  to `/run/credstore`); lines 495-501 (`LoadCredential` for a `DynamicUser`
  unit); line 30628 (`LoadCredential = "api-key:/etc/mios/open-terminal/api.key"`).
- MiOS `usr/libexec/mios/mios-tpm-seal` at `3119cea`: lines 50-72 (writes a
  placeholder secret when none exists; `systemd-creds encrypt --with-key=tpm2
  --tpm2-pcrs=...`; otherwise a simulated envelope); line 148 ("PCR 7/11").
- MiOS `usr/lib/systemd/system/mios-credential-apply.service` at `3119cea`:
  line 14 (`mios-credential apply --all --verify --no-restart`) and line 23
  (`/run` holds the Portal's credstore).
- MiOS `docs/research/upstream-prior-art-gaps-2026-10.md` at `3119cea`:
  line 236 (write join secrets to `/etc/credstore.encrypted` during install
  and consume them with `ImportCredential=`); line 244 (secret keys become
  write-only fields stored through systemd-creds).
- MiOS `.research/ssot-engine-prior-art-2026-10.md` at `3119cea`: line 175
  (credential sources: SMBIOS, firmware configuration, nspawn, initrd, UKI
  sidecar, `/usr/lib/credstore`, TPM-sealed `.encrypted`); line 187 (marked
  inference: hosts without SMBIOS, firmware configuration or a TPM need a
  credstore-file fallback).
</provenance>

<inputs>
<init_system>{{systemd_project}}</init_system>
<init_system_version_on_base>{{systemd_version_on_base_or_unknown}}</init_system_version_on_base>
<container_engine_version_on_base>{{podman_version_or_unknown}}</container_engine_version_on_base>
<distribution_release>{{fedora_release_from_mios_toml_image}}</distribution_release>
<host_kinds>bare-metal-tpm2, vm-with-vtpm, wsl2-no-tpm, hosted-container-no-tpm</host_kinds>
<pcrs_in_tree>7, 11</pcrs_in_tree>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Sealing key: the documented values of `systemd-creds encrypt
       --with-key=` and what each binds to; where the host key lives and
       when it is created; what `auto` selects on a host with and without
       a TPM2; and what decrypting a TPM2-sealed credential does on a host
       whose TPM is absent or reset.
- Q-2  Credstore paths: the directories `ImportCredential=` and a bare-name
       `LoadCredential=` / `LoadCredentialEncrypted=` search, in order
       (`/etc/credstore`, `/run/credstore`, `/usr/lib/credstore` and their
       `.encrypted` variants), and whether an encrypted credential shipped
       under `/usr` in an image installed on many hosts can be decrypted on
       any of them.
- Q-3  Unit directives: the semantics of `LoadCredential=`,
       `LoadCredentialEncrypted=`, `ImportCredential=` (glob and rename
       forms), `SetCredential=` and `SetCredentialEncrypted=`; their
       availability in user units and with `DynamicUser=`; and the first
       systemd release of each, including per-user credentials
       (`systemd-creds --user`).
- Q-4  Containers: the documented way to pass a systemd credential into a
       rootless Quadlet container (Quadlet `Secret=` and podman secret
       drivers and types, `$CREDENTIALS_DIRECTORY` inside the container,
       or a documented credential pass-through), and whether a secret
       delivered that way is visible in `podman inspect` or the
       container's environment.
- Q-5  PCR policy: what changes PCRs 7 and 11 on an image-based host; the
       documented alternative of a signed PCR policy (`--tpm2-public-key`,
       `--tpm2-public-key-pcrs`) or a pcrlock policy; and what upstream
       recommends for credentials that must survive OS updates.
- Q-6  Rotation and lifetime: the documented options for credential name
       binding and expiry (`--name`, `--not-after`, timestamps), how to
       rotate the host key, and how to re-encrypt existing credentials
       after a key or policy change.
- Q-7  Hosts without a TPM or a full boot path: what systemd documents for
       credentials in containers, in a WSL2 guest and in nspawn (the
       container manager passing credentials, the `null` key, any
       refusal), and the documented risk of using the host key alone.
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
      "name": "mios_systemd_credentials_secret_store",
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
              "TPM2_WITH_HOST_KEY_FALLBACK",
              "HOST_KEY_ONLY",
              "SIGNED_PCR_POLICY",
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
