#!/usr/bin/env python3
# AI-hint: Gate for task 2174 -- the resolver crate carries a proptest round-trip of a typed config through MIOS_* shell exports and back, and that test passes.
# AI-related: tools/native/mios-resolver/tests/roundtrip.rs
import os, shutil, subprocess, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RT = os.path.join(ROOT, "tools/native/mios-resolver/tests/roundtrip.rs")
TC = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"

class RoundTrip(unittest.TestCase):
    def src(self):
        self.assertTrue(os.path.isfile(RT), "roundtrip.rs missing")
        return open(RT, encoding="utf-8").read()

    def test_uses_proptest_and_projection(self):
        s = self.src()
        for needle in ("proptest!", "emit_shell", "shlex::split", "canonical_name", "prop_assert_eq!"):
            self.assertIn(needle, s)

    def test_negative_control_present(self):
        self.assertIn("a_degraded_projection_is_detected", self.src())

    def test_cargo_test_passes(self):
        self.src()
        if not os.path.isdir(TC):
            self.skipTest("rust toolchain absent")
        env = dict(os.environ, PATH=TC + ":" + os.environ["PATH"], CARGO_BUILD_JOBS="4")
        env.setdefault("CARGO_TARGET_DIR", "/var/tmp/mios-lane-x570-t2174/target")
        r = subprocess.run(["cargo", "test", "-p", "mios-resolver", "--test", "roundtrip"],
                           cwd=os.path.join(ROOT, "tools/native"), env=env,
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stdout[-2000:] + r.stderr[-2000:])
        self.assertIn("2 passed", r.stdout)

if __name__ == "__main__":
    unittest.main()
