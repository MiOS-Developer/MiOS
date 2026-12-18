#!/usr/bin/env python3
"""task_1782: ruff lint+format config covers agent-pipe with a ratchet baseline."""
import pathlib
import re
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
REQUIRED = {"E", "F", "I", "B", "ASYNC"}
AP = "usr/lib/mios/agent-pipe"


def load(text=None):
    if text is None:
        text = (ROOT / "pyproject.toml").read_text()
    return tomllib.loads(text).get("tool", {}).get("ruff", {})


def problems(ruff):
    out = []
    lint = ruff.get("lint", {})
    missing = REQUIRED - set(lint.get("select", []))
    if missing:
        out.append(f"missing rules {sorted(missing)}")
    pfi = lint.get("per-file-ignores", {})
    if not any(k.startswith(AP) for k in pfi):
        out.append("no agent-pipe per-file-ignores baseline")
    if "*" in pfi or "ALL" in sum((v for v in pfi.values()), []):
        out.append("baseline is a blanket ignore")
    if "format" not in ruff:
        out.append("no [tool.ruff.format]")
    return out


class RuffConfig(unittest.TestCase):
    def test_repo_config_is_complete(self):
        self.assertEqual(problems(load()), [])

    def test_baseline_ignores_are_rule_codes_not_blanket(self):
        pfi = load()["lint"]["per-file-ignores"]
        for codes in pfi.values():
            self.assertTrue(codes)
            self.assertNotIn("ALL", codes)

    def test_negative_missing_async(self):
        r = load('[tool.ruff.lint]\nselect=["E","F","I","B"]\n[tool.ruff.format]\n')
        self.assertTrue(any("ASYNC" in p for p in problems(r)))

    def test_negative_no_baseline_or_format(self):
        r = load('[tool.ruff.lint]\nselect=["E","F","I","B","ASYNC"]\n')
        p = problems(r)
        self.assertTrue(any("baseline" in x for x in p))
        self.assertTrue(any("format" in x for x in p))

    def test_negative_blanket_ignore(self):
        r = load(
            '[tool.ruff.lint]\nselect=["E","F","I","B","ASYNC"]\n'
            '[tool.ruff.lint.per-file-ignores]\n"usr/lib/mios/agent-pipe/x.py"=["ALL"]\n'
            '[tool.ruff.format]\n'
        )
        self.assertTrue(any("blanket" in x for x in problems(r)))


def wiring(drift, just):
    out = []
    m = re.search(r"check_agentpipe_ruff\(\) \{(.*?)\n\}\n", drift, re.S)
    if not m:
        out.append("no check_agentpipe_ruff function")
    else:
        if "ruff check" not in m.group(1) or "ruff format --check" not in m.group(1):
            out.append("drift check lacks lint or format leg")
    if not re.search(r"^\s+check_agentpipe_ruff$", drift, re.M):
        out.append("drift check not registered")
    j = re.search(r"^agent-pipe-check[^\n]*:.*?(?=\n\S|\Z)", just, re.S | re.M)
    if not j or "ruff check" not in j.group(0):
        out.append("no agent-pipe-check lint recipe")
    if not re.search(r"^drift-gate:[^\n]*agent-pipe-check", just, re.M):
        out.append("drift-gate does not depend on agent-pipe-check")
    return out


class Wiring(unittest.TestCase):
    def read(self):
        return (
            (ROOT / "automation/98-drift-checks.sh").read_text(),
            (ROOT / "Justfile").read_text(),
        )

    def test_gate_wired(self):
        self.assertEqual(wiring(*self.read()), [])

    def test_negative_unregistered(self):
        d, j = self.read()
        d = d.replace("\n    check_agentpipe_ruff\n", "\n")
        self.assertIn("drift check not registered", wiring(d, j))

    def test_negative_no_format_leg(self):
        d, j = self.read()
        d = d.replace("ruff format --check", "ruff fmt")
        self.assertIn("drift check lacks lint or format leg", wiring(d, j))

    def test_negative_just_missing(self):
        d, j = self.read()
        j = j.replace("agent-pipe-check", "x")
        self.assertTrue(any("agent-pipe-check" in p for p in wiring(d, j)))


if __name__ == "__main__":
    unittest.main()
