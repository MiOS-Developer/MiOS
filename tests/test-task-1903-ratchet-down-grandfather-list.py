#!/usr/bin/env python3
# AI-hint: Task 1903 ratchet test: 20 systemd units left the conformance grandfather list and still satisfy [templates.systemd-unit].
# AI-related: usr/share/mios/templates/conformance-grandfathered.list, usr/libexec/mios/check-template-conformance
import os
import re
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIST = os.path.join(ROOT, "usr/share/mios/templates/conformance-grandfathered.list")
BASE_UNITS = 72  # service entries on the base tree
TRANCHE = 20

RATCHETED = """hermes-dashboard hermes-worker-firstboot hermes-worker k3s mios-additionalimagestores-perms
mios-adguard-firstboot mios-agent-pipe mios-agents mios-ai-firstboot mios-aios-refresh mios-boot-diag
mios-bootc-switch mios-cdi-detect mios-ceph-bootstrap mios-copy-build-log mios-cpu-isolate
mios-cron-director mios-daemon mios-dashboard-issue mios-embed-backfill""".split()
PATHS = [f"usr/lib/systemd/system/{n}.service" for n in RATCHETED]


def conforms(text):
    head = text.splitlines()[:8]
    if not any(l.startswith("# AI-hint:") for l in head):
        return False
    idx = [text.find(m) for m in ("[Unit]", "[Service]", "[Install]")]
    return min(idx) >= 0 and idx == sorted(idx)


class Ratchet(unittest.TestCase):
    def listed(self):
        with open(LIST, encoding="utf-8") as f:
            return {l.strip() for l in f if l.strip()}

    def test_tranche_removed_from_list(self):
        self.assertEqual(len(PATHS), TRANCHE)
        self.assertEqual(self.listed() & set(PATHS), set())

    def test_list_strictly_shorter(self):
        units = [p for p in self.listed() if p.startswith("usr/lib/systemd/system/")]
        self.assertLessEqual(len(units), BASE_UNITS - TRANCHE)

    def test_units_conform(self):
        for p in PATHS:
            with open(os.path.join(ROOT, p), encoding="utf-8") as f:
                self.assertTrue(conforms(f.read()), p)

    def test_ceiling_still_zero(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), encoding="utf-8") as f:
            self.assertRegex(f.read(), r"(?m)^max_unconforming\s*=\s*0\s*$")

    def test_negative_conformance_cases(self):
        self.assertFalse(conforms("[Unit]\n[Service]\n[Install]\n"))  # no header
        self.assertFalse(conforms("# AI-hint: x\n[Unit]\n[Install]\n[Service]\n"))  # misordered
        self.assertFalse(conforms("# AI-hint: x\n[Unit]\n[Service]\n"))  # no Install


if __name__ == "__main__":
    unittest.main()
