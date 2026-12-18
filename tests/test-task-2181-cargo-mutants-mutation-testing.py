#!/usr/bin/env python3
"""task_2181: [ci.mutants] config + shrink-only survivor budget."""
import subprocess, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def check(cfg, base_budget=None):
    """Return a list of problems with a [ci.mutants] table."""
    p = []
    m = cfg.get("ci", {}).get("mutants")
    if not m:
        return ["missing [ci.mutants]"]
    if m.get("per_pr") is not False:
        p.append("mutants must be scheduled, not per-PR")
    if not str(m.get("schedule_cron", "")).strip():
        p.append("no schedule_cron")
    b = m.get("max_survivors")
    if not isinstance(b, int) or isinstance(b, bool) or b < 0:
        p.append("max_survivors must be a non-negative int")
    elif base_budget is not None and b > base_budget:
        p.append(f"budget grew {base_budget} -> {b} (shrink-only)")
    names = {c.get("package") for c in m.get("crates", [])}
    for need in ("mios-resolver", "miosd"):
        if need not in names:
            p.append(f"crate {need} not covered")
    return p


def base_budget():
    for ref in ("origin/main", "HEAD"):
        r = subprocess.run(["git", "show", f"{ref}:usr/share/mios/mios.toml"],
                           cwd=ROOT, capture_output=True)
        if r.returncode == 0:
            return tomllib.loads(r.stdout.decode()).get("ci", {}).get("mutants", {}).get("max_survivors")
    return None


class T(unittest.TestCase):
    def cfg(self):
        return tomllib.loads(TOML.read_text())

    def test_config_valid_and_shrink_only(self):
        self.assertEqual(check(self.cfg(), base_budget()), [])

    def test_negatives(self):
        good = self.cfg()
        import copy
        c = copy.deepcopy(good); c["ci"]["mutants"]["per_pr"] = True
        self.assertTrue(check(c))
        c = copy.deepcopy(good); c["ci"]["mutants"]["crates"] = c["ci"]["mutants"]["crates"][:1]
        self.assertTrue(check(c))
        c = copy.deepcopy(good); c["ci"]["mutants"]["max_survivors"] = -1
        self.assertTrue(check(c))
        c = copy.deepcopy(good); c["ci"]["mutants"]["max_survivors"] += 1
        self.assertTrue(any("shrink" in x for x in check(c, good["ci"]["mutants"]["max_survivors"])))
        self.assertTrue(check({}))


if __name__ == "__main__":
    unittest.main()
