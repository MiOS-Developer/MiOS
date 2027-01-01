<!-- AI-hint: Primary-source prompt for whether the RomM container image MiOS digest-pins
     carries an upstream-published signature or build-provenance attestation that MiOS can
     verify, so the mios-gen live-deploy gate that refuses every RomM digest as "unverified"
     can name a concrete verification contract instead.
     AI-related: tools/native/mios-gen/src/k3s.rs validate_romm_policy valid_romm_digest is_romm_placeholder_digest ROMM_PLACEHOLDER_DIGEST, tools/native/mios-gen/src/main.rs, .prompts/README.md -->
<context>
MiOS commit `c0f22a9b0` (2026-12-26) added a RomM policy gate to the
`mios-gen` k3s generator. With `require_verified_digest` set, the gate
refuses every RomM image, even a well-formed `@sha256:` pin, with "RomM
image digest is syntactically pinned but unverified: no authoritative image
provenance/signature verification contract exists; live deployment is
blocked". The image MiOS pins is `ghcr.io/rommapp/romm` (RomM, AGPL-3.0).
The question is whether the RomM project publishes a verifiable signature
(for example a Sigstore/cosign signature, keyless or key-based) or a build
provenance attestation (for example SLSA provenance or a registry-attached
attestation) for its release images, what identity and issuer a verifier
must pin, and which release digests carry it, so MiOS can replace the
blanket refusal with a named, checkable contract or record why it stays
blocked.
</context>

<role>You are MiOS-Image-Provenance-Researcher. Verify; do not speculate.</role>

<task>
Answer every question in `<questions>` from the RomM project's own source
repository (its release and container build workflows at a named commit),
its release notes and tags, the registry that publishes
`ghcr.io/rommapp/romm` (manifests, referrers and attached artifacts read
through the registry API at a named digest), and the specification texts
for whichever signature or attestation format it uses. Then decide whether
MiOS can adopt a signature contract, an attestation contract, or must keep
the gate blocked, and name the exact files and SSOT keys that change.
</task>

<provenance>
Raised by, at these revisions (re-read before relying on them):
- MiOS commit `c0f22a9b0`: introduced the unverified-digest refusal.
- MiOS `tools/native/mios-gen/src/k3s.rs` at `d0876c5d`: lines 1247-1248
  (`ROMM_PLACEHOLDER_DIGEST`); lines 1250-1254 (`is_romm_placeholder_digest`);
  lines 1256-1262 (`valid_romm_digest`); lines 1379-1412
  (`validate_romm_policy`, the `require_verified_digest` branch and its
  refusal message); line 2347 (the test fixture image
  `ghcr.io/rommapp/romm@sha256:...`).
</provenance>

<inputs>
<image>ghcr.io/rommapp/romm</image>
<license_expected>AGPL-3.0-only or AGPL-3.0-or-later</license_expected>
<mios_revision>d0876c5d</mios_revision>
<run_date>{{run_date_iso8601}}</run_date>
<prior_report>{{prior_report_or_none}}</prior_report>
</inputs>

<questions>
- Q-1  Signatures: whether the newest stable RomM release image (resolve the
       tag to a digest) has a signature attached in the registry (cosign
       `.sig` tag or an OCI referrer), read from the registry API; its
       format, and whether it is keyless (certificate identity plus OIDC
       issuer) or key-based (public key location).
- Q-2  Attestations: whether that digest carries a build provenance or SBOM
       attestation (SLSA provenance, in-toto statement, or a
       registry-attached attestation), its predicate type, and the builder
       identity it names.
- Q-3  Upstream build: the workflow file and step in the RomM repository,
       at a named commit, that signs or attests the image, or the absence
       of one; whether signing covers every release tag or only some.
- Q-4  Verifier contract: the exact identity, issuer, key or predicate a
       verifier must pin to accept a RomM image, stated as inputs to an
       open verification tool, and whether the same contract holds for the
       previous two releases.
- Q-5  Exit condition: whether MiOS can replace the blanket refusal in
       `validate_romm_policy` with this contract today; if not, the reason
       to record beside the gate, and the upstream signal that would lift it
       (for example an open issue or pull request about image signing, with
       its identifier and state, or `UNVERIFIED`).
</questions>

<rules>
- PRIMARY SOURCES ONLY: the upstream project's own source repository at a
  named tag or commit, its own documentation, release notes and tag
  metadata, the registry that publishes the artifact, and specification
  texts. A blog post, forum answer, mirror, AI summary, or another model's
  report is NOT a source.
- EXACT VERSIONS: every claim names the version, tag, commit, or digest it
  was read at. "Latest" is not a version; resolve it to a digest.
- EVERY CLAIM CARRIES a URL, a locator, a badge (`VERIFIED`,
  `PARTIALLY_VERIFIED`, `UNVERIFIED`, `CONTRADICTED`) and a confidence
  (`high`, `medium`, `low`). A claim with no primary source is `UNVERIFIED`
  with confidence `low`.
- NEVER INVENT versions, tags, digests, identities, issuers, issue or PR
  numbers, or release dates. Copy them from the source or mark the question
  `UNVERIFIED`.
- SEPARATE DOCUMENTED FROM MEASURED: a signature that verifies against a
  real digest needs a live run of a verifier; set
  `requires_live_measurement` and describe the probe in `unknowns`.
- RESPECT MiOS POLICY: digest pins stay; every literal (identity, issuer,
  key reference, digest) belongs in `mios.toml` (Law 7), and images are
  baked, not fetched at boot (Law 12). Recommend no third-party rebuild,
  re-signing or mirror of the image, and no weakening of the gate to a
  syntax-only check.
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
      "name": "mios_romm_image_provenance_contract",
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
                  "description": "true when documents cannot settle the question and a live signature or attestation verification against a real digest is still needed."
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
              "ADOPT_UPSTREAM_SIGNATURE_CONTRACT",
              "ADOPT_UPSTREAM_ATTESTATION_CONTRACT",
              "KEEP_BLOCKED_DOCUMENT_REASON"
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
