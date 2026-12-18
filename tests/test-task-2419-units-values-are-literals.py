#!/usr/bin/env python3
"""task 2419: no [units.*] value repeats a number that has a [ports] key, and
every ${MIOS_PORTS_*} a unit uses names a key that exists."""
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOML = ROOT / "usr/share/mios/mios.toml"


def strings(x, path):
    if isinstance(x, dict):
        for k, v in x.items():
            yield from strings(v, path + [k])
    elif isinstance(x, list):
        for v in x:
            yield from strings(v, path)
    elif isinstance(x, str):
        yield ".".join(path), x


def literal_ports(data):
    """(path, number, keys) for each port number repeated in a unit value."""
    by_value = {}
    for k, v in data["ports"].items():
        if isinstance(v, int) and not isinstance(v, bool) and v >= 1024:
            by_value.setdefault(v, []).append(k)
    hits = []
    for path, s in strings(data["units"], ["units"]):
        last = path.rsplit(".", 1)[-1]
        if last.startswith("comment") or last.endswith("_comment"):
            continue
        bare = re.sub(r"\$\{[^}]*\}", "", s)
        for m in re.findall(r"(?<![\w.\-/])(\d{4,5})(?![\w.])", bare):
            if int(m) in by_value:
                hits.append((path, int(m), by_value[int(m)]))
    return hits


def undefined_refs(data):
    keys = {k.upper() for k in data["ports"]}
    bad = []
    for path, s in strings(data["units"], ["units"]):
        for name in re.findall(r"\$\{MIOS_PORTS_([A-Z0-9_]+)", s):
            if name not in keys:
                bad.append((path, name))
    return bad


class UnitsDeriveFromPorts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.data = tomllib.loads(TOML.read_text(encoding="utf-8"))

    def test_no_unit_value_repeats_a_port(self):
        self.assertEqual(literal_ports(self.data), [])

    def test_every_port_reference_has_a_key(self):
        self.assertEqual(undefined_refs(self.data), [])

    def test_detector_flags_a_literal(self):
        d = {"ports": {"pgvector": 8600},
             "units": {"u.service": {"Service": {"Environment": "P=8600"}}}}
        self.assertEqual(len(literal_ports(d)), 1)

    def test_detector_flags_a_missing_key(self):
        d = {"ports": {"pgvector": 8600},
             "units": {"u.service": {"Service": {"Environment": "P=${MIOS_PORTS_NOPE}"}}}}
        self.assertEqual(undefined_refs(d), [("units.u.service.Service.Environment", "NOPE")])

    def test_reference_form_is_accepted(self):
        d = {"ports": {"pgvector": 8600},
             "units": {"u.service": {"Service": {"Environment": "P=${MIOS_PORTS_PGVECTOR}"}}}}
        self.assertEqual(literal_ports(d), [])
        self.assertEqual(undefined_refs(d), [])


if __name__ == "__main__":
    unittest.main()
