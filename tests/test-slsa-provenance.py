#!/usr/bin/env python3
# AI-hint: Two-sided cryptographic Cosign DSSE and fail-closed SLSA v1 provenance verification tests (UP-01).
# AI-doc: usr/share/doc/mios/manual/sec.md
"""Real synthetic Cosign keypair positive and negative canaries for slsa_provenance.py."""

from __future__ import annotations

import base64
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
TARGET = ROOT / "usr" / "libexec" / "mios" / "sec" / "slsa_provenance.py"

SPEC = importlib.util.spec_from_file_location("slsa_provenance", str(TARGET))
assert SPEC is not None and SPEC.loader is not None
S = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = S
SPEC.loader.exec_module(S)

REAL_COMMIT = "1937e32514cde02d15b4e9b8bfe5d6c658a2e358"
OTHER_COMMIT = "3a5a2f7589361d1e26775ac58e23ed45b7e90593"
BUILDER_ID = "https://github.com/mios-developer/MiOS/.github/workflows/build.yml@refs/heads/main"
SOURCE_URI = "https://github.com/mios-developer/MiOS"


class RealCosignProvenanceTests(unittest.TestCase):
    """Positive and negative canaries using real synthetic Cosign keypairs (no production keys)."""

    @classmethod
    def setUpClass(cls):
        cls.cosign = shutil.which("cosign")
        if not cls.cosign:
            raise unittest.SkipTest("cosign binary not installed on host")
        cls.key_dir = tempfile.TemporaryDirectory(prefix="mios-test-cosign-keys-")
        env = dict(os.environ, COSIGN_PASSWORD="")
        cls.good_prefix = Path(cls.key_dir.name) / "trusted"
        cls.wrong_prefix = Path(cls.key_dir.name) / "untrusted"
        subprocess.run(
            [cls.cosign, "generate-key-pair", "--output-key-prefix", str(cls.good_prefix)],
            env=env, check=True, capture_output=True,
        )
        subprocess.run(
            [cls.cosign, "generate-key-pair", "--output-key-prefix", str(cls.wrong_prefix)],
            env=env, check=True, capture_output=True,
        )
        cls.good_key = Path(f"{cls.good_prefix}.key")
        cls.good_pub = Path(f"{cls.good_prefix}.pub")
        cls.wrong_key = Path(f"{cls.wrong_prefix}.key")
        cls.wrong_pub = Path(f"{cls.wrong_prefix}.pub")

    @classmethod
    def tearDownClass(cls):
        if hasattr(cls, "key_dir"):
            cls.key_dir.cleanup()

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-test-slsa-up01-")
        self.tmp_path = Path(self.tmp.name)
        self.artifact = self.tmp_path / "mios-bootc.raw"
        self.artifact.write_bytes(b"mios-verified-release-payload-v1\n")
        self.policy = S.ProvenancePolicy(
            source_uri=SOURCE_URI,
            source_commit=REAL_COMMIT,
            builder_id=BUILDER_ID,
        )
        self.engine = S.SlsaProvenanceEngine(mock=False, dry_run=False)
        self._old_pw = os.environ.get("COSIGN_PASSWORD")
        os.environ["COSIGN_PASSWORD"] = ""

    def tearDown(self):
        if self._old_pw is None:
            os.environ.pop("COSIGN_PASSWORD", None)
        else:
            os.environ["COSIGN_PASSWORD"] = self._old_pw
        self.tmp.cleanup()

    def _sign_fixture(self, *, key: Path | None = None, builder: str = BUILDER_ID,
                      source: str = SOURCE_URI, commit: str = REAL_COMMIT) -> Path:
        stmt = self.engine.generate_statement(
            artifact_path=str(self.artifact),
            builder_id=builder,
            source_repo=source,
            commit_sha=commit,
        )
        envelope = self.engine.sign_envelope(
            stmt,
            key_path=str(key or self.good_key),
            artifact_path=str(self.artifact),
        )
        env_file = self.tmp_path / "attestation.dsse.json"
        env_file.write_text(json.dumps(envelope, indent=2), encoding="utf-8")
        return env_file

    def _run_cli(self, argv: list[str]) -> tuple[int, dict]:
        buf = io.StringIO()
        with patch.object(sys, "argv", ["slsa_provenance.py", *argv]), patch.object(sys, "stdout", buf):
            rc = S.main()
        return rc, json.loads(buf.getvalue())

    def test_positive_real_cosign_signed_release_verifies_via_api_and_cli(self):
        env_file = self._sign_fixture()
        res = self.engine.verify_release_file(
            str(self.artifact), str(env_file), self.policy, pubkey_path=str(self.good_pub)
        )
        self.assertTrue(res["valid"])
        self.assertTrue(res["authenticated"])
        self.assertTrue(res["permitted_for_release"])
        self.assertFalse(res["mock"])
        self.assertFalse(res["published"])
        self.assertEqual(res["commit"], REAL_COMMIT)

        rc, cli_out = self._run_cli([
            "--verify",
            "--artifact", str(self.artifact),
            "--provenance-file", str(env_file),
            "--pubkey", str(self.good_pub),
            "--builder-id", BUILDER_ID,
            "--source-repo", SOURCE_URI,
            "--commit", REAL_COMMIT,
            "--json",
        ])
        self.assertEqual(rc, 0)
        self.assertEqual(cli_out["status"], "pass")
        self.assertTrue(cli_out["authenticated"])
        self.assertTrue(cli_out["permitted_for_release"])

    def test_negative_cli_bypass_without_provenance_file_or_with_mock_fails_closed(self):
        # Mandatory regression for the historical CLI bypass (no provenance file + --mock).
        rc, out = self._run_cli([
            "--verify",
            "--artifact", str(self.artifact),
            "--pubkey", str(self.good_pub),
            "--builder-id", BUILDER_ID,
            "--source-repo", SOURCE_URI,
            "--commit", REAL_COMMIT,
            "--mock",
            "--json",
        ])
        self.assertEqual(rc, 1)
        self.assertEqual(out["status"], "fail")
        self.assertFalse(out["permitted_for_release"])

        env_file = self._sign_fixture()
        for flag in ("--mock", "--dry-run"):
            rc_sim, out_sim = self._run_cli([
                "--verify",
                "--artifact", str(self.artifact),
                "--provenance-file", str(env_file),
                "--pubkey", str(self.good_pub),
                "--builder-id", BUILDER_ID,
                "--source-repo", SOURCE_URI,
                "--commit", REAL_COMMIT,
                flag,
                "--json",
            ])
            self.assertEqual(rc_sim, 1)
            self.assertFalse(out_sim["permitted_for_release"])

    def test_negative_cli_unsigned_statement_or_forged_dsse_rejected_before_claims(self):
        # Raw unsigned statement passed to --verify MUST be rejected.
        raw_stmt = self.engine.generate_statement(
            str(self.artifact), BUILDER_ID, SOURCE_URI, REAL_COMMIT
        )
        unsigned_file = self.tmp_path / "unsigned.json"
        unsigned_file.write_text(json.dumps(raw_stmt), encoding="utf-8")
        rc, out = self._run_cli([
            "--verify",
            "--artifact", str(self.artifact),
            "--provenance-file", str(unsigned_file),
            "--pubkey", str(self.good_pub),
            "--builder-id", BUILDER_ID,
            "--source-repo", SOURCE_URI,
            "--commit", REAL_COMMIT,
            "--json",
        ])
        self.assertEqual(rc, 1)
        self.assertFalse(out["valid"])

        # Forged DSSE envelope with fake signature MUST fail cryptographic check.
        forged_env = {
            "payloadType": S.DSSE_IN_TOTO_PAYLOAD_TYPE,
            "payload": base64.b64encode(json.dumps(raw_stmt).encode("utf-8")).decode("ascii"),
            "signatures": [{"keyid": "forged", "sig": base64.b64encode(b"not-a-real-sig").decode("ascii")}],
        }
        forged_file = self.tmp_path / "forged.dsse.json"
        forged_file.write_text(json.dumps(forged_env), encoding="utf-8")
        rc2, out2 = self._run_cli([
            "--verify",
            "--artifact", str(self.artifact),
            "--provenance-file", str(forged_file),
            "--pubkey", str(self.good_pub),
            "--builder-id", BUILDER_ID,
            "--source-repo", SOURCE_URI,
            "--commit", REAL_COMMIT,
            "--json",
        ])
        self.assertEqual(rc2, 1)
        self.assertFalse(out2["valid"])

    def test_negative_wrong_signer_tampered_artifact_builder_source_commit_and_missing_key(self):
        # 1. Wrong signing key
        wrong_sig_file = self._sign_fixture(key=self.wrong_key)
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(wrong_sig_file), self.policy, pubkey_path=str(self.good_pub)
            )

        # 2. Tampered artifact bytes after valid signing
        valid_sig_file = self._sign_fixture()
        self.artifact.write_bytes(b"tampered-artifact-bytes\n")
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(valid_sig_file), self.policy, pubkey_path=str(self.good_pub)
            )
        self.artifact.write_bytes(b"mios-verified-release-payload-v1\n")

        # 3. Missing public key (must fail closed, no mock_slsa_key fallback)
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(valid_sig_file), self.policy,
                pubkey_path=str(self.tmp_path / "missing.pub"),
            )

        # 4. Wrong builder, wrong source, wrong commit
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(valid_sig_file),
                S.ProvenancePolicy(SOURCE_URI, REAL_COMMIT, "https://evil.example/builder"),
                pubkey_path=str(self.good_pub),
            )
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(valid_sig_file),
                S.ProvenancePolicy("https://github.com/evil/fork", REAL_COMMIT, BUILDER_ID),
                pubkey_path=str(self.good_pub),
            )
        with self.assertRaises(S.ProvenanceError):
            self.engine.verify_release_file(
                str(self.artifact), str(valid_sig_file),
                S.ProvenancePolicy(SOURCE_URI, OTHER_COMMIT, BUILDER_ID),
                pubkey_path=str(self.good_pub),
            )

    def test_negative_placeholder_commits_and_missing_or_empty_artifact_rejected(self):
        for bad_commit in ("0" * 40, "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678", "not-a-sha", ""):
            with self.subTest(bad_commit=bad_commit), self.assertRaises(S.ProvenanceError):
                S.ProvenancePolicy(SOURCE_URI, bad_commit, BUILDER_ID)

        empty_art = self.tmp_path / "empty.raw"
        empty_art.write_bytes(b"")
        with self.assertRaises(S.ProvenanceError):
            self.engine.compute_artifact_hash(str(empty_art))
        with self.assertRaises(S.ProvenanceError):
            self.engine.compute_artifact_hash(str(self.tmp_path / "does-not-exist.raw"))

        # Even mock=True engine refuses to fabricate a hash or sign/verify
        mock_engine = S.SlsaProvenanceEngine(mock=True)
        with self.assertRaises(S.ProvenanceError):
            mock_engine.compute_artifact_hash(str(self.tmp_path / "does-not-exist.raw"))
        self.assertFalse(mock_engine.verify_envelope({"payload": "e30=", "signatures": [{"sig": "x"}]}, artifact_path=str(self.artifact)))


if __name__ == "__main__":
    unittest.main(verbosity=2)
