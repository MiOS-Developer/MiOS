#!/usr/bin/env python3
# AI-hint: task_2064 -- `mios-ssot-lint value-dup` reproduces check_no_duplicate_value_key verdicts.
"""Compiles mios-ssot-lint (std-only, rustc) from this tree and drives `value-dup` on seeded inputs."""
import os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RUSTC = shutil.which("rustc") or "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/rustc"
SRC = os.path.join(ROOT, "tools/native/mios-ssot-lint/src/main.rs")
LONG = "two unrelated listeners that merely agree today"


class ValueDup(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mios-t2064-", dir=os.environ.get("MIOS_TEST_TMP") or None)
        cls.bin = os.path.join(cls.tmp, "lint")
        r = subprocess.run([RUSTC, "--edition", "2021", SRC, "-o", cls.bin], capture_output=True, text=True)
        if r.returncode:
            raise RuntimeError("build failed: " + r.stderr[-800:])

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def run_lint(self, env, aliases="", baseline=None, sources=None):
        d = self.tmp
        files = {"env": env, "al": aliases}
        args = ["value-dup", "--env", f"{d}/env", "--aliases", f"{d}/al"]
        if baseline is not None:
            files["base"] = baseline
            args += ["--baseline", f"{d}/base"]
        if sources is not None:
            files["src"] = sources
            args += ["--sources-json", f"{d}/src"]
        for n, t in files.items():
            with open(os.path.join(d, n), "w") as fh:
                fh.write(t)
        r = subprocess.run([self.bin] + args, capture_output=True, text=True)
        return r.returncode, r.stdout + r.stderr

    DUP = "MIOS_A_PORT=9123\nMIOS_B_PORT=9123\nMIOS_C=other\n"

    def test_seeded_duplicate_fails_with_matchable_line(self):
        rc, out = self.run_lint(self.DUP)
        self.assertEqual(rc, 1, out)
        self.assertIn("[value-dup-drift] NEW duplicate-value group", out)
        self.assertIn("'9123' is declared by MIOS_A_PORT, MIOS_B_PORT", out)

    def test_keep_distinct_with_reason_allowlists(self):
        rc, out = self.run_lint(self.DUP, f"MIOS_A_PORT\tMIOS_B_PORT\tkeep-distinct\t# {LONG}\n")
        self.assertEqual(rc, 0, out)
        self.assertIn("1 coincidental", out)

    def test_keep_distinct_pair_does_not_exempt_a_third_key(self):
        env = "MIOS_A_PORT=9123\nMIOS_B_PORT=9123\nMIOS_C_PORT=9123\n"
        sources = '{"sources":{"MIOS_A_PORT":"a.port","MIOS_B_PORT":"b.port","MIOS_C_PORT":"c.port"}}'
        pair = f"MIOS_A_PORT\tMIOS_B_PORT\tkeep-distinct\t# {LONG}\n"
        rc, out = self.run_lint(env, pair, sources=sources)
        self.assertEqual(rc, 1, out)
        self.assertIn("'9123' is declared by MIOS_A_PORT, MIOS_C_PORT", out)
        self.assertNotIn("MIOS_B_PORT", out)

        explained = pair + f"MIOS_A_PORT\tMIOS_C_PORT\tkeep-distinct\t# {LONG}\n"
        rc, out = self.run_lint(env, explained, sources=sources)
        self.assertEqual(rc, 0, out)
        self.assertIn("1 coincidental", out)

    def test_keep_distinct_without_reason_does_not_allowlist(self):
        rc, _ = self.run_lint(self.DUP, "MIOS_A_PORT\tMIOS_B_PORT\tkeep-distinct\t# short\n")
        self.assertEqual(rc, 1)
        rc, _ = self.run_lint(self.DUP, f"MIOS_A_PORT\tMIOS_B_PORT\tderive\t# {LONG}\n")
        self.assertEqual(rc, 1)

    def test_exempt_and_punctuation_values_ignored(self):
        rc, out = self.run_lint("MIOS_A=80\nMIOS_B=80\nMIOS_C=/\nMIOS_D=/\nMIOS_E=\nMIOS_F=\n")
        self.assertEqual(rc, 0, out)

    def test_two_names_one_declaration_is_an_alias(self):
        src = '{"sources":{"MIOS_A_PORT":"a.port","MIOS_B_PORT":"a.port"}}'
        self.assertEqual(self.run_lint(self.DUP, sources=src)[0], 0)
        src = '{"sources":{"MIOS_A_PORT":"a.port","MIOS_B_PORT":"b.port"}}'
        self.assertEqual(self.run_lint(self.DUP, sources=src)[0], 1)

    def test_ratchet_ledger(self):
        row = "9123\t2\tMIOS_A_PORT,MIOS_B_PORT\n"
        self.assertEqual(self.run_lint(self.DUP, baseline=row + "#!ceiling\t1\n")[0], 0)
        rc, out = self.run_lint(self.DUP, baseline=row + "#!ceiling\t2\n")
        self.assertEqual((rc, "BELOW the ratchet ceiling" in out), (1, True), out)
        rc, out = self.run_lint(self.DUP, baseline=row)
        self.assertIn("no #!ceiling", out)
        rc, out = self.run_lint(self.DUP + "MIOS_D_PORT=9123\n", baseline=row + "#!ceiling\t1\n")
        self.assertIn("GREW", out)
        rc, out = self.run_lint(self.DUP, baseline="9123\t3\tMIOS_A_PORT\n#!ceiling\t1\n")
        self.assertEqual(rc, 1)
        self.assertIn("disagrees", out)

    def test_missing_inputs_fail_closed(self):
        self.assertEqual(self.run_lint("")[0], 1)
        r = subprocess.run([self.bin, "value-dup", "--env", "/nonexistent", "--aliases", "/nonexistent"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 1)

    def test_gate_prefers_compiled_rule_under_toggle(self):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml")) as fh:
            self.assertRegex(fh.read(), r"(?m)^use_rust_value_dup = true")
        with open(os.path.join(ROOT, "automation/98-drift-checks.sh")) as fh:
            gate = fh.read()
        self.assertIn("value-dup --env", gate)
        self.assertIn("python3 tools/drift-checks.py no-duplicate-value-key", gate)


if __name__ == "__main__":
    unittest.main()
