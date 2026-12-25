#!/usr/bin/env python3
# AI-hint: Task 1810 gate test: the three-resolver differential proptest, its oracle and its drift-check registration exist and behave.
# AI-related: tools/resolver-differential-oracle.py, tools/native/mios-resolver/tests/differential.rs, automation/98-drift-checks.sh
import os, shutil, subprocess, sys, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ORACLE = os.path.join(ROOT, "tools/resolver-differential-oracle.py")
RS = os.path.join(ROOT, "tools/native/mios-resolver/tests/differential.rs")
DRIFT = os.path.join(ROOT, "automation/98-drift-checks.sh")


def binary():
    tgt = os.environ.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "tools/native/target")
    built = [os.path.join(tgt, sub, "release/mios-resolver") for sub in ("", "x86_64-unknown-linux-musl")]
    for c in (os.environ.get("MIOS_RESOLVER_BIN"), *built, shutil.which("mios-resolver")):
        if c and os.path.isfile(c):
            return c
    return None


def read(p):
    with open(p, encoding="utf-8") as f:
        return f.read()


class Static(unittest.TestCase):
    def test_proptest_covers_the_edge_cases(self):
        src = read(RS)
        for needle in ("proptest!", "Just(53i64)", "stack_id", "[ai.vllm]", "[ai.sglang]", "[image.sidecars]", "[env]", "[colors]"):
            self.assertIn(needle, src)

    def test_drift_check_defined_and_registered(self):
        src = read(DRIFT)
        self.assertIn("check_resolver_differential_proptest() {", src)
        self.assertRegex(src, r"\n\s+(?:_run_check )?check_resolver_differential_proptest\n")
        self.assertIn("--test differential", src)


@unittest.skipUnless(binary(), "no mios-resolver binary available")
class Oracle(unittest.TestCase):
    def run_oracle(self, doc, **env):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "mios.toml")
            with open(p, "w") as f:
                f.write(doc)
            return subprocess.run([sys.executable, ORACLE, binary(), p], capture_output=True, text=True,
                                  env=dict(os.environ, **env))

    def test_agreeing_document_passes(self):
        r = self.run_oracle('[ports]\nstack_id = 1\nssh = 53\n[ai.vllm]\nserved_name = "x"\n[env]\nMIOS_XA = ""\n')
        self.assertEqual((r.returncode, r.stdout), (0, ""), r.stderr)

    def test_divergence_is_reported(self):
        r = self.run_oracle("[ports]\nssh = 53\n", MIOS_ORACLE_PLANT="1")
        self.assertEqual(r.returncode, 1)
        self.assertIn("MIOS_PLANTED", r.stdout)


if __name__ == "__main__":
    unittest.main()
