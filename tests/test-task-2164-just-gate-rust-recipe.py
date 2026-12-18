#!/usr/bin/env python3
"""Task 2164: Justfile has a gate-rust recipe with all five cargo gates, and drift-gate calls it."""
import pathlib, re, shutil, subprocess, tempfile, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
TEXT = (ROOT / "Justfile").read_text()


def recipe(name, text=TEXT):
    m = re.search(r"^%s:[^\n]*\n((?:[ \t][^\n]*\n|\n)*)" % re.escape(name), text, re.M)
    return m.group(1) if m else None


class GateRust(unittest.TestCase):
    def test_recipe_has_five_gates(self):
        body = recipe("gate-rust")
        self.assertIsNotNone(body, "gate-rust recipe missing")
        for needle in ("cargo fmt", "--check", "cargo clippy", "-D warnings",
                       "cargo test", "--locked", "cargo deny check", "cargo audit", "command -v cargo"):
            self.assertIn(needle, body)

    def test_drift_gate_invokes_it(self):
        body = recipe("drift-gate")
        self.assertIsNotNone(body)
        self.assertRegex(body, r"just gate-rust")

    def test_negative_missing_pieces_detected(self):
        self.assertIsNone(recipe("gate-rust", TEXT.replace("gate-rust:", "gate-rusty:")))
        self.assertNotIn("just gate-rust", recipe("drift-gate", TEXT.replace("just gate-rust", "true")))

    @unittest.skipUnless(shutil.which("just") and shutil.which("bash"), "just absent")
    def test_degrades_open_without_cargo(self):
        with tempfile.TemporaryDirectory() as d:
            for tool in ("bash", "sh", "just", "python3", "env"):
                pathlib.Path(d, tool).symlink_to(shutil.which(tool))
            env = {"PATH": d}
            r = subprocess.run([shutil.which("just"), "--justfile", str(ROOT / "Justfile"),
                                "--working-directory", str(ROOT), "gate-rust"],
                               env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn("SKIP", r.stdout + r.stderr)
            env["MIOS_DRIFT_REQUIRE_TOOLS"] = "1"
            r = subprocess.run([shutil.which("just"), "--justfile", str(ROOT / "Justfile"),
                                "--working-directory", str(ROOT), "gate-rust"],
                               env=env, capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)


if __name__ == "__main__":
    unittest.main()
