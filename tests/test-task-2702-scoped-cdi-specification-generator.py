#!/usr/bin/env python3
# AI-hint: Task 2702 - scoped CDI nodes (type/major/minor/perms/owner) and /dev/mem + sysfs refusal.
# AI-related: usr/libexec/mios/mios-cdi-gen, usr/share/mios/mios.toml
import importlib.machinery
import importlib.util
import os
import tempfile
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
GEN = ROOT / "usr/libexec/mios/mios-cdi-gen"


def load():
    loader = importlib.machinery.SourceFileLoader("cdi_gen_2702", str(GEN))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class ScopedCdi(unittest.TestCase):
    def setUp(self):
        self.m = load()
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        os.environ["MIOS_CDI_GEN_TOML"] = str(Path(self.tmp.name) / "none.toml")
        self.addCleanup(os.environ.pop, "MIOS_CDI_GEN_TOML", None)

    def test_scoped_node_declares_exact_char_device(self):
        node = self.m.scoped_node("/dev/null")
        st = os.stat("/dev/null")
        self.assertEqual(node["type"], "c")
        self.assertEqual((node["major"], node["minor"]), (os.major(st.st_rdev), os.minor(st.st_rdev)))
        self.assertEqual(node["permissions"], "rw")
        self.assertEqual((node["uid"], node["gid"]), (st.st_uid, st.st_gid))

    def test_toml_scope_is_read_and_ownership_can_be_dropped(self):
        cfg = Path(self.tmp.name) / "m.toml"
        cfg.write_text('[gpu.cdi.scope]\npermissions="r"\nmap_ownership=false\n')
        os.environ["MIOS_CDI_GEN_TOML"] = str(cfg)
        node = self.m.scoped_node("/dev/null")
        self.assertEqual(node["permissions"], "r")
        self.assertNotIn("uid", node)

    def test_vendor_toml_declares_scope_table(self):
        data = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        scope = data["gpu"]["cdi"]["scope"]
        self.assertIn(scope["permissions"], ("r", "w", "rw", "rwm"))

    def test_memory_and_sysfs_paths_are_refused(self):
        for bad in ("/dev/mem", "/dev/kmem", "/dev/port", "/dev/../dev/mem",
                    "/sys/devices/pci0000:00/0000:00:01.0/resource0", "/proc/kcore"):
            spec = {"cdiVersion": "0.6.0", "kind": "x.com/gpu",
                    "devices": [{"name": "0", "containerEdits": {"deviceNodes": [{"path": bad}]}}]}
            with self.assertRaises(RuntimeError, msg=bad):
                self.m.assert_scoped(spec)
        mount = {"devices": [], "containerEdits": {"mounts": [{"hostPath": "/sys/bus/pci"}]}}
        with self.assertRaises(RuntimeError):
            self.m.assert_scoped(mount)

    def test_config_cannot_remove_the_floor_but_can_extend_it(self):
        cfg = Path(self.tmp.name) / "m.toml"
        cfg.write_text('[gpu.cdi.scope]\ndenied_nodes=["/dev/foo"]\n')
        os.environ["MIOS_CDI_GEN_TOML"] = str(cfg)
        pol = self.m.scope_policy()
        self.assertIn("/dev/mem", pol["denied_nodes"])
        self.assertIn("/dev/foo", pol["denied_nodes"])

    def test_clean_gpu_spec_passes(self):
        spec = {"devices": [{"name": "0", "containerEdits": {"deviceNodes": [
            {"path": "/dev/dri/renderD128"}, {"path": "/dev/nvidia0"}]}}]}
        self.m.assert_scoped(spec)

    def test_dri_spec_nodes_are_scoped(self):
        render = "/dev/null"
        nodes = [{"render": render, "card": "", "vendor": "0x1002"}]
        self.m.find_dri_devices = lambda vendor_id=None: nodes
        spec = self.m.build_amd_cdi_spec(nodes)
        node = spec["devices"][0]["containerEdits"]["deviceNodes"][0]
        self.assertEqual(node["type"], "c")
        self.assertIn("major", node)
        self.assertIn("permissions", node)


if __name__ == "__main__":
    unittest.main()
