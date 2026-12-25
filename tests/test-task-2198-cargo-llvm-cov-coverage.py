#!/usr/bin/env python3
"""task_2198: the Rust coverage ratchet is declared in the SSOT and wired to `just gate-rust-coverage`."""
import json, os, shutil, stat, subprocess, tempfile, textwrap, tomllib, unittest
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def load():
    with open(TOML, "rb") as f:
        return tomllib.load(f)


class Declared(unittest.TestCase):
    def test_component_pinned(self):
        self.assertIn("llvm-tools-preview", load()["build"]["toolchain"]["components"])
        self.assertIn("llvm-tools-preview", open(os.path.join(ROOT, "rust-toolchain.toml")).read())

    def test_floors_for_both_crates(self):
        crates = load()["testing"]["rust_coverage"]["crates"]
        self.assertEqual({"miosd", "mios-resolver"}, set(crates))
        for c in crates.values():
            self.assertIsInstance(c["floor"], float)
            self.assertTrue(os.path.isfile(os.path.join(ROOT, c["workspace"], "Cargo.toml")))

    def test_justfile_recipe(self):
        j = open(os.path.join(ROOT, "Justfile")).read()
        self.assertIn("gate-rust-coverage", j)
        self.assertIn('mios-build-step rust-coverage "{{mode}}"', j)


@unittest.skipUnless(shutil.which("just"), "just not installed")
class Recipe(unittest.TestCase):
    def run_recipe(self, pct, floor, mode="check"):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(f"{d}/usr/share/mios")
        t = open(TOML).read().replace("floor     = 0.0", f"floor     = {floor}")
        open(f"{d}/usr/share/mios/mios.toml", "w").write(t)
        shutil.copy(os.path.join(ROOT, "Justfile"), d)
        os.makedirs(f"{d}/usr/libexec/mios")
        for n in ("mios-toml-get", "mios_cli.py"):
            shutil.copy(os.path.join(ROOT, "usr/libexec/mios", n), f"{d}/usr/libexec/mios/")
        for w in ("src/mios-rs", "tools/native"):
            os.makedirs(f"{d}/{w}")
        os.makedirs(f"{d}/tools/lib")
        open(f"{d}/tools/lib/miosd.sh", "w").write(f"#!/bin/sh\nexec bash '{ROOT}/tools/lib/miosd.sh' \"$@\"\n")
        os.chmod(f"{d}/tools/lib/miosd.sh", 0o755)
        bindir = f"{d}/bin"
        os.makedirs(bindir)
        stub = f"{bindir}/cargo"
        open(stub, "w").write("#!/bin/sh\necho '" + json.dumps(
            {"data": [{"totals": {"lines": {"percent": pct}}}]}) + "'\n")
        os.chmod(stub, 0o755)
        env = dict(os.environ, PATH=f"{bindir}:{os.environ['PATH']}")
        r = subprocess.run(["just", "gate-rust-coverage", mode], cwd=d, env=env, capture_output=True, text=True)
        return r, open(f"{d}/usr/share/mios/mios.toml").read()

    def test_below_floor_fails(self):
        r, _ = self.run_recipe(40.0, 50.0)
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("FAIL", r.stdout)

    def test_at_floor_passes(self):
        r, _ = self.run_recipe(50.0, 50.0)
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_ratchet_only_raises(self):
        r, t = self.run_recipe(63.47, 50.0, "ratchet")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(tomllib.loads(t)["testing"]["rust_coverage"]["crates"]["miosd"]["floor"], 63.4)
        r, t = self.run_recipe(40.0, 50.0, "ratchet")
        self.assertNotEqual(r.returncode, 0)
        self.assertEqual(tomllib.loads(t)["testing"]["rust_coverage"]["crates"]["miosd"]["floor"], 50.0)


if __name__ == "__main__":
    unittest.main()
