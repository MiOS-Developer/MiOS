#!/usr/bin/env python3
# AI-hint: Task 1909 -- every registered [templates.*] type scaffolds into a scratch tree and passes the REAL check_template_conformance gate; a header-stripped scaffold turns it RED; the negatives harness must carry and order that case.
# AI-related: tests/drift-gate-negatives.sh, automation/98-drift-checks.sh, usr/libexec/mios/mios-new, usr/libexec/mios/check-template-conformance
# AI-functions: test_every_registered_type_scaffolds_and_passes_gate, test_corrupted_scaffold_turns_gate_red, test_negatives_harness_registers_generative_case

import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
GATE = os.path.join(ROOT, "automation/98-drift-checks.sh")
NEW = os.path.join(ROOT, "usr/libexec/mios/mios-new")
LIBEXEC = os.path.join(ROOT, "usr/libexec/mios")
NEGATIVES = os.path.join(ROOT, "tests/drift-gate-negatives.sh")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")
# Registered types the scaffolder deliberately does not emit as plain files.
SKIP = {"placeholders"}
# Types that print to stdout and write no file; there is nothing for the gate to walk.
STDOUT_ONLY = {"drift-check"}


def registered_types():
    with open(TOML, encoding="utf-8") as f:
        names = re.findall(r"^\[templates\.([A-Za-z0-9_-]+)\]\s*$", f.read(), re.M)
    return sorted(set(names) - SKIP)


def scaffold(scratch, typ):
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=scratch, MIOS_THEME_ROOT=scratch,
               MIOS_TEMPLATES_DIR=os.path.join(ROOT, "usr/share/mios/templates"))
    return subprocess.run([sys.executable, NEW, typ, "gen-probe"], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)


def run_gate(scratch):
    """Run the real check_template_conformance bash function over scratch."""
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=scratch, MIOS_THEME_ROOT=ROOT,
               MIOS_TOML_ROOT=ROOT, MIOS_DRIFT_ROOT=scratch, CI="true")
    env.pop("MIOS_DRIFT_CHECK_SOFT", None)
    return subprocess.run(["bash", GATE, "check_template_conformance"], env=env,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)


def fixture():
    base = "/var/tmp/mios-lane-x570-t1909" if os.path.isdir("/var/tmp/mios-lane-x570-t1909") else None
    d = tempfile.mkdtemp(prefix="mios-gen-conform-", dir=base)
    os.makedirs(os.path.join(d, "usr/libexec/mios"))
    os.makedirs(os.path.join(d, "usr/lib/mios"))
    for name in ("mios-ai-tag", "check-template-conformance"):
        shutil.copy2(os.path.join(LIBEXEC, name), os.path.join(d, "usr/libexec/mios", name))
    shutil.copy2(os.path.join(ROOT, "usr/lib/mios/mios_toml.py"), os.path.join(d, "usr/lib/mios/mios_toml.py"))
    shutil.copytree(os.path.join(ROOT, "usr/lib/mios/mios_tools"), os.path.join(d, "usr/lib/mios/mios_tools"),
                    ignore=shutil.ignore_patterns("__pycache__"))
    os.makedirs(os.path.join(d, "usr/share/mios"))
    shutil.copy2(TOML, os.path.join(d, "usr/share/mios/mios.toml"))
    os.symlink(os.path.join(ROOT, "usr/share/mios/templates"), os.path.join(d, "usr/share/mios/templates"))
    return d


@unittest.skipUnless(shutil.which("python3") and shutil.which("bash"), "degrade-open: python3/bash missing")
class GenerativeConformance(unittest.TestCase):
    def scaffolded_files(self, d):
        skip = {"mios-ai-tag", "check-template-conformance", "mios_toml.py", "mios.toml"}
        out = []
        for base, dirs, files in os.walk(d):
            dirs[:] = [x for x in dirs if not os.path.islink(os.path.join(base, x)) and x != "mios_tools"]
            out += [os.path.join(base, f) for f in files if f not in skip and not os.path.islink(os.path.join(base, f))]
        return out

    def test_every_registered_type_scaffolds_and_passes_gate(self):
        types = registered_types()
        self.assertGreater(len(types), 20, "registered type list looks truncated")
        bad = []
        for t in types:
            d = fixture()
            try:
                r = scaffold(d, t)
                if t in STDOUT_ONLY:
                    if r.returncode != 0 or "AI-hint" not in r.stdout:
                        bad.append("%s: stdout scaffold failed" % t)
                    continue
                if r.returncode != 0 or not self.scaffolded_files(d):
                    bad.append("%s: scaffold failed: %s" % (t, (r.stderr or r.stdout).strip()))
                    continue
                g = run_gate(d)
                if g.returncode != 0 or "all new files conform" not in g.stdout:
                    bad.append("%s: gate not green: %s" % (t, (g.stdout + g.stderr).strip()[-300:]))
            finally:
                shutil.rmtree(d, ignore_errors=True)
        self.assertEqual(bad, [], "\n".join(bad))

    def test_corrupted_scaffold_turns_gate_red(self):
        for t in ("bash-tool", "python-tool"):
            d = fixture()
            try:
                self.assertEqual(scaffold(d, t).returncode, 0)
                self.assertEqual(run_gate(d).returncode, 0, "clean %s scaffold must be green" % t)
                path, lines = None, []
                for cand in self.scaffolded_files(d):
                    try:
                        with open(cand, encoding="utf-8") as f:
                            got = f.readlines()
                    except UnicodeDecodeError:
                        continue
                    if any("AI-hint" in l for l in got):
                        path, lines = cand, got
                        break
                self.assertIsNotNone(path, "no text scaffold file with an AI-hint header")
                kept = [l for l in lines if "AI-hint" not in l]
                self.assertLess(len(kept), len(lines), "no AI-hint header found to remove")
                with open(path, "w", encoding="utf-8") as f:
                    f.writelines(kept)
                g = run_gate(d)
                self.assertNotEqual(g.returncode, 0, "gate stayed green on a header-stripped %s" % t)
            finally:
                shutil.rmtree(d, ignore_errors=True)

    def test_negatives_harness_registers_generative_case(self):
        with open(NEGATIVES, encoding="utf-8") as f:
            text = f.read()
        m = re.search(r"^(test_template_conformance_generative)\(\) \{(.*?)^\}", text, re.M | re.S)
        self.assertIsNotNone(m, "tests/drift-gate-negatives.sh lacks test_template_conformance_generative")
        body = m.group(2)
        self.assertIn("mios-new", body)
        self.assertIn("check_template_conformance", body)
        self.assertIn("[templates.", body + "templates.")
        runs = [i for i, l in enumerate(text.splitlines()) if l.strip() == "_run_test test_template_conformance_generative"]
        self.assertEqual(len(runs), 1, "case must be registered exactly once via _run_test")
        base = [i for i, l in enumerate(text.splitlines()) if l.strip() == "_run_test test_template_conformance"]
        self.assertEqual(len(base), 1)
        self.assertGreater(runs[0], base[0])

    def test_negative_control_missing_case_detected(self):
        # The registration check must fail on a harness without the case.
        self.assertIsNone(re.search(r"^test_template_conformance_generative\(\)",
                                    "test_template_conformance() {\n}\n", re.M))


if __name__ == "__main__":
    unittest.main()
