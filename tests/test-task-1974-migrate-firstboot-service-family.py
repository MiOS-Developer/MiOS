#!/usr/bin/env python3
"""Task 1974: the *-firstboot.service family carries the canonical contract in the SSOT."""
import copy, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ENV = "-/etc/mios/install.env"
FAMILY = ["mios-ai", "mios-hermes", "mios-forge", "mios-adguard", "mios-models",
          "mios-bound-images", "mios-webtools", "mios-forgejo-runner",
          "hermes-worker", "mios-swarm-pack", "mios-wsl"]
RETRY = ["mios-ai", "mios-models", "mios-bound-images"]  # sentinel-gated, timer-retried


def load():
    with open(ROOT / "usr/share/mios/mios.toml", "rb") as f:
        return tomllib.load(f)["units"]


def as_list(v):
    return v if isinstance(v, list) else [v]


def violations(units):
    out = []
    for n in FAMILY:
        svc = units.get(n + "-firstboot.service")
        if not svc:
            out.append(n + ": missing"); continue
        s = svc.get("Service", {})
        if s.get("Type") != "oneshot": out.append(n + ": Type")
        if "RemainAfterExit" not in s: out.append(n + ": RemainAfterExit")
        if ENV not in as_list(s.get("EnvironmentFile", [])): out.append(n + ": EnvironmentFile")
        sent = [c for c in as_list(svc.get("Unit", {}).get("ConditionPathExists", [])) if c.startswith("!")]
        if n in RETRY:
            t = units.get(n + "-firstboot.timer")
            if not sent: out.append(n + ": sentinel"); continue
            if not t: out.append(n + ": timer"); continue
            if s.get("RemainAfterExit") != "no": out.append(n + ": RemainAfterExit must be no for retry")
            if as_list(t["Unit"].get("ConditionPathExists", [])) != sent: out.append(n + ": timer sentinel")
            if t.get("Timer", {}).get("Unit") != n + "-firstboot.service": out.append(n + ": timer Unit")
            if "OnUnitInactiveSec" not in t.get("Timer", {}): out.append(n + ": timer cadence")
    return out


class FirstbootContract(unittest.TestCase):
    def test_ssot_satisfies_contract(self):
        self.assertEqual(violations(load()), [])

    def test_negative_missing_env(self):
        u = copy.deepcopy(load()); del u["mios-wsl-firstboot.service"]["Service"]["EnvironmentFile"]
        self.assertIn("mios-wsl: EnvironmentFile", violations(u))

    def test_negative_missing_timer(self):
        u = copy.deepcopy(load()); del u["mios-bound-images-firstboot.timer"]
        self.assertIn("mios-bound-images: timer", violations(u))

    def test_negative_timer_sentinel_mismatch(self):
        u = copy.deepcopy(load())
        u["mios-models-firstboot.timer"]["Unit"]["ConditionPathExists"] = "!/var/lib/mios/.x"
        self.assertIn("mios-models: timer sentinel", violations(u))

    def test_negative_remain_after_exit_blocks_retry(self):
        u = copy.deepcopy(load()); u["mios-ai-firstboot.service"]["Service"]["RemainAfterExit"] = "yes"
        self.assertTrue(any("RemainAfterExit must be no" in v for v in violations(u)))


if __name__ == "__main__":
    unittest.main()
