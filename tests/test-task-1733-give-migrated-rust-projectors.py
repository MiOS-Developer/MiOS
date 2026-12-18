#!/usr/bin/env python3
# AI-hint: task 1733 -- mios-diagnostics crate gives projectors a spanned miette diagnostic for bad [security.sigstore]/[pods] values.
# AI-related: tools/native/mios-diagnostics/src/lib.rs, tools/native/Cargo.toml, usr/share/mios/mios.toml
import os, shutil, subprocess, tempfile, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NATIVE = ROOT / "tools/native"
RUSTBIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"


class Diagnostics(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="mios-diag-"))
        env = dict(os.environ, PATH=RUSTBIN + os.pathsep + os.environ["PATH"],
                   CARGO_BUILD_JOBS="4")
        env.setdefault("CARGO_TARGET_DIR", str(cls.tmp / "target"))
        r = subprocess.run(["cargo", "build", "--offline", "-p", "mios-diagnostics"],
                           cwd=NATIVE, env=env, capture_output=True, text=True)
        if r.returncode:
            raise AssertionError(r.stderr[-2000:])
        cls.bin = next(Path(env["CARGO_TARGET_DIR"]).rglob("debug/mios-diagnostics"))

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def run_check(self, text):
        p = self.tmp / "mios.toml"
        p.write_text(text, encoding="utf-8")
        return subprocess.run([str(self.bin), "check", str(p)], capture_output=True, text=True)

    def test_registered(self):
        self.assertIn('"mios-diagnostics"', (NATIVE / "Cargo.toml").read_text())
        self.assertIn('"mios-diagnostics"', (ROOT / "usr/share/mios/mios.toml").read_text())

    def test_bad_sigstore_names_line_after_utf8(self):
        r = self.run_check('# héllo ünï\n[security.sigstore]\n'
                           'policy_mode = "insecureAcceptEverything"\n')
        self.assertEqual(r.returncode, 1)
        out = r.stderr
        self.assertIn("mios::ssot::invalid_value", out)
        self.assertIn(' 3 | policy_mode = "insecure', out)
        self.assertEqual(out.count("^"), 25)  # 26-byte value, one cell is the label tick
        self.assertIn("help:", out)

    def test_bad_pods_member(self):
        r = self.run_check('[pods.a]\nnetwork = "host"\nmembers = "x"\n')
        self.assertEqual(r.returncode, 1)
        self.assertIn("[pods.a].members", r.stderr)
        self.assertIn(' 3 | members = "x"', r.stderr)

    def test_bad_scope_type_points_at_second_scope(self):
        r = self.run_check('[[security.sigstore.scopes]]\ntype = "reject"\n'
                           '[[security.sigstore.scopes]]\ntype = "nope"\n')
        self.assertEqual(r.returncode, 1)
        self.assertIn(' 4 | type = "nope"', r.stderr)

    def test_good_files_pass(self):
        self.assertEqual(self.run_check('[security.sigstore]\npolicy_mode = "reject"\n').returncode, 0)
        r = subprocess.run([str(self.bin), "check", str(ROOT / "usr/share/mios/mios.toml")],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)


if __name__ == "__main__":
    unittest.main()
