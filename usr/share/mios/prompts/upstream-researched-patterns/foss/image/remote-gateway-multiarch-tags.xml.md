<!-- AI-hint: Primary-source prompt for whether the remote-desktop gateway images MiOS
     pins at 1.6.0 (web app and protocol daemon) publish arm64 under a newer release or a
     floating tag, so the pin can move forward under the latest-upstream rule with its
     reason recorded beside it.
     AI-related: usr/share/mios/mios.toml [image.sidecars] guacamole guacd [build.bake] core list, automation/lib/globals.sh MIOS_GUACAMOLE_IMAGE MIOS_GUACD_IMAGE MIOS_BUILD_BAKE_CORE, .prompts/README.md -->
<context>
MiOS commit `31babdb0` ("pin multi-arch guacamole 1.6.0") moved the two
Apache Guacamole container images MiOS bakes, the web application
(`docker.io/guacamole/guacamole`) and the protocol daemon
(`docker.io/guacamole/guacd`), from the `latest` tag to `1.6.0`, for the
arm64 Pixel and edge nodes. MiOS's operating rule is the newest stable
upstream, with a conservative pin bumped forward on next touch unless held
for a documented reason; `mios.toml` records no reason beside these two
pins. The question is which published tags carry an arm64 image today, what
`latest` resolves to, and whether a newer release than 1.6.0 publishes both
architectures, so the pin can float again or move forward, or stay with its
reason written down.
</context>

<role>You are MiOS-Image-Tag-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from the two images' registry
manifests (manifest lists and their per-platform entries, read through the
registry API at a named digest), the Apache Guacamole project's release
notes, download pages and source repositories for its container builds, and
its issue tracker, each at a named version, tag or digest. Then decide
whether MiOS can float the tag, bump the pin, or keep it, and name the exact
SSOT keys and files that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS commit `31babdb0`: the move from `latest` to `1.6.0` for both images.
- MiOS `usr/share/mios/mios.toml` at `52d232e0`: line 17051 (`[image.sidecars]`
  `guacamole`); line 17055 (`guacd`); lines 17783-17784 (the two refs in the
  core bake list); lines 23060 and 23100 (the Quadlet `Image=` defaults).
- MiOS `automation/lib/globals.sh` at `52d232e0`: line 3827
  (`MIOS_GUACAMOLE_IMAGE`); line 3875 (`MIOS_GUACD_IMAGE`); line 927
  (`MIOS_BUILD_BAKE_CORE`).
</provenance>

<inputs>
<web_image>docker.io/guacamole/guacamole</web_image>
<daemon_image>docker.io/guacamole/guacd</daemon_image>
<pinned_tag>1.6.0</pinned_tag>
<required_platforms>linux/amd64, linux/arm64</required_platforms>
<mios_revision>52d232e0</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Tag platforms: for each image, the platforms listed in the manifest
       list of `1.6.0` and of `latest`, read from the registry API, with the
       digest of each; whether `latest` is a single-platform image or a
       manifest list.
- Q-2  Newest release: the newest stable Apache Guacamole release at the run
       date (from the project's release notes or download page) and whether
       both images publish that tag with linux/arm64 and linux/amd64.
- Q-3  Upstream build: how the project builds and publishes these images
       (the build files or CI configuration in its source repositories at a
       named commit), and whether multi-platform builds are a stated,
       ongoing practice or a one-off for some tags.
- Q-4  Known gaps: any open or recently closed issue or pull request on the
       project's tracker about missing arm64 images, with its identifier and
       state. If no source states one, mark it `UNVERIFIED`.
- Q-5  Exit condition: whether MiOS can return to a floating tag or move the
       pin forward today with both platforms covered; if not, the reason
       to record beside the pin, and the upstream signal that would lift it.
</questions>

<rules>
- PRIMARY SOURCES ONLY: the upstream project's own source repository at a
  named tag or commit, its own documentation, release notes and tag
  metadata, the package index or registry that publishes the artifact, and
  standards texts. A blog post, forum answer, mirror, AI summary, or
  another model's report is NOT a source.
- EXACT VERSIONS: every claim names the version, tag, commit, or digest it
  was read at. "Latest" is not a version; resolve it to a digest.
- EVERY CLAIM CARRIES a URL, a locator, a badge (`VERIFIED`,
  `PARTIALLY_VERIFIED`, `UNVERIFIED`, `CONTRADICTED`) and a confidence
  (`high`, `medium`, `low`). A claim with no primary source is `UNVERIFIED`
  with confidence `low`.
- NEVER INVENT versions, tags, digests, issue or PR numbers, or release
  dates. Copy them from the source or mark the question `UNVERIFIED`.
- SEPARATE DOCUMENTED FROM MEASURED: whether an image actually starts and
  serves on an arm64 host needs a live run; set `requires_live_measurement`
  and describe the probe in `unknowns`.
- RESPECT MiOS POLICY: newest stable upstream by default; a pin stays only
  with a documented reason recorded beside it in `mios.toml`. Every literal
  belongs in `mios.toml` (Law 7) and images are baked, not fetched at boot,
  with degrade-open boot (Law 12). Recommend no third-party rebuild or
  mirror of these images.
- MiOS LAW 5: recommendations add no vendor-cloud AI endpoint to a shipped
  MiOS file.
- READ ONLY: do not execute commands, authenticate to or change any service,
  or modify files. Never echo a credential or token; write `[REDACTED]`.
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
      "name": "mios_remote_gateway_multiarch_tags",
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
                    "Q-5"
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
                  "description": "true when documents cannot settle the question and a live manifest inspection or pull on a real arm64 host is still needed."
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
                          "advisory"
                        ]
                      },
                      "project": {
                        "type": "string"
                      },
                      "project_version": {
                        "type": "string",
                        "description": "Exact version, tag or commit the source describes."
                      },
                      "revision": {
                        "type": [
                          "string",
                          "null"
                        ],
                        "description": "Commit SHA or digest the locator was read at; null only when the host exposes none."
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
                  "type": "string"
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
              "FLOAT_TO_NEWEST_MULTIARCH_TAG",
              "BUMP_PIN_TO_NEWER_RELEASE",
              "KEEP_PIN_DOCUMENT_REASON"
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
