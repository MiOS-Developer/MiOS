#!/usr/bin/env python3
"""Task 3532: every Law 8 registry row names a consumer validator and the gate runs it."""
import copy
import glob
import os
import shutil
import sys
import tempfile
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.join(ROOT, "tools"))
import projection_consumers as pc  # noqa: E402  (absent on the unchanged base)

with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
    REG = tomllib.load(f)["laws"]["projection_registry"]


def scratch_root(reg):
    """Copy every consumer path of the registry into a scratch root."""
    tmp = tempfile.mkdtemp(prefix="mios-3532-")
    for s in reg["surfaces"]:
        for pat in s.get("consumer_paths", []):
            for src in glob.glob(os.path.join(ROOT, pat)):
                dst = os.path.join(tmp, os.path.relpath(src, ROOT))
                os.makedirs(os.path.dirname(dst), exist_ok=True)
                if os.path.isdir(src):
                    shutil.copytree(src, dst, dirs_exist_ok=True)
                else:
                    shutil.copy(src, dst)
    return tmp


class ConsumerLeg(unittest.TestCase):
    def setUp(self):
        self.tmp = scratch_root(REG)
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_real_registry_is_clean(self):
        found, _ = pc.check(self.tmp, REG)
        self.assertEqual(found, [])

    def test_consumers_declared(self):
        named = [s for s in REG["surfaces"] if s.get("consumer")]
        self.assertGreaterEqual(len(named), 8)
        for name in ("nft", "quadlet", "containers-policy"):
            self.assertIn(name, REG["consumers"])

    def test_policy_enum_rejects_insecure_accept_everything(self):
        p = os.path.join(self.tmp, "usr/lib/containers/policy.json")
        text = open(p).read()
        self.assertIn("insecureAcceptAnything", text)
        open(p, "w").write(text.replace("insecureAcceptAnything", "insecureAcceptEverything"))
        found, _ = pc.check(self.tmp, REG)
        self.assertTrue(any("containers-policy" in x and "policy.json" in x for x in found), found)

    def test_quadlet_unknown_key_rejected(self):
        if not os.path.exists(REG["consumers"]["quadlet"]["argv"][0]):
            self.skipTest("quadlet generator not installed")
        d = os.path.join(self.tmp, "usr/share/containers/systemd")
        with open(os.path.join(d, "zz-neg.container"), "w") as f:
            f.write("[Container]\nImage=x\nBogusKey=1\n")
        found, _ = pc.check(self.tmp, REG)
        self.assertTrue(any("quadlet" in x and "check_pod_quadlets" in x for x in found), found)

    def test_row_without_consumer_is_a_finding(self):
        reg = copy.deepcopy(REG)
        reg["surfaces"][0].pop("consumer", None)
        reg["consumer_exempt"] = []
        found, _ = pc.check(self.tmp, reg)
        self.assertTrue(any("names no `consumer`" in x for x in found))

    def test_exempt_ceiling_and_unknown_consumer(self):
        reg = copy.deepcopy(REG)
        reg["max_consumer_exempt"] = 0
        reg["surfaces"][0]["consumer"] = "no-such-consumer"
        found, _ = pc.check(self.tmp, reg)
        self.assertTrue(any("ceiling" in x for x in found))
        self.assertTrue(any("no-such-consumer" in x for x in found))

    def test_json_parse_rejects_broken_output(self):
        p = os.path.join(self.tmp, "usr/share/mios/pipe-boundaries.manifest.json")
        open(p, "w").write("{broken")
        found, _ = pc.check(self.tmp, REG)
        self.assertTrue(any("json-parse" in x and "check_pipe_boundaries" in x for x in found), found)


if __name__ == "__main__":
    unittest.main()
