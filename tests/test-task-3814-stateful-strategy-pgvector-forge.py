#!/usr/bin/env python3
"""task 3814: [k3s.stateful.*] records the pgvector/forge data choice; a drain
plan derived from it must restore (pin) or promote (replicate) accordingly."""
import copy, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def check(cfg):
    """Return a list of problems with cfg['k3s']['stateful']."""
    st = cfg.get("k3s", {}).get("stateful", {})
    errs = []
    if int(st.get("replicate_min_good_nodes", 0)) < 3:
        errs.append("replicate_min_good_nodes < 3")
    if st.get("block_storage", "") != "":
        errs.append("block_storage set before task_933")
    for name, t in st.items():
        if not isinstance(t, dict):
            continue
        if t.get("service") not in cfg.get("services", {}):
            errs.append(f"{name}: unknown service")
        if t.get("data") not in ("pin", "replicate"):
            errs.append(f"{name}: bad data")
        if t.get("backup_target") != "other-blade" or int(t.get("backup_keep", 0)) < 1:
            errs.append(f"{name}: backup not off-Blade")
        if not str(t.get("state_path", "")).startswith(("/var/", "/srv/")):
            errs.append(f"{name}: state_path")
        if name in cfg.get("k3s", {}).get("workloads", {}):
            errs.append(f"{name}: also a workload")
    return errs


def drain_action(t, good_nodes, need):
    """What a drain of the node holding t does."""
    if t["data"] == "replicate" and good_nodes >= need:
        return "promote"
    return "restore"


class Stateful(unittest.TestCase):
    def test_declared(self):
        st = SSOT["k3s"]["stateful"]
        for n in ("pgvector", "forge"):
            self.assertEqual(st[n]["data"], "pin")
        self.assertEqual(check(SSOT), [])

    def test_drain_matches_choice(self):
        st = SSOT["k3s"]["stateful"]
        need = st["replicate_min_good_nodes"]
        for n in ("pgvector", "forge"):
            self.assertEqual(drain_action(st[n], 2, need), st[n]["on_drain"])
        rep = dict(st["pgvector"], data="replicate")
        self.assertEqual(drain_action(rep, 3, need), "promote")
        self.assertEqual(drain_action(rep, 2, need), "restore")

    def test_negative(self):
        for path, val in (
            (("pgvector", "data"), "maybe"),
            (("pgvector", "backup_target"), "same-blade"),
            (("forge", "service"), "nope"),
            (("forge", "state_path"), "/tmp/x"),
        ):
            c = copy.deepcopy(SSOT)
            c["k3s"]["stateful"][path[0]][path[1]] = val
            self.assertNotEqual(check(c), [], path)
        c = copy.deepcopy(SSOT)
        c["k3s"]["stateful"]["replicate_min_good_nodes"] = 2
        self.assertNotEqual(check(c), [])
        c = copy.deepcopy(SSOT)
        c["k3s"]["workloads"]["pgvector"] = {}
        self.assertNotEqual(check(c), [])


if __name__ == "__main__":
    unittest.main()
