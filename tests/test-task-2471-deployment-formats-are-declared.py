#!/usr/bin/env python3
"""Task 2471: every [deploy.formats] entry states whether it was booted."""
import copy
import os
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PROOFS = ("booted", "unexercised")


def formats(ssot):
    return {k: v for k, v in ssot["deploy"]["formats"].items() if isinstance(v, dict)}


def violations(ssot):
    out = []
    for name, spec in sorted(formats(ssot).items()):
        proof = spec.get("boot_proof")
        if proof not in PROOFS:
            out.append("%s: boot_proof %r missing or not in %s" % (name, proof, PROOFS))
        elif proof == "unexercised" and not str(spec.get("boot_unexercised_reason", "")).strip():
            out.append("%s: unexercised with no reason" % name)
        elif proof == "booted" and spec.get("boot_unexercised_reason"):
            out.append("%s: booted but carries an unexercised reason" % name)
        if proof == "booted" and spec.get("status") != "shipping":
            out.append("%s: booted yet not shipping" % name)
    return out


class DeployFormatProof(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            cls.ssot = tomllib.load(fh)

    def test_every_declared_format_has_a_result(self):
        self.assertEqual(violations(self.ssot), [])
        self.assertGreaterEqual(len(formats(self.ssot)), 8)

    def test_build_success_alone_is_not_proof(self):
        # No format may claim "booted" unless CI actually boots it.
        enabled = self.ssot.get("ci", {}).get("artifacts", {})
        for name, spec in formats(self.ssot).items():
            if spec.get("boot_proof") == "booted":
                self.assertTrue(enabled.get(name), "%s claims booted, CI does not run it" % name)

    def test_negative_missing_result_fails(self):
        bad = copy.deepcopy(self.ssot)
        del bad["deploy"]["formats"]["wsl2"]["boot_proof"]
        self.assertTrue(violations(bad))

    def test_negative_unexercised_without_reason_fails(self):
        bad = copy.deepcopy(self.ssot)
        bad["deploy"]["formats"]["iso"]["boot_unexercised_reason"] = " "
        self.assertTrue(violations(bad))

    def test_negative_booted_but_unshipped_fails(self):
        bad = copy.deepcopy(self.ssot)
        f = bad["deploy"]["formats"]["wsl2"]
        f["boot_proof"] = "booted"
        f["boot_unexercised_reason"] = ""
        self.assertTrue(violations(bad))


if __name__ == "__main__":
    unittest.main()
