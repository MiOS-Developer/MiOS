#!/usr/bin/env python3
"""task 268 (ADDR-05): no retired port number in shipped units / Quadlets.

Sweeps usr/lib/systemd/system/** and usr/share/containers/systemd/** against
[docs].retired_ports from usr/share/mios/mios.toml (no allowlist), and checks
the three generated units carry the lines their [units.*] tables define.
Run: python3 tests/test-task-268-retired-ports-units.py
"""
import re
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TREES = ("usr/lib/systemd/system", "usr/share/containers/systemd")
TOML = ROOT / "usr/share/mios/mios.toml"


def load():
    with open(TOML, "rb") as f:
        return tomllib.load(f)


def retired():
    return [int(p) for p in load()["docs"]["retired_ports"]]


def scan(ports, root=ROOT):
    pat = re.compile(r"(?<![\w.])(%s)(?![\w.])" % "|".join(map(str, ports)))
    found = {}
    for tree in TREES:
        base = root / tree
        for p in sorted(base.rglob("*")) if base.is_dir() else []:
            if not p.is_file():
                continue
            rel = p.relative_to(root).as_posix()
            for line in p.read_text(errors="replace").splitlines():
                for m in pat.finditer(line):
                    k = (rel, int(m.group(1)))
                    found[k] = found.get(k, 0) + 1
    return found


class RetiredPortsUnits(unittest.TestCase):
    def test_tree_has_no_retired_port(self):
        self.assertEqual(scan(retired()), {})

    def test_negative_planted_port_is_found(self):
        with tempfile.TemporaryDirectory() as d:
            t = Path(d) / TREES[1]
            t.mkdir(parents=True)
            (t / "x.container").write_text("Label=u=http://localhost:8432/v1\nPublishPort=18432:1\n")
            self.assertEqual(scan([8432], Path(d)), {(TREES[1] + "/x.container", 8432): 1})

    def test_retired_list_nonempty(self):
        self.assertIn(8432, retired())

    def _unit(self, name):
        return (ROOT / "usr/lib/systemd/system" / name).read_text()

    def test_units_match_toml_tables(self):
        u = load()["units"]
        pipe = u["mios-agent-pipe.service"]["Service"]["Environment"]
        text = self._unit("mios-agent-pipe.service")
        line = next(e for e in pipe if e.startswith("MIOS_KV_PAGING_HINTS="))
        self.assertIn("Environment=" + line + "\n", text)
        self.assertNotIn(":-11450", line)
        for name, sect, key in (("mios-daemon.service", "Service", "comment_1"),
                                ("mios-opencode-gateway.service", "Unit", "comment_2")):
            want = [l for l in u[name][sect][key].splitlines() if "127.0.0.1:" in l or "endpoint (" in l]
            self.assertTrue(want, name)
            for l in want:
                self.assertIn(l, self._unit(name).splitlines(), name)


if __name__ == "__main__":
    unittest.main(verbosity=2)
