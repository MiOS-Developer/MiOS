<!-- AI-hint: Primary-source prompt for rechunking the MiOS bootc image: the flags and
     format versions of rpm-ostree's chunked-OCI builder, how layer assignments
     are kept stable against the previous image, what the user.component xattr
     means and to which tool, and the status of the other rechunkers MiOS names.
     AI-related: automation/build/rechunk.sh, .github/workflows/mios-ci.yml, usr/share/mios/mios.toml [build] [converge.image], docs/research/upstream-prior-art-gaps-2026-10.md, tasks.jsonl task_3557, .prompts/README.md -->
<context>
Rechunking splits a bootc image into many content-grouped layers so that an
update downloads only what changed. Task task_3557 (pending) asks for one
rechunk recipe that pulls the previous published image, rechunks to the same
name, sets `user.component` xattrs during the bake, and fails closed on the
main branch. The tree has three disagreeing definitions today. The build
script, disabled by default, calls an `experimental` subcommand with format
version 1, a layer ceiling and a digest as its source, and sets the xattrs
after rechunking, one of them on a `/var` path. The CI workflow calls the
non-experimental spelling with format version 2, no layer ceiling and a
`containers-storage:` source, falls back to a second tool that does take a
ceiling, pulls no previous image, and publishes the un-rechunked image when
both fail. The SSOT attributes the layer ceiling to a third tool, and a
second table carries its own enable flag and format version. Which tool,
spelling, format version and reuse mechanism are current are upstream facts;
MiOS must not collapse the recipes until they are settled.
</context>

<role>You are MiOS-Rechunk-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from rpm-ostree's source,
documentation and release notes, bootc and its base-image tooling, and the
repositories of the other rechunkers MiOS names, each at a named tag. Then
decide which rechunker MiOS should standardize on, and name the exact SSOT
keys, scripts and CI steps that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS `automation/build/rechunk.sh` at `3119cea`: lines 7-12 (disabled unless
  `MIOS_CONVERGE_IMAGE_RECHUNK_ENABLE` is true); lines 17-22 (layer ceiling
  read from `[build].rechunk_max_layers`, default 67); lines 34-38
  (`rpm-ostree experimental compose build-chunked-oci --bootc
  --format-version=1 --max-layers=... --from=<digest> --output
  containers-storage:...`); lines 41-43 (`setfattr -n user.component` on two
  `/usr` paths and one `/var` path, after the rechunk).
- MiOS `.github/workflows/mios-ci.yml` at `3119cea`: lines 435-473
  (`rpm-ostree compose build-chunked-oci --bootc --format-version=2
  --from=containers-storage:...` with no layer ceiling; fallback
  `/usr/libexec/bootc-base-imagectl rechunk --max-layers`; strict on pull
  requests, degrade-open on main; no previous image pulled).
- MiOS `usr/share/mios/mios.toml` at `3119cea`: line 14584
  (`rechunk_max_layers = 67`, commented as the ceiling of a third rechunker);
  lines 18974-18975 (`[converge.image] rechunk_enable = false`,
  `rechunk_format_version = 1`); line 22414 (the ceiling described as an
  operator-tunable budget).
- MiOS `tasks.jsonl` at `3119cea`: line 3557 (task_3557, pending).
- MiOS `docs/research/upstream-prior-art-gaps-2026-10.md` at `3119cea`:
  line 230 (claims: the chunked-OCI builder reuses layers only against the
  previous image; a content-based chunker keys on `user.component`); lines
  318-321 (not verified: whether rpm-ostree accepts a `containers-storage:`
  source, whether the base-image tool exists in the base image, the
  content-based chunker's current release).
</provenance>

<inputs>
<rechunker>{{rpm_ostree_project}}</rechunker>
<rechunker_version_on_base>{{rpm_ostree_version_or_unknown}}</rechunker_version_on_base>
<bootc_version_on_base>{{bootc_version_or_unknown}}</bootc_version_on_base>
<base_image>{{base_image_ref_from_mios_toml}}</base_image>
<layer_ceiling_in_tree>67</layer_ceiling_in_tree>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Command surface: at the current rpm-ostree release, is
       `build-chunked-oci` under `compose` or under `experimental compose`
       (and since which release); its documented flags (`--bootc`,
       `--format-version`, `--max-layers`, `--from`, `--output`, any
       reference-image flag); which transports `--from` and `--output`
       accept; and what privileges or execution context (inside the image
       being chunked, or outside it) it requires.
- Q-2  Format versions: what `--format-version` 1 and 2 each mean, which is
       the default, whether bootc and rpm-ostree clients on older hosts can
       consume each, and whether the version is recorded in the image.
- Q-3  Layer reuse: the documented mechanism that keeps layer assignments
       stable from one build to the next (a previous-image or previous-
       manifest input, or metadata embedded in the published image), what
       the builder reads from the previous image, and what happens when no
       previous image is given.
- Q-4  Component xattr: which rechunker reads `user.component` (or any
       other xattr or label) to group files; its exact semantics; whether
       xattrs set in a Containerfile `RUN` survive into the layers the
       rechunker reads; and whether content under `/var` in a bootc image
       is included in the chunked layers at all.
- Q-5  Base-image tool: which package ships `bootc-base-imagectl`, its
       `rechunk` subcommand's flags, whether it wraps `build-chunked-oci`,
       and which Fedora-based bootc base images include it.
- Q-6  Other rechunkers: the maintenance status, latest release and any
       documented successor of the standalone rechunk action MiOS's SSOT
       comment names, and the project home, latest release and stability
       statement of the content-based chunker the brief names.
- Q-7  Layer ceiling: the documented default and maximum `--max-layers`
       for each tool, and any documented layer-count limit in
       containers/storage, the OCI image specification or bootc that bounds
       the ceiling.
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
      "name": "mios_chunked_oci_rechunk_recipe",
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
              "RPM_OSTREE_CHUNKED_OCI",
              "BASE_IMAGECTL_RECHUNK",
              "CONTENT_BASED_CHUNKER",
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
