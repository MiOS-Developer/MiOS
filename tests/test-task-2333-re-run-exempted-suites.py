#!/usr/bin/env python3
# AI-hint: Task 2333 -- the exemption ceiling equals the exemption count and every non-pending exemption states why it is structural.
# AI-related: usr/share/mios/mios.toml, tools/ci-suites.py
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def audit(ci):
    """Return the violations of the task 2333 acceptance criterion."""
    exempt = ci.get("exempt") or {}
    structural = ci.get("structural") or {}
    out = []
    if int(ci.get("max_exempt_suites", -1)) != len(exempt):
        out.append(f"ceiling {ci.get('max_exempt_suites')} != {len(exempt)} exemptions")
    for path, why in exempt.items():
        pending = re.search(r"task_\d+", why) or "operator ruling" in why
        if not pending and not structural.get(path, "").strip():
            out.append(f"{path} is neither pending nor structural")
    for path in structural:
        if path not in exempt:
            out.append(f"{path} is structural but not exempt")
    return out


class ExemptCeiling(unittest.TestCase):
    def setUp(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as fh:
            self.ci = tomllib.load(fh)["ci"]

    def test_real_registry_is_clean(self):
        self.assertEqual(audit(self.ci), [])

    def test_three_structural_entries_recorded(self):
        self.assertEqual(
            sorted(self.ci["structural"]),
            ["tests/bake-smoke.sh", "tests/drift-gate-readonly.sh", "tests/drift-parity.sh"])

    def test_slack_ceiling_fails(self):
        ci = dict(self.ci, max_exempt_suites=self.ci["max_exempt_suites"] + 1)
        self.assertTrue(any("ceiling" in v for v in audit(ci)))

    def test_unexplained_exemption_fails(self):
        ci = dict(self.ci, exempt=dict(self.ci["exempt"], **{"tests/x.sh": "cannot run"}),
                  max_exempt_suites=len(self.ci["exempt"]) + 1)
        self.assertTrue(any("neither pending nor structural" in v for v in audit(ci)))

    def test_structural_without_exemption_fails(self):
        ci = dict(self.ci, structural=dict(self.ci["structural"], **{"tests/gone.sh": "x"}))
        self.assertTrue(any("not exempt" in v for v in audit(ci)))


if __name__ == "__main__":
    unittest.main()
