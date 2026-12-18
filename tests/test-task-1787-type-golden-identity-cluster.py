#!/usr/bin/env python3
"""task 1787: typed errors, models, fail-closed gate and golden vectors for identity/."""
import base64, os, subprocess, sys, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AP = ROOT / "usr/lib/mios/agent-pipe"
sys.path.insert(0, str(AP))

from mios_pipe.identity import principal as P  # noqa: E402
from mios_pipe.identity.crl import CRL  # noqa: E402
from mios_pipe.identity.reputation import PeerReputation  # noqa: E402

GOLD_SIG = "5yegKwdXcmt75LXMXyKQ1dmA2v1iacsQDEMTaeL5NR/G/I/xPw5l0hX1uIYBBuOH1TtULmxAy2TDNqfLM1DrDg=="
GOLD_HASH = "sha256:974e8a192749cfab35cd21978cc357976c8acd9ef65bc9c4e466b4b831fac203"
GOLD_TEXT = "8f434346648f6b96df89dda901c5176b10a6d83961dd3c1ac88b59b2dc327aa4"


class Identity(unittest.TestCase):
    def test_typed_models_and_gate(self):
        from mios_pipe.identity import errors as E, models as M
        crl = CRL(["bad", "kid-bad"])
        ok = M.Principal(principal_id="p1", not_after=200.0)
        self.assertIs(M.require_trusted(ok, crl, 100.0, {"p1"}), ok)
        cases = [
            (None, E.UnknownPrincipalError),
            (M.Principal(principal_id="zz"), E.UnknownPrincipalError),
            (M.Principal(principal_id="bad"), E.RevokedPrincipalError),
            (M.Principal(principal_id="p1", kid="kid-bad"), E.RevokedPrincipalError),
            (M.Principal(principal_id="p1", not_after=100.0), E.ExpiredPrincipalError),
        ]
        for pr, exc in cases:
            with self.assertRaises(exc):
                M.require_trusted(pr, crl, 100.0, {"p1", "bad"})
        for exc in (E.RevokedPrincipalError, E.ExpiredPrincipalError, E.UnknownPrincipalError):
            self.assertTrue(issubclass(exc, E.IdentityError))
        with self.assertRaises(Exception):
            M.Principal(principal_id="")

    def test_crl_strict_fails_closed(self):
        from mios_pipe.identity.errors import MalformedCRLError
        with self.assertRaises(MalformedCRLError):
            CRL.load("garbage", strict=True)
        self.assertEqual(len(CRL.load({"revoked": ["a", "b"]}, strict=True)), 2)

    def test_golden_signature_and_tamper(self):
        from cryptography.hazmat.primitives import serialization
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        k = Ed25519PrivateKey.from_private_bytes(bytes(range(32)))
        msg = b"a\nts\nn\nsha256:x"
        self.assertEqual(base64.b64encode(k.sign(msg)).decode(), GOLD_SIG)
        self.assertEqual(P._passport_op_hash("a2a_delegation", {"b": 1, "a": "x"}), GOLD_HASH)
        self.assertEqual(P.text_digest("hi"), GOLD_TEXT)
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "a").mkdir()
            (Path(d) / "a" / "public.key").write_bytes(k.public_key().public_bytes(
                serialization.Encoding.PEM, serialization.PublicFormat.SubjectPublicKeyInfo))
            P.configure(passport_key_dir=d)
            P._passport_pub_cache.clear()
            env = {"agent": "a", "ts": "ts", "nonce": "n", "op_hash": "sha256:x", "sig": GOLD_SIG}
            self.assertEqual(P._passport_verify(env), (True, "ok"))
            self.assertEqual(P._passport_verify({**env, "nonce": "m"}), (False, "invalid_signature"))
            self.assertEqual(P._passport_verify({**env, "agent": "zz"})[1], "no_public_key:zz")

    def test_reputation_golden(self):
        r = PeerReputation()
        for ok in (True, True, True, False):
            r.record("p", ok)
        self.assertAlmostEqual(r.score("p"), 4 / 6 - 0.15, places=9)
        self.assertEqual(r.score("none"), 0.5)
        from mios_pipe.identity.models import ReputationScore
        ReputationScore(**r.rows()[0], score=r.score("p"))
        with self.assertRaises(Exception):
            ReputationScore(peer_id="p", ok=0, bad=0, streak_bad=0, score=1.5)

    def test_mypy_strict(self):
        res = subprocess.run([sys.executable, "-m", "mypy", "--strict", "mios_pipe/identity"],
                             cwd=AP, capture_output=True, text=True)
        self.assertEqual(res.returncode, 0, res.stdout)


if __name__ == "__main__":
    unittest.main()
