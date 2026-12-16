"""Regression coverage for the K3s volume generator and administrator mounts."""
import os
import tempfile
import unittest
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
from pathlib import Path
from unittest.mock import patch

path = Path(__file__).resolve().parents[1] / "usr/lib/systemd/system-generators/mios-k3s-volume"
loader = SourceFileLoader("mios_volume", str(path))
spec = spec_from_loader(loader.name, loader)
VOLUME = module_from_spec(spec)
loader.exec_module(VOLUME)


class Volume(unittest.TestCase):
    def test_cluster_boot_budget(self):
        from configparser import ConfigParser
        unit = ConfigParser(interpolation=None)
        unit.read(path.parent.parent / "system/mios-k3s.service.d/40-boot-order.conf")
        self.assertTrue({"system-update.target", "dnf5-offline-transaction.service",
                         "tailscaled.service"}.issubset(unit["Unit"]["After"].split()))
        self.assertFalse({"requires", "wants"} & set(unit["Unit"].keys()))
        self.assertEqual(unit["Service"]["TimeoutStartSec"], "5min")

    def test_device_names(self):
        self.assertEqual(VOLUME.volume_device("fedora/k3s"), "/dev/fedora/k3s")
        self.assertEqual(VOLUME.volume_device("/dev/fedora/k3s"), "/dev/fedora/k3s")
        for bad in ("", "k3s", "/dev/../etc", "a/b/c", "fedora/k3s\nWhat=/"):
            self.assertEqual(VOLUME.volume_device(bad), "", bad)

    def test_nothing_while_empty_and_mounts_when_set(self):
        self.assertEqual(VOLUME.render(""), {})
        units = VOLUME.render("/dev/fedora/k3s")
        self.assertIn("What=/dev/fedora/k3s\nWhere=/var/lib/rancher\n", units["var-lib-rancher.mount"])
        self.assertIn("What=/var/lib/rancher/kubelet\nWhere=/var/lib/kubelet\nType=none\nOptions=bind\n",
                      units["var-lib-kubelet.mount"])
        self.assertIn("RequiresMountsFor=/var/lib/rancher /var/lib/kubelet", units["mios-k3s.service.d/50-volume.conf"])

    @patch("os.path.lexists", return_value=False)
    def test_the_generator_writes_into_its_folder_only(self, _exists):
        with tempfile.TemporaryDirectory(dir=os.environ.get("TMPDIR")) as out:
            old = VOLUME.mios_toml.load_host
            VOLUME.mios_toml.load_host = lambda: {"k3s": {"volume": ""}}
            try:
                VOLUME.main(["gen", out, out, out])
                self.assertEqual(os.listdir(out), [])
                VOLUME.mios_toml.load_host = lambda: {"k3s": {"volume": "fedora/k3s"}}
                VOLUME.main(["gen", out, out, out])
            finally:
                VOLUME.mios_toml.load_host = old
            self.assertEqual(sorted(os.listdir(out)), ["mios-k3s-kubelet-dir.service", "mios-k3s.service.d",
                                                       "var-lib-kubelet.mount", "var-lib-rancher.mount"])


    def test_preserve_administrator_mount_and_running_kubelet(self):
        units = VOLUME.projected_units("/dev/vg/lv", True)
        self.assertEqual(list(units), ["mios-k3s.service.d/50-volume.conf"])
        dropin = next(iter(units.values()))
        self.assertIn("Requires=var-lib-rancher.mount", dropin)
        self.assertIn("AssertPathIsMountPoint=/var/lib/rancher", dropin)
        self.assertNotIn("kubelet", dropin)
        self.assertEqual(VOLUME.projected_units("", True), {})


if __name__ == "__main__":
    unittest.main()
