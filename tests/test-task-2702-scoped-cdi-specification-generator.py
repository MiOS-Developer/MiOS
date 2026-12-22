#!/usr/bin/env python3
# AI-hint: Task 2702 - scoped CDI nodes (type/major/minor/perms/owner) and /dev/mem + sysfs refusal.
# AI-related: usr/libexec/mios/mios-cdi-gen, usr/share/mios/mios.toml
import importlib.machinery
import importlib.util
import json
import os
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def load():
    """The private hardware fixture of tests/test-cdi-gen.py, which runs the generator."""
    loader = importlib.machinery.SourceFileLoader("cdi_gen_2702", str(ROOT / "tests/test-cdi-gen.py"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class ScopedCdi(unittest.TestCase):
    def setUp(self):
        self.f = self.enterContext(load().Hardware())

    def node(self):
        self.f.dri()
        return self.f.preview("amd")["devices"][0]["containerEdits"]["deviceNodes"][0]

    def refusal(self, key, row):
        """Why the scope refuses the toolkit's spec with `row` added to one device; None when it is offered."""
        self.f.nvidia()
        spec = self.f.official_spec()
        spec["devices"][0]["containerEdits"].setdefault(key, []).append(row)
        self.f.tool_output = json.dumps(spec)
        status, result = self.f.cli("--vendor", "nvidia", "--dry-run")
        self.assertEqual(status, 1 if result["errors"] else 0)
        self.assertEqual(result["specs"].get("nvidia", {}).get("spec"), None if status else spec)
        return result["errors"].get("nvidia")

    def test_scoped_node_declares_exact_char_device(self):
        node = self.node()
        st = os.stat("/dev/null")
        self.assertEqual(node["path"], "/dev/dri/renderD128")
        self.assertEqual(node["type"], "c")
        self.assertEqual((node["major"], node["minor"]), (os.major(st.st_rdev), os.minor(st.st_rdev)))
        self.assertEqual(node["permissions"], "rw")
        self.assertEqual((node["uid"], node["gid"]), (st.st_uid, st.st_gid))

    def test_toml_scope_is_read_and_ownership_can_be_dropped(self):
        self.f.scope.write_text('[gpu.cdi.scope]\npermissions="r"\nmap_ownership=false\n')
        node = self.node()
        self.assertEqual(node["permissions"], "r")
        self.assertNotIn("uid", node)

    def test_vendor_toml_declares_scope_table(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        scope = data["gpu"]["cdi"]["scope"]
        self.assertIn(scope["permissions"], ("r", "w", "rw", "rwm"))

    def test_memory_and_sysfs_paths_are_refused(self):
        for bad in ("/dev/mem", "/dev/kmem", "/dev/port", "/dev/../dev/mem",
                    "/sys/devices/pci0000:00/0000:00:01.0/resource0", "/proc/kcore"):
            with self.subTest(path=bad):
                self.f.character(bad)
                self.assertIn("scope violation", self.refusal("deviceNodes", {"path": bad}) or "")
        self.assertIn("scope violation", self.refusal("mounts", {"hostPath": "/sys/bus/pci"}) or "")

    def test_config_cannot_remove_the_floor_but_can_extend_it(self):
        for path in ("/dev/mem", "/dev/foo"):
            self.f.character(path)
        self.assertIsNone(self.refusal("deviceNodes", {"path": "/dev/foo"}))
        self.f.scope.write_text('[gpu.cdi.scope]\ndenied_nodes=["/dev/foo"]\n')
        for path in ("/dev/mem", "/dev/foo"):
            self.assertIn("scope violation", self.refusal("deviceNodes", {"path": path}) or "")

    def test_clean_gpu_spec_passes(self):
        self.f.dri()
        self.assertIsNone(self.refusal("deviceNodes", {"path": "/dev/dri/renderD128"}))


if __name__ == "__main__":
    unittest.main()
