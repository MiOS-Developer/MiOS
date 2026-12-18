#!/usr/bin/env python3
"""Task 3627: one layered SSOT loader (mios-resolver); no second Rust loader in the tree."""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NEEDLE = re.compile(r"fn load_layered|pub mod ssot\b")


def loaders(root):
    hits = []
    for top in ("tools", "src"):
        for d, dirs, files in os.walk(os.path.join(root, top)):
            dirs[:] = [x for x in dirs if x not in ("target", ".git")]
            for f in files:
                if f.endswith(".rs"):
                    p = os.path.join(d, f)
                    with open(p, encoding="utf-8", errors="replace") as fh:
                        for n, line in enumerate(fh, 1):
                            if NEEDLE.search(line):
                                hits.append(f"{os.path.relpath(p, root)}:{n}")
    return hits


def read(rel):
    with open(os.path.join(ROOT, rel), encoding="utf-8") as fh:
        return fh.read()


class SingleLoader(unittest.TestCase):
    def test_tree_has_no_second_loader(self):
        self.assertEqual(loaders(ROOT), [])

    def test_gen_and_service_core_go_through_resolver(self):
        self.assertIn("resolve_tolerant", read("tools/native/mios-gen/src/render.rs"))
        self.assertIn("mios_resolver", read("tools/native/mios-service-core/src/config.rs"))
        self.assertIn("pub mod tolerant", read("tools/native/mios-resolver/src/lib.rs"))

    def test_gate_check_registered(self):
        main = read("src/mios-rs/mios-gate/src/main.rs")
        self.assertIn('"single-layered-loader" => single_loader::check', main)
        self.assertTrue(os.path.isfile(os.path.join(ROOT, "src/mios-rs/mios-gate/src/single_loader.rs")))

    def test_negative_control_reintroduced_loader_is_named(self):
        scratch = tempfile.mkdtemp(prefix="mios-loader-")
        try:
            os.makedirs(os.path.join(scratch, "tools/native/mios-gen/src"))
            with open(os.path.join(scratch, "tools/native/mios-gen/src/x.rs"), "w") as f:
                f.write("pub fn load_layered(r: &Path) {}\n")
            self.assertEqual(loaders(scratch), ["tools/native/mios-gen/src/x.rs:1"])
            gate = os.environ.get("MIOS_GATE_BIN", "/var/tmp/mios-lane-x570-t3627/target/debug/mios-gate")
            if os.access(gate, os.X_OK):
                out = subprocess.run([gate, "single-layered-loader", "--root", scratch],
                                     capture_output=True, text=True)
                self.assertNotEqual(out.returncode, 0)
                self.assertRegex(out.stdout + out.stderr, r"load_layered|loader")
                out = subprocess.run([gate, "single-layered-loader", "--root", ROOT],
                                     capture_output=True, text=True)
                self.assertEqual(out.returncode, 0, out.stdout)
        finally:
            shutil.rmtree(scratch)


if __name__ == "__main__":
    unittest.main()
