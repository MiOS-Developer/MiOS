#!/usr/bin/env python3
# AI-hint: Fail-closed in-toto SLSA v1 build provenance attestation generator and Cosign DSSE verifier.
# AI-related: usr/libexec/mios/mios-cosign-publish, tests/test-slsa-provenance.py, usr/share/doc/mios/manual/sec.md
"""
MiOS Fail-Closed in-toto SLSA v1 Build Provenance Generator and Verifier.

Generates in-toto SLSA v1 provenance statements (https://slsa.dev/provenance/v1),
signs blob attestations into DSSE envelopes using MiOS's existing Cosign binary,
and cryptographically verifies DSSE envelopes before evaluating any statement claim.
No custom HMAC signing, no implicit mock-key fallback, and no placeholder commits.
"""

from __future__ import annotations

import argparse
import base64
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Any, Dict, List, Optional, Protocol

IN_TOTO_STATEMENT_TYPE = "https://in-toto.io/Statement/v1"
IN_TOTO_STATEMENT_TYPES = frozenset({
    "https://in-toto.io/Statement/v1",
    "https://in-toto.io/Statement/v0.1",
})
SLSA_PROVENANCE_V1 = "https://slsa.dev/provenance/v1"
DSSE_IN_TOTO_PAYLOAD_TYPE = "application/vnd.in-toto+json"
_PLACEHOLDER_COMMITS = frozenset({
    "0" * 40,
    "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
})
_COMMIT_SHA_RE = re.compile(r"^[0-9a-f]{40}$")
_SHA256_RE = re.compile(r"^[0-9a-f]{64}$")


class ProvenanceError(ValueError):
    """Fail-closed error raised when release provenance cannot be authenticated or verified."""


def _validate_commit_sha(commit_sha: Optional[str]) -> str:
    if (
        not isinstance(commit_sha, str)
        or not _COMMIT_SHA_RE.fullmatch(commit_sha)
        or commit_sha in _PLACEHOLDER_COMMITS
    ):
        raise ProvenanceError("explicit non-placeholder 40-hex source commit SHA required")
    return commit_sha


def _validate_nonempty_uri(value: Optional[str], field_name: str) -> str:
    if not isinstance(value, str) or not value.strip():
        raise ProvenanceError(f"explicit {field_name} URI required")
    return value.strip()


def _readable_nonempty_file(path: Path) -> bool:
    try:
        if not path.is_file() or path.stat().st_size <= 0:
            return False
        with path.open("rb") as handle:
            return bool(handle.read(1))
    except OSError:
        return False


def _normalize_source_uri(uri: str) -> str:
    return uri.removeprefix("git+").rstrip("/")


@dataclass(frozen=True)
class ProvenancePolicy:
    """Explicit trusted source, commit, and builder policy for release verification."""

    source_uri: str
    source_commit: str
    builder_id: str

    def __post_init__(self) -> None:
        _validate_nonempty_uri(self.source_uri, "source_uri")
        _validate_commit_sha(self.source_commit)
        _validate_nonempty_uri(self.builder_id, "builder_id")


class TrustedVerifier(Protocol):
    """Cryptographic verifier interface: returns authenticated statement bytes or raises."""

    def verified_statement(self, envelope: bytes, artifact: Path) -> bytes:
        """Authenticate the DSSE envelope for `artifact` and return raw Statement JSON bytes."""
        ...


class CosignBlobVerifier:
    """Authenticates DSSE in-toto SLSA v1 blob attestations via MiOS's installed Cosign binary."""

    def __init__(
        self,
        pubkey_path: Path,
        *,
        cosign_bin: Optional[str] = None,
        offline_key_mode: bool = True,
    ) -> None:
        self.pubkey_path = Path(pubkey_path)
        self.cosign_bin = cosign_bin
        self.offline_key_mode = offline_key_mode

    def _resolve_cosign(self) -> str:
        resolved = self.cosign_bin or shutil.which("cosign")
        if not resolved or not os.path.isfile(resolved) or not os.access(resolved, os.X_OK):
            raise ProvenanceError("cosign binary is unavailable; cannot authenticate provenance")
        return resolved

    def verified_statement(self, envelope: bytes, artifact: Path) -> bytes:
        if not isinstance(envelope, (bytes, bytearray)) or not envelope:
            raise ProvenanceError("non-empty DSSE attestation envelope required")
        if not _readable_nonempty_file(self.pubkey_path):
            raise ProvenanceError("trusted public verification key must be a readable non-empty file")
        if not _readable_nonempty_file(artifact):
            raise ProvenanceError("real non-empty artifact required for cryptographic verification")

        try:
            parsed_env = json.loads(bytes(envelope).decode("utf-8"))
        except (UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ProvenanceError("malformed DSSE envelope JSON") from exc

        if (
            not isinstance(parsed_env, dict)
            or parsed_env.get("payloadType") != DSSE_IN_TOTO_PAYLOAD_TYPE
            or not isinstance(parsed_env.get("payload"), str)
            or not parsed_env["payload"].strip()
            or not isinstance(parsed_env.get("signatures"), list)
            or not parsed_env["signatures"]
        ):
            raise ProvenanceError("unsigned or malformed DSSE envelope")

        cosign = self._resolve_cosign()
        with tempfile.TemporaryDirectory(prefix="mios-cosign-verify-") as tmpdir:
            env_path = Path(tmpdir) / "attestation.dsse.json"
            env_path.write_bytes(bytes(envelope))
            os.chmod(env_path, 0o600)

            cmd = [
                cosign,
                "verify-blob-attestation",
                "--key",
                str(self.pubkey_path),
                "--signature",
                str(env_path),
                "--type",
                "slsaprovenance1",
                "--check-claims=true",
            ]
            if self.offline_key_mode:
                cmd.extend(["--insecure-ignore-tlog=true", "--insecure-ignore-sct=true"])
            cmd.append(str(artifact))

            try:
                proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
            except (OSError, subprocess.SubprocessError) as exc:
                raise ProvenanceError("cosign verify-blob-attestation failed to execute") from exc

            if proc.returncode != 0:
                raise ProvenanceError(
                    f"cosign verify-blob-attestation rejected envelope (exit {proc.returncode})"
                )

        try:
            return base64.b64decode(parsed_env["payload"], validate=True)
        except Exception as exc:
            raise ProvenanceError("verified DSSE envelope payload failed base64 decoding") from exc


def compute_file_sha256(artifact: Path) -> str:
    """Compute SHA-256 hex digest of a real non-empty artifact file."""
    if not _readable_nonempty_file(artifact):
        raise ProvenanceError(f"real non-empty artifact required: {artifact}")
    hasher = hashlib.sha256()
    with artifact.open("rb") as stream:
        while chunk := stream.read(65536):
            hasher.update(chunk)
    return hasher.hexdigest()


def verify_release(
    artifact: Path,
    envelope: bytes,
    policy: ProvenancePolicy,
    verifier: Optional[TrustedVerifier],
    *,
    mock: bool = False,
    dry_run: bool = False,
) -> Dict[str, Any]:
    """Cryptographically authenticate a DSSE provenance envelope before checking claims.

    Fail-closed contract:
    - Rejects mock, dry-run, missing/empty artifact, missing/empty envelope, or missing verifier.
    - Authenticates `envelope` via `verifier.verified_statement(...)` BEFORE parsing claims.
    - Enforces unambiguous subject name + actual SHA-256 match, trusted builder ID, and
      exact resolved source URI + non-placeholder 40-hex commit SHA.
    """
    if mock or dry_run:
        raise ProvenanceError("mock or dry-run mode cannot authorize release verification")
    if verifier is None:
        raise ProvenanceError("trusted cryptographic verifier required")
    if not isinstance(envelope, (bytes, bytearray)) or not envelope:
        raise ProvenanceError("release provenance envelope required")

    artifact_path = Path(artifact)
    actual_digest = compute_file_sha256(artifact_path)

    # 1. Authenticate envelope cryptographically before inspecting any statement claims.
    statement_bytes = verifier.verified_statement(bytes(envelope), artifact_path)
    try:
        statement = json.loads(statement_bytes.decode("utf-8"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise ProvenanceError("authenticated statement is not valid UTF-8 JSON") from exc

    if not isinstance(statement, dict):
        raise ProvenanceError("authenticated statement must be a JSON object")

    # 2. Semantic validation on authenticated statement only.
    if statement.get("_type") not in IN_TOTO_STATEMENT_TYPES:
        raise ProvenanceError(f"unsupported statement _type: {statement.get('_type')!r}")
    if statement.get("predicateType") != SLSA_PROVENANCE_V1:
        raise ProvenanceError(f"unsupported predicateType: {statement.get('predicateType')!r}")

    subjects = statement.get("subject")
    if not isinstance(subjects, list) or not subjects:
        raise ProvenanceError("statement has no subject entries")
    matched_subjects = [
        s for s in subjects
        if isinstance(s, dict) and s.get("name") == artifact_path.name
    ]
    if len(matched_subjects) != 1:
        raise ProvenanceError("artifact subject missing or ambiguous")
    subject_digest = (matched_subjects[0].get("digest") or {}).get("sha256")
    if (
        not isinstance(subject_digest, str)
        or not _SHA256_RE.fullmatch(subject_digest.lower())
        or subject_digest.lower() != actual_digest.lower()
    ):
        raise ProvenanceError("artifact SHA-256 mismatch against authenticated subject")

    predicate = statement.get("predicate")
    if not isinstance(predicate, dict):
        raise ProvenanceError("statement predicate must be an object")

    builder_id = (
        (predicate.get("runDetails") or {}).get("builder") or {}
    ).get("id")
    if builder_id != policy.builder_id:
        raise ProvenanceError("untrusted or mismatched builder identity")

    build_def = predicate.get("buildDefinition") or {}
    if not isinstance(build_def, dict):
        raise ProvenanceError("predicate buildDefinition must be an object")

    resolved_deps = build_def.get("resolvedDependencies")
    if not isinstance(resolved_deps, list) or not resolved_deps:
        raise ProvenanceError("predicate missing resolvedDependencies")

    expected_norm_uri = _normalize_source_uri(policy.source_uri)
    matched_sources = [
        dep for dep in resolved_deps
        if isinstance(dep, dict)
        and isinstance(dep.get("uri"), str)
        and _normalize_source_uri(dep["uri"]) == expected_norm_uri
    ]
    if len(matched_sources) != 1:
        raise ProvenanceError("resolved source dependency missing or ambiguous")

    resolved_commit = (matched_sources[0].get("digest") or {}).get("sha1")
    if resolved_commit != policy.source_commit:
        raise ProvenanceError("resolved source commit mismatch")

    ext_source = (build_def.get("externalParameters") or {}).get("source")
    if isinstance(ext_source, dict):
        ext_uri = ext_source.get("uri")
        ext_commit = (ext_source.get("digest") or {}).get("sha1")
        if ext_uri is not None and _normalize_source_uri(str(ext_uri)) != expected_norm_uri:
            raise ProvenanceError("externalParameters source URI contradicts trusted policy")
        if ext_commit is not None and ext_commit != policy.source_commit:
            raise ProvenanceError("externalParameters source commit contradicts trusted policy")

    return {
        "valid": True,
        "authenticated": True,
        "permitted_for_release": True,
        "subject": artifact_path.name,
        "sha256": actual_digest,
        "builder": builder_id,
        "source": policy.source_uri,
        "commit": policy.source_commit,
        "digest_matched": True,
        "mock": False,
        "published": False,
    }


class SlsaProvenanceEngine:
    """Generates in-toto SLSA v1 statements and signs/verifies DSSE envelopes via Cosign."""

    def __init__(
        self,
        mock: bool = False,
        dry_run: bool = False,
        *,
        cosign_bin: Optional[str] = None,
        offline_key_mode: bool = True,
    ) -> None:
        self.mock = bool(mock)
        self.dry_run = bool(dry_run)
        self.cosign_bin = cosign_bin
        self.offline_key_mode = offline_key_mode

    def compute_artifact_hash(self, artifact_path: str) -> str:
        """Calculate SHA-256 hex digest of an existing non-empty artifact file."""
        return compute_file_sha256(Path(artifact_path))

    def generate_statement(
        self,
        artifact_path: str,
        builder_id: str,
        source_repo: str,
        commit_sha: str,
        materials: Optional[List[Dict[str, Any]]] = None,
    ) -> Dict[str, Any]:
        """Generate an unsigned in-toto SLSA v1 provenance statement from real inputs."""
        if self.mock or self.dry_run:
            raise ProvenanceError("mock or dry-run provenance statement generation is disallowed")
        policy = ProvenancePolicy(
            source_uri=source_repo,
            source_commit=commit_sha,
            builder_id=builder_id,
        )
        artifact = Path(artifact_path)
        digest_hex = compute_file_sha256(artifact)
        timestamp = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())

        resolved_dependencies = materials or [
            {
                "uri": policy.source_uri,
                "digest": {"sha1": policy.source_commit},
            }
        ]

        return {
            "_type": IN_TOTO_STATEMENT_TYPE,
            "subject": [
                {
                    "name": artifact.name,
                    "digest": {"sha256": digest_hex},
                }
            ],
            "predicateType": SLSA_PROVENANCE_V1,
            "predicate": {
                "buildDefinition": {
                    "buildType": "https://mios.dev/builds/bootc-bib/v1",
                    "externalParameters": {
                        "source": {
                            "uri": policy.source_uri,
                            "digest": {"sha1": policy.source_commit},
                        },
                        "entryPoint": "tools/build-mios.sh",
                    },
                    "internalParameters": {
                        "architecture": "x86_64",
                    },
                    "resolvedDependencies": resolved_dependencies,
                },
                "runDetails": {
                    "builder": {"id": policy.builder_id},
                    "metadata": {
                        "invocationId": f"mios-build-{hashlib.sha256(timestamp.encode()).hexdigest()[:16]}",
                        "startedOn": timestamp,
                        "finishedOn": timestamp,
                    },
                    "byproducts": [],
                },
            },
        }

    def sign_envelope(
        self,
        statement: Dict[str, Any],
        key_path: str = "/etc/pki/containers/cosign.key",
        *,
        artifact_path: Optional[str] = None,
    ) -> Dict[str, Any]:
        """Sign an in-toto SLSA v1 attestation into a DSSE envelope using Cosign."""
        if self.mock or self.dry_run:
            raise ProvenanceError("mock or dry-run signing cannot produce release proof")
        if not artifact_path:
            raise ProvenanceError("artifact_path is required to sign a Cosign blob attestation")
        artifact = Path(artifact_path)
        if not _readable_nonempty_file(artifact):
            raise ProvenanceError(f"real non-empty artifact required for signing: {artifact}")
        key_file = Path(key_path)
        if not _readable_nonempty_file(key_file):
            raise ProvenanceError("signing key must be a readable non-empty file")
        predicate = statement.get("predicate") if isinstance(statement, dict) else None
        if not isinstance(predicate, dict):
            raise ProvenanceError("statement must contain a predicate object")

        cosign = self.cosign_bin or shutil.which("cosign")
        if not cosign or not os.path.isfile(cosign) or not os.access(cosign, os.X_OK):
            raise ProvenanceError("cosign binary is unavailable; cannot sign provenance")

        with tempfile.TemporaryDirectory(prefix="mios-cosign-sign-") as tmpdir:
            pred_path = Path(tmpdir) / "predicate.json"
            sig_path = Path(tmpdir) / "attestation.dsse.json"
            pred_path.write_text(json.dumps(predicate), encoding="utf-8")
            cmd = [
                cosign,
                "attest-blob",
                "--key",
                str(key_file),
                "--predicate",
                str(pred_path),
                "--type",
                "slsaprovenance1",
                "--output-signature",
                str(sig_path),
                "--tlog-upload=false",
                "--yes",
                str(artifact),
            ]
            try:
                proc = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
            except (OSError, subprocess.SubprocessError) as exc:
                raise ProvenanceError("cosign attest-blob failed to execute") from exc
            if proc.returncode != 0 or not _readable_nonempty_file(sig_path):
                raise ProvenanceError(f"cosign attest-blob failed (exit {proc.returncode})")
            return json.loads(sig_path.read_text(encoding="utf-8"))

    def verify_envelope(
        self,
        signed_envelope: Dict[str, Any],
        pubkey_path: str = "/etc/pki/containers/cosign.pub",
        *,
        artifact_path: Optional[str] = None,
    ) -> bool:
        """Cryptographically verify a DSSE envelope via Cosign (fail-closed)."""
        if self.mock or self.dry_run or not artifact_path or not isinstance(signed_envelope, dict):
            return False
        verifier = CosignBlobVerifier(
            Path(pubkey_path),
            cosign_bin=self.cosign_bin,
            offline_key_mode=self.offline_key_mode,
        )
        try:
            verifier.verified_statement(json.dumps(signed_envelope).encode("utf-8"), Path(artifact_path))
            return True
        except ProvenanceError:
            return False

    def verify_release_file(
        self,
        artifact_path: str,
        provenance_file: str,
        policy: ProvenancePolicy,
        pubkey_path: str = "/etc/pki/containers/cosign.pub",
        *,
        verifier: Optional[TrustedVerifier] = None,
    ) -> Dict[str, Any]:
        """Load a signed DSSE provenance file and verify it fail-closed against `policy`."""
        prov_path = Path(provenance_file)
        if not _readable_nonempty_file(prov_path):
            raise ProvenanceError(f"signed provenance file missing or empty: {prov_path}")
        envelope_bytes = prov_path.read_bytes()
        active_verifier = verifier or CosignBlobVerifier(
            Path(pubkey_path),
            cosign_bin=self.cosign_bin,
            offline_key_mode=self.offline_key_mode,
        )
        return verify_release(
            Path(artifact_path),
            envelope_bytes,
            policy,
            active_verifier,
            mock=self.mock,
            dry_run=self.dry_run,
        )


def main() -> int:
    parser = argparse.ArgumentParser(
        description="MiOS Fail-Closed in-toto SLSA v1 Provenance Generator & Cosign Verifier"
    )
    parser.add_argument("--generate", action="store_true", help="Generate SLSA v1 statement")
    parser.add_argument("--verify", action="store_true", help="Cryptographically verify signed DSSE provenance")
    parser.add_argument("--artifact", required=True, help="Path to real non-empty artifact file")
    parser.add_argument("--provenance-file", help="Path to signed DSSE provenance JSON file (required for --verify)")
    parser.add_argument("--builder-id", required=True, help="Trusted builder identity URI")
    parser.add_argument("--source-repo", required=True, help="Trusted source repository URI")
    parser.add_argument("--commit", required=True, help="Resolved 40-hex source commit SHA")
    parser.add_argument("--output", help="Output file path for generated statement/envelope")
    parser.add_argument("--sign", action="store_true", help="Sign generated attestation into DSSE envelope via Cosign")
    parser.add_argument("--key", default="/etc/pki/containers/cosign.key", help="Cosign signing key path")
    parser.add_argument("--pubkey", default="/etc/pki/containers/cosign.pub", help="Cosign public key path for verification")
    parser.add_argument("--mock", action="store_true", help="Rejected for release verification and signing")
    parser.add_argument("--dry-run", action="store_true", help="Rejected for release verification and signing")
    parser.add_argument("--json", action="store_true", help="Format output as JSON dictionary")

    args = parser.parse_args()
    engine = SlsaProvenanceEngine(mock=args.mock, dry_run=args.dry_run)
    result: Dict[str, Any] = {"status": "fail", "valid": False, "permitted_for_release": False, "mock": args.mock, "published": False}

    try:
        policy = ProvenancePolicy(
            source_uri=args.source_repo,
            source_commit=args.commit,
            builder_id=args.builder_id,
        )
        if args.verify:
            if not args.provenance_file:
                raise ProvenanceError("--provenance-file is required in --verify mode")
            ver_info = engine.verify_release_file(
                artifact_path=args.artifact,
                provenance_file=args.provenance_file,
                policy=policy,
                pubkey_path=args.pubkey,
            )
            result.update({"status": "pass", "action": "verify", **ver_info})
        elif args.generate:
            stmt = engine.generate_statement(
                artifact_path=args.artifact,
                builder_id=policy.builder_id,
                source_repo=policy.source_uri,
                commit_sha=policy.source_commit,
            )
            payload_out: Dict[str, Any] = stmt
            if args.sign:
                payload_out = engine.sign_envelope(
                    stmt,
                    key_path=args.key,
                    artifact_path=args.artifact,
                )
            if args.output:
                Path(args.output).write_text(json.dumps(payload_out, indent=2), encoding="utf-8")
            result.update({
                "status": "pass",
                "valid": True,
                "action": "generate",
                "signed": bool(args.sign),
                "statement": payload_out,
            })
        else:
            raise ProvenanceError("specify --generate or --verify")

        if args.json:
            print(json.dumps(result, indent=2))
        else:
            print(f"[+] SLSA Provenance Verifier: status={result.get('status')}")
        return 0 if result.get("status") == "pass" else 1

    except Exception as exc:
        err = {
            "status": "fail",
            "valid": False,
            "permitted_for_release": False,
            "error": str(exc),
            "mock": args.mock,
            "published": False,
        }
        if args.json:
            print(json.dumps(err, indent=2))
        else:
            print(f"[-] Error: {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
