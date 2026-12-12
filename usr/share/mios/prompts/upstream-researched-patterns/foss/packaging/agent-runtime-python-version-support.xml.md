<!-- AI-hint: Primary-source prompt for when the gateway agent runtime MiOS bakes from
     upstream's default branch accepts the Python minor version CI's machine-os image
     ships, so the exempted code-server bake suite can return to the unit tier and
     [ci].max_exempt_suites back to 6.
     AI-related: usr/share/mios/mios.toml [ci.exempt] [drift.generated_ceilings] [ai].hermes_agent_ref [ci.python], automation/72-hermes-agent.sh, tests/test-code-server-bake.py, .prompts/README.md -->
<context>
Operator ruling (MiOS #198, squash-merged as `af155aba`) moved
`tests/test-code-server-bake.py` from `[ci.tiers].unit` to `[ci.exempt]`:
the agent runtime MiOS bakes (installed by `automation/72-hermes-agent.sh`
with `pip install git+<repo>@<ref>`) declares `requires-python >=3.11,<3.14`,
while CI's `ghcr.io/mios-developer/machine-os:6.2` image ships Python 3.15,
so the suite's import proof cannot install it. `[ci].max_exempt_suites` rose
6 -> 7 through an itemised `[drift.generated_ceilings]` entry whose stated
exit condition is "once Hermes supports 3.15". MiOS deliberately tracks the
runtime's default branch (`hermes_agent_ref = "main"`, with an explicit
"Do NOT pin to a tag/SHA" rule), so the question is what upstream's default
branch and releases declare today, and what blocks a wider bound. Separately,
MiOS's own image packages `python3.13`; whether 3.13 stays inside the
declared range is the same upstream fact.
</context>

<role>You are MiOS-Runtime-Compat-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from the agent runtime's own source
repository (its packaging metadata, lockfile, CI matrix, issues and pull
requests), its published releases, the Python Package Index entries of its
blocking dependencies, and the CPython release schedule, each at a named
version or commit. Then decide whether the exempted suite can return to the
unit tier, and name the exact SSOT keys and files that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS commit `af155aba` (#198): the exemption and the ceiling raise.
- MiOS `usr/share/mios/mios.toml` at `8e80b355`: lines 11250-11254
  (`hermes_agent_repo`, `hermes_agent_ref = "main"`, the do-not-pin rule);
  line 22935 (`ci.max_exempt_suites` ceiling entry and its exit condition);
  line 24938 (the `[ci.exempt]` reason for `tests/test-code-server-bake.py`);
  line 24381 (`[ci.python]` image `ghcr.io/mios-developer/machine-os:6.2`);
  line 12029 (`python3.13` in the image package set).
- MiOS `automation/72-hermes-agent.sh` at `8e80b355`: lines 16-17
  (repo and ref defaults); lines 141-142 (clone of the ref).
- MiOS `tests/test-code-server-bake.py` at `8e80b355`: line 615 (asserts the
  installer reports `Python >=3.11,<3.14`).
</provenance>

<inputs>
<runtime_repository>{{hermes_agent_repo_from_mios_toml}}</runtime_repository>
<runtime_ref_tracked>main</runtime_ref_tracked>
<ci_image>ghcr.io/mios-developer/machine-os:6.2</ci_image>
<ci_python_minor>{{python_minor_in_ci_image_or_unknown}}</ci_python_minor>
<image_python_minor>3.13</image_python_minor>
<mios_revision>{{mios_short_sha}}</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Declared range: the `requires-python` value in the runtime's
       packaging metadata on its default branch at a named commit, and in
       its latest tagged release; when the upper bound was last changed and
       by which commit.
- Q-2  Blockers: which dependencies (with their own `requires-python` and
       wheel availability on PyPI at named versions) or code paths the
       upstream issue tracker, pull requests or commit messages name as the
       reason for the `<3.14` bound; whether any open pull request widens it.
- Q-3  Upstream CI: the Python versions in the runtime's own CI test matrix
       on the default branch; whether 3.14 or 3.15 is tested, allowed to
       fail, or absent.
- Q-4  Interpreter facts: the CPython release status of 3.13, 3.14 and 3.15
       at the run date (from the CPython release schedule PEPs), and which
       Python minor the `machine-os:6.2` image actually ships, read from its
       published package manifest or image metadata.
- Q-5  Exit condition: whether the ceiling entry's condition ("Hermes
       supports 3.15") is met today; if not, the earliest upstream signal
       (milestone, issue, release plan) that would meet it. If no source
       states one, mark it `UNVERIFIED`.
</questions>

<rules>
- PRIMARY SOURCES ONLY: the upstream project's own source repository at a
  named tag or commit, its own documentation, release notes and tag
  metadata, the package index or registry that publishes the artifact, and
  standards texts (PEPs). A blog post, forum answer, mirror, AI summary, or
  another model's report is NOT a source.
- EXACT VERSIONS: every claim names the version, tag, commit, or digest it
  was read at. "Latest" is not a version; resolve it to a tag or commit.
- EVERY CLAIM CARRIES a URL, a locator, a badge (`VERIFIED`,
  `PARTIALLY_VERIFIED`, `UNVERIFIED`, `CONTRADICTED`) and a confidence
  (`high`, `medium`, `low`). A claim with no primary source is `UNVERIFIED`
  with confidence `low`.
- NEVER INVENT versions, commits, issue or PR numbers, release dates, or
  dependency names. Copy them from the source or mark the question
  `UNVERIFIED`.
- SEPARATE DOCUMENTED FROM MEASURED: whether the install actually succeeds on
  3.15 needs a live attempt; set `requires_live_measurement` and describe the
  probe in `unknowns`.
- RESPECT MiOS POLICY: MiOS tracks the runtime's default branch and forbids
  pinning it; do not recommend a pin, an `--ignore-requires-python` install
  (the suite asserts it is absent), or deleting the suite. Never raise a
  ceiling or shrink a test to make a count pass.
- MiOS LAW 5: recommendations route AI traffic through `MIOS_AI_ENDPOINT` and
  add no vendor-cloud AI endpoint to a shipped MiOS file. Laws 7 and 12 also
  bind every `mios_changes` entry: no literal that belongs in `mios.toml`,
  bake-not-fetch with degrade-open boot.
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
      "name": "mios_agent_runtime_python_support",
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
                  "description": "true when documents cannot settle the question and an install attempt on a real interpreter is still needed."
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
              "RETURN_SUITE_TO_UNIT_TIER",
              "KEEP_EXEMPT_WATCH",
              "RUN_SUITE_ON_SUPPORTED_INTERPRETER"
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
