#!/usr/bin/env python3
# AI-hint: task_2003 contract: every unit floating ${MIOS_*} carries an EnvironmentFile and the var is produced by the resolver (env-baseline).
# AI-related: usr/share/mios/reference/env-baseline.txt, usr/lib/systemd/system, usr/share/containers/systemd
"""Run as `python3 tests/test-task-2003-generator-emit-environmentfile-backs.py`."""
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
BASELINE = ROOT / "usr/share/mios/reference/env-baseline.txt"
UNIT_DIRS = ["usr/lib/systemd/system", "usr/share/containers/systemd", "etc/systemd/system"]
UNIT_EXT = {".service", ".socket", ".container", ".timer", ".path", ".pod", ".volume", ".network"}
BACKING = re.compile(r"^EnvironmentFile=-?/etc/mios/(userenv\.sh|install\.env)\s*$")
RENDERED = re.compile(r"^MIOS_(PORTS?_|NETWORK_)")
FLOAT = re.compile(r"\$\{(MIOS_[A-Z0-9_]+)[^}]*\}|\$(MIOS_[A-Z0-9_]+)")
DIRECTIVE = re.compile(r"^(Exec\w*|Environment|Listen\w+|Label|PublishPort|Annotation)=")


def floated(text):
    """MIOS_* names floated into value-bearing directives (comments ignored)."""
    out = set()
    for line in text.splitlines():
        if DIRECTIVE.match(line.strip()):
            for m in FLOAT.finditer(line):
                out.add(m.group(1) or m.group(2))
    return out


def violations(text, produced, rendered_ok=False):
    names = floated(text)
    if not names:
        return []
    errs = []
    # Port and network placeholders are bake-rendered (mios-unit-gen --render /
    # automation/34-render-quadlets.sh), so a unit floating only those needs no
    # runtime EnvironmentFile; every other floated name still does.
    needs_env = {n for n in names if not (rendered_ok and RENDERED.match(n))}
    if needs_env and not any(BACKING.match(l.strip()) for l in text.splitlines()):
        errs.append("no EnvironmentFile=-/etc/mios/{userenv.sh,install.env}")
    errs += ["not produced by resolver: " + n for n in sorted(names - produced)]
    return errs


def produced_vars():
    return {l.split("=", 1)[0] for l in BASELINE.read_text().splitlines() if "=" in l}


class FixtureTests(unittest.TestCase):
    P = {"MIOS_PORTS_X"}

    def test_backed_and_produced_passes(self):
        t = "[Service]\nEnvironmentFile=-/etc/mios/userenv.sh\nExecStart=/bin/x ${MIOS_PORTS_X}\n"
        self.assertEqual(violations(t, self.P), [])

    def test_unbacked_float_fails(self):
        t = "[Service]\nExecStart=/bin/x ${MIOS_PORTS_X}\n"
        self.assertTrue(violations(t, self.P))

    def test_unproduced_var_fails(self):
        t = "[Service]\nEnvironmentFile=-/etc/mios/install.env\nExecStart=/bin/x ${MIOS_PORTS_NOPE:-1}\n"
        self.assertTrue(any("not produced" in e for e in violations(t, self.P)))

    def test_comment_float_ignored_and_no_float_ok(self):
        self.assertEqual(violations("# ${MIOS_PORTS_X}\n[Service]\nExecStart=/bin/x\n", self.P), [])

    def test_unrelated_envfile_does_not_back(self):
        t = "EnvironmentFile=/etc/mios/other.env\nListenStream=${MIOS_PORTS_X}\n"
        self.assertTrue(violations(t, self.P))


class DriftCheckTests(unittest.TestCase):
    """automation/98-drift-checks.sh check_floated_env_backed on scratch roots only."""

    def run_check(self, unit_text):
        with tempfile.TemporaryDirectory(prefix="mios-t2003-") as d:
            root = pathlib.Path(d).resolve()
            self.assertNotEqual(root, pathlib.Path("/"))
            (root / "usr/lib/systemd/system").mkdir(parents=True)
            (root / "usr/share/mios/reference").mkdir(parents=True)
            (root / "usr/share/mios/reference/env-baseline.txt").write_text("MIOS_PORTS_X=1\n")
            (root / "usr/lib/systemd/system/t.service").write_text(unit_text)
            env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=str(root))
            return subprocess.run(["bash", str(ROOT / "automation/98-drift-checks.sh"),
                                   "check_floated_env_backed"], env=env,
                                  capture_output=True, text=True)

    def test_unbacked_float_fails_gate(self):
        r = self.run_check("[Service]\nExecStart=/bin/x ${MIOS_PORTS_X}\n")
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_unproduced_float_fails_gate(self):
        r = self.run_check("[Service]\nEnvironmentFile=-/etc/mios/userenv.sh\nExecStart=/bin/x ${MIOS_NOPE}\n")
        self.assertNotEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_backed_float_passes_gate(self):
        r = self.run_check("[Service]\nEnvironmentFile=-/etc/mios/userenv.sh\nExecStart=/bin/x ${MIOS_PORTS_X}\n")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


class RealTreeTests(unittest.TestCase):
    def test_every_generated_unit_is_backed(self):
        produced = produced_vars()
        self.assertTrue(produced, "env-baseline.txt empty")
        bad = {}
        for d in UNIT_DIRS:
            for p in sorted((ROOT / d).rglob("*")):
                if p.suffix in UNIT_EXT and p.is_file():
                    v = violations(p.read_text(errors="replace"), produced, rendered_ok=True)
                    if v:
                        bad[str(p.relative_to(ROOT))] = v
        self.assertFalse(bad, "%d unit(s) float unbacked MIOS_*: %s" % (
            len(bad), "; ".join("%s (%s)" % (k, v[0]) for k, v in list(bad.items())[:15])))


if __name__ == "__main__":
    unittest.main(verbosity=2)
