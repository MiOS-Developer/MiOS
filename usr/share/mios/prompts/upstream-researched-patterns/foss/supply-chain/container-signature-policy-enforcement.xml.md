<!-- AI-hint: Primary-source prompt for container signature enforcement on MiOS hosts:
     where containers/image reads its trust policy, which sigstore signature
     formats it can see, what the current signing-tool release line writes by
     default, whether bootc enforces the policy, and how a renamed image
     namespace interacts with signed identities.
     AI-related: usr/share/mios/mios.toml [security.sigstore] [security.cosign], usr/lib/containers/policy.json, usr/lib/containers/registries.d/, automation/49-cosign-policy.sh, .github/workflows/mios-ci.yml, docs/research/upstream-prior-art-gaps-2026-10.md, tasks.jsonl task_3536, .prompts/README.md -->
<context>
Task task_3536 (pending, P0) requires every published MiOS image to be
signed by digest with one MiOS key plus a backup, and every installed host
to refuse an unsigned image in the MiOS namespace through a shipped
`policy.json` of type `sigstoreSigned`. The tree already renders that policy
from `[security.sigstore]`, installs it into `/etc/containers` only during an
image build, and turns on sigstore attachments for the namespace in
`registries.d`. The signing side does not match it yet: the CI workflow
installs the signing tool through a floating installer major, sets an
experimental-mode variable, and signs every pushed tag keylessly, by tag,
not by digest and not with the key the policy trusts. The build pins the
signing tool to its v2 channel. A MiOS research brief claims, without a
primary source for each point, that the v3 line writes signatures that
podman and bootc cannot see and that keyless identities cannot be expressed
in the policy. A second policy key (`[security.cosign].policy_mode`) is read
by nothing. The policy also names a second namespace because the publisher
was renamed. MiOS must not enable enforcement, move the signing-tool pin, or
switch signing modes until these facts are settled: a wrong choice either
ships hosts that refuse every update or hosts that verify nothing.
</context>

<role>You are MiOS-SignaturePolicy-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from the containers/image library's
documentation and source (the `containers-policy.json(5)` and
`containers-registries.d(5)` manuals), the signing tool's release notes and
documentation, the sigstore bundle specification, and bootc's documentation
and source, each at a named tag. Then decide which signing and verification
model MiOS should adopt for its own namespace, and name the exact SSOT keys,
files and CI steps that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS `tasks.jsonl` at `3119cea`: line 3536 (task_3536, pending: key-based
  signing by digest on both publishers; the shipped policy enforces
  `sigstoreSigned` for the MiOS namespace; validated with
  `podman image trust show`).
- MiOS `usr/share/mios/mios.toml` at `3119cea`: lines 3934-3968
  (`[security.sigstore]`: `cosign_major = 2`, a comment that
  "containers/image never reads /usr/lib/containers", default
  `policy_mode = "insecureAcceptAnything"`, two `[[security.sigstore.scopes]]`
  for the current and the transferred namespace, both `sigstoreSigned` with
  two `key_paths` and `signed_identity = "matchRepository"`); lines 1434-1435
  (`[security.cosign] policy_mode = "matchRepository"`, a second key).
- MiOS `usr/lib/containers/policy.json` at `3119cea`: lines 1-35 (the rendered
  policy: `keyPaths` list, `signedIdentity` `matchRepository`).
- MiOS `usr/lib/containers/registries.d/ghcr.io-mios-dev.yaml` at `3119cea`:
  line 5, and `usr/lib/containers/registries.d/ghcr.io.yaml` line 4
  (`use-sigstore-attachments: true`).
- MiOS `automation/49-cosign-policy.sh` at `3119cea`: lines 17-32 (installs
  the newest release of the `cosign_major` channel, checksum-verified);
  lines 108-126 (copies the policy and `registries.d` into `/etc/containers`
  only inside an image build, on the stated ground that containers/image never
  reads `/usr/lib/containers`).
- MiOS `.github/workflows/mios-ci.yml` at `3119cea`: lines 517-537 and 690-706
  (signing-tool installer at a floating major, `COSIGN_EXPERIMENTAL: '1'`,
  keyless `cosign sign --yes "$tag"` for every pushed tag).
- MiOS `docs/research/upstream-prior-art-gaps-2026-10.md` at `3119cea`:
  lines 62-67 (claims: the policy search path, the valid requirement types,
  the keyless block needs an e-mail subject, the v3 line writes OCI-referrer
  bundles that podman and bootc cannot see, and an upstream issue is still
  open); lines 314-317 (listed as not verified from a primary source).
- MiOS `usr/share/doc/mios/upstream/bootc.md` at `3119cea`: line 137
  (`--enforce-container-sigpolicy` is the inverse of a no-op flag) and
  `automation/lib/agreements-banner.sh` line 71 (verification is opt-in via
  `bootc switch --enforce-container-sigpolicy`).
</provenance>

<inputs>
<policy_library>{{containers_image_project}}</policy_library>
<policy_library_version_on_base>{{containers_image_version_or_unknown}}</policy_library_version_on_base>
<signing_tool>{{signing_tool_project}}</signing_tool>
<signing_tool_channel_in_tree>2</signing_tool_channel_in_tree>
<bootc_version_on_base>{{bootc_version_or_unknown}}</bootc_version_on_base>
<image_namespace>{{mios_image_namespace}}</image_namespace>
<transferred_namespace>{{mios_transferred_namespace}}</transferred_namespace>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Policy search path: from which paths, in which order, do
       containers/image, podman, skopeo and bootc's container import read
       `policy.json` and `registries.d` for a root process and for a
       rootless user? State whether `/usr/share/containers` or
       `/usr/lib/containers` is ever consulted, and whether a policy in
       `/etc/containers` written at image build time is what a booted
       bootc host reads after the `/etc` three-way merge.
- Q-2  Requirement types: the complete list of valid requirement `type`
       values; the fields of `sigstoreSigned` (`keyPath`, `keyPaths`,
       `keyData`, the keyless `fulcio` block and its subject fields, the
       transparency-log key fields, `pki`), the first release that
       accepts `keyPaths`; and whether a CI workload identity (a
       certificate subject that is a URI, not an e-mail) can be expressed.
- Q-3  Signature storage: where containers/image looks for sigstore
       signatures when `use-sigstore-attachments` is true (the tag naming
       scheme), whether any released version reads signatures stored as
       OCI 1.1 referrers or in the sigstore bundle format, and the state
       of any upstream tracker for that support (cite a tracker number
       only if read from the tracker).
- Q-4  Signing-tool release line: the current stable tags of the v2 and
       v3 lines at the run date; the v2 line's documented support status;
       which v3 change altered the default signature storage or format,
       and the documented flag or configuration that keeps signing in the
       format containers/image reads; whether `COSIGN_EXPERIMENTAL` still
       has any effect; and which signing-tool version the floating
       installer major installs by default.
- Q-5  bootc enforcement: does `bootc upgrade` or `bootc switch` verify
       against the host's `policy.json` by default; what
       `--enforce-container-sigpolicy` changes; whether the policy of the
       booted deployment or of the target image is applied; and whether
       `bootc install` honors a policy at install time.
- Q-6  Renamed namespace: with `signedIdentity` `matchRepository`, does a
       signature created for one repository validate when the same digest
       is pulled under the transferred repository name? Name the
       documented identity types (`matchRepoDigestOrExact`,
       `exactRepository`, `remapIdentity`, ...) that cover a rename, with
       their semantics.
- Q-7  Consumer validation: what `podman image trust show` prints for a
       `sigstoreSigned` scope, whether it or skopeo checks that every
       `keyPaths` file exists and parses, and the documented way to prove a
       policy refuses an unsigned image and accepts a signed one without
       changing the host.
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
      "name": "mios_container_signature_policy_enforcement",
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
              "KEY_SIGNED_LEGACY_ATTACHMENTS",
              "KEY_SIGNED_BUNDLE_REFERRERS",
              "KEYLESS_IDENTITY_POLICY",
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
