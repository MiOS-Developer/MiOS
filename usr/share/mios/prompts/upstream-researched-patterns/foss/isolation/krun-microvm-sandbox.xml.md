<!-- AI-hint: Primary-source prompt for running MiOS agent code in a libkrun microVM
     through crun's krun handler: how podman and Quadlet select the runtime
     rootless, which container hardening options still apply, networking,
     the guest kernel, current versions, measured start-up, and the
     documented threat model.
     AI-related: usr/share/containers/systemd/users/mios-microvm-krun@.container, usr/share/mios/mios.toml [sandbox] [security.privileged_quadlets] [verbs.coderun], usr/libexec/mios/virt/microvm_sandbox.py, usr/share/doc/mios/concepts/container-os-runtime.md, tasks.jsonl task_3564, .prompts/README.md -->
<context>
Task task_3564 (pending) requires agent code to run in a krun microVM where
`/dev/kvm` exists and in the hardened crun container otherwise, selected
from SSOT and rendered into the code-run Quadlet, and requires deleting the
Python module that only simulates a microVM (it sleeps 15 ms and reports
`is_contained = True`). Its positive control is that `uname -r` inside the
sandbox differs from the host's. MiOS already installs crun's krun package
and ships a rootless user Quadlet that passes `--runtime=krun` through
`GlobalArgs=`, keeps the user namespace with `UserNS=keep-id`, applies a
seccomp profile, drops every capability, mounts the root read-only, and sets
`Network=none`; its header claims a start-up of at most 90 ms. The runtime
concept document pins libkrun to the 1.19 line and says 2.0 breaks the ABI.
The code-run verb today uses a bubblewrap jail instead. Whether these
options mean anything inside a microVM, and which boundary libkrun claims,
are upstream facts; MiOS must not report a microVM boundary, or route
untrusted code to it, until they are settled.
</context>

<role>You are MiOS-MicroVM-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from libkrun's and libkrunfw's source,
documentation and release notes, crun's documentation and source for its
krun handler, podman's and Quadlet's manuals, and the Fedora package
repository for the release MiOS builds on, each at a named version. Then
decide which runtime MiOS should select for code-run, and name the exact SSOT
keys, Quadlets and modules that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS `tasks.jsonl` at `3119cea`: line 3564 (task_3564, pending).
- MiOS `usr/share/containers/systemd/users/mios-microvm-krun@.container` at
  `3119cea`: line 1 (header claims a start-up of at most 90 ms); line 6
  (`ConditionPathExists=/dev/kvm`); lines 11-19 (`GlobalArgs=--runtime=krun`,
  `User=root`, `UserNS=keep-id`, `Network=none`, `ReadOnly=true`,
  `VolatileTmp=true`, `NoNewPrivileges=true`, `DropCapability=ALL`,
  `SeccompProfile=`).
- MiOS `usr/share/mios/mios.toml` at `3119cea`: line 11942 (`crun-krun` in the
  package set); lines 3983-3989 (the krun unit listed as a root-user
  rootless Quadlet exempt from `Group=`/`Delegate=`); lines 3785-3792
  (`[sandbox]` bubblewrap seccomp settings); lines 8333-8344
  (`[verbs.coderun]`: a bubblewrap sandbox, no network by default).
- MiOS `usr/libexec/mios/virt/microvm_sandbox.py` at `3119cea`: lines 40-53
  (`time.sleep(0.015)` simulates a boot; `is_contained = True`).
- MiOS `usr/share/doc/mios/concepts/container-os-runtime.md` at `3119cea`:
  line 47 (libkrun pinned to the 1.19 line, "2.0 is an ABI break",
  `Runtime=krun` as a one-line Quadlet switch, needs `/dev/kvm` and nested
  virtualization).
- MiOS `docs/research/upstream-prior-art-gaps-2026-10.md` at `3119cea`:
  line 239 (names a Fedora `crun-krun` 1.28 package without a locator).
</provenance>

<inputs>
<vmm_library>{{libkrun_project}}</vmm_library>
<guest_kernel_bundle>{{libkrunfw_project}}</guest_kernel_bundle>
<oci_runtime>{{crun_project}}</oci_runtime>
<oci_runtime_version_on_base>{{crun_version_or_unknown}}</oci_runtime_version_on_base>
<vmm_library_version_in_tree>1.19 line (concept document)</vmm_library_version_in_tree>
<distribution_release>{{fedora_release_from_mios_toml_image}}</distribution_release>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Runtime selection: the documented ways to run a container under
       crun's krun handler (a `krun` runtime name, an OCI annotation, a
       podman `--runtime` value); whether Quadlet has a key for the OCI
       runtime or the option must go through `PodmanArgs=` or
       `GlobalArgs=`, and the difference; and what a rootless user needs
       (`/dev/kvm` access, group membership, a delegated cgroup).
- Q-2  Hardening options: for a krun container, which of the seccomp
       profile, capability drop, read-only root, `NoNewPrivileges`,
       user-namespace mapping and tmpfs mounts apply to the guest
       workload, which apply only to the VMM process on the host, and
       which are ignored, as libkrun or crun documents them.
- Q-3  Networking: the networking modes libkrun documents (socket
       impersonation, virtio-net through a userspace stack, none) and
       what podman's `--network=none` produces inside a krun guest.
- Q-4  Guest kernel: whether the guest runs the kernel bundled by
       libkrunfw, so that `uname -r` inside reports that kernel rather
       than the host's; the libkrunfw kernel version at its current
       release; and any documented way for a workload to prove it runs in
       a VM.
- Q-5  Versions: the current releases of libkrun, libkrunfw and crun at
       the run date; the package versions of `crun-krun`, `libkrun` and
       `libkrunfw` in the Fedora release MiOS builds on; and whether a
       libkrun 2.0 release exists and what its release notes say about
       ABI or API compatibility with 1.x.
- Q-6  Start-up and footprint: any start-up time or memory figure that
       libkrun or crun publishes, with its method and hardware; the
       documented defaults and controls for guest vCPUs and memory.
       If none is published, mark the start-up claim `UNVERIFIED` and set
       `requires_live_measurement`.
- Q-7  Threat model: what libkrun documents about its isolation goal and
       security boundary (whether it targets untrusted code, whether the
       VMM shares the container's security context), which host features
       it requires or refuses (nested virtualization, specific
       architectures), and any published advisories against libkrun or
       crun's krun handler.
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
      "name": "mios_krun_microvm_sandbox",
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
              "KRUN_WHERE_KVM_ELSE_CRUN",
              "HARDENED_CRUN_ONLY",
              "OTHER_VM_RUNTIME",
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
