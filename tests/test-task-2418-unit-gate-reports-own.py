#!/usr/bin/env python3
"""Task 2418: `mios-unit-gen --check` names undeclared units, capped, with a remainder."""
import hashlib, os, shutil, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "tools/native/mios-unit-gen/src/main.rs")
TOOLCHAIN = "/usr/lib/mios/rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin"
SCRATCH = "/var/tmp/mios-lane-x570-t2418"


def target_dir():
    # Keyed by source content, so a stale binary built from different source
    # (cargo trusts mtimes) can never be reused for this tree.
    h = hashlib.sha256(open(SRC, "rb").read()).hexdigest()[:16]
    return os.path.join(SCRATCH if os.path.isdir(SCRATCH) else tempfile.gettempdir(), "target-" + h)


def build():
    TARGET = target_dir()
    env = dict(os.environ, PATH=TOOLCHAIN + ":" + os.environ["PATH"],
               CARGO_BUILD_JOBS="4", CARGO_TARGET_DIR=TARGET)
    subprocess.run(["cargo", "build", "-q", "--manifest-path",
                    os.path.join(ROOT, "tools/native/mios-unit-gen/Cargo.toml")],
                   env=env, check=True, capture_output=True)
    return os.path.join(TARGET, "debug/mios-unit-gen")


def make_root(n):
    d = tempfile.mkdtemp()
    ssot = os.path.join(d, "usr/share/mios/mios.toml")
    os.makedirs(os.path.dirname(ssot))
    shutil.copy(os.path.join(ROOT, "usr/share/mios/mios.toml"), ssot)
    sysd = os.path.join(d, "usr/lib/systemd/system")
    os.makedirs(sysd)
    for i in range(n):
        with open(os.path.join(sysd, f"zz-undecl-{i:02d}.service"), "w") as f:
            f.write("[Unit]\nDescription=x\n[Service]\nExecStart=/bin/true\n")
    return d


class Test(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.bin = build()

    def run_check(self, n):
        d = make_root(n)
        self.addCleanup(shutil.rmtree, d)
        r = subprocess.run([self.bin, "--check", "--root", d], capture_output=True, text=True)
        return r.stdout + r.stderr

    def test_over_cap_names_capped_and_states_remainder(self):
        out = self.run_check(14)
        named = [l for l in out.splitlines() if "UNDECLARED zz-undecl-" in l]
        self.assertEqual(len(named), 10, out)
        self.assertIn("and 4 more", out)

    def test_under_cap_names_all_without_remainder(self):
        out = self.run_check(3)
        named = [l for l in out.splitlines() if "UNDECLARED zz-undecl-" in l]
        self.assertEqual(len(named), 3, out)
        self.assertNotIn("more not named", out)


if __name__ == "__main__":
    unittest.main()
