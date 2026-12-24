#!/usr/bin/env python3
# AI-hint: Unit tests for MiOS WirePlumber Bluetooth HD policy and virtual loopback provisioner.
# AI-doc: usr/share/doc/mios/manual/tests.md
import unittest
import sys
import os
import tomllib
from pathlib import Path

sys.path.insert(0, os.path.join(os.path.dirname(__file__), "..", "usr", "libexec", "mios", "audio"))
from wireplumber_manager import WirePlumberManager

class TestWirePlumberManager(unittest.TestCase):
    def setUp(self):
        self.mgr = WirePlumberManager(dry_run=True)

    def test_desktop_audio_profiles_include_alsa_use_case_data(self):
        root = Path(__file__).resolve().parents[1]
        with (root / "usr/share/mios/mios.toml").open("rb") as f:
            packages = tomllib.load(f)["packages"]
        for profile in ("gnome", "gnome-flatpak-runtime"):
            with self.subTest(profile=profile):
                self.assertIn("pipewire-alsa", packages[profile]["pkgs"])
                self.assertIn("alsa-ucm", packages[profile]["pkgs"])

    def test_render_bluez_config(self):
        conf = self.mgr.render_bluez_config()
        self.assertIn('"bluez5.codecs" = [ "ldac", "aptx_hd", "aptx", "aac", "sbc" ]', conf)
        self.assertIn('"bluez5.ldac.quality" = "hq"', conf)

    def test_render_virtual_loopbacks_config(self):
        conf = self.mgr.render_virtual_loopbacks_config()
        self.assertIn("Virtual-Agent-Mic", conf)
        self.assertIn("Virtual-Agent-Speaker", conf)
        self.assertIn("audio.rate = 48000", conf)

    def test_render_dualsense_capture_config(self):
        conf = self.mgr.render_dualsense_capture_config()
        self.assertIn('"node.exclusive" = false', conf)
        self.assertIn('"api.alsa.use-ucm" = true', conf)
        self.assertIn("hsp_hs", conf)
        self.assertTrue(self.mgr.dualsense_conf_path.startswith("/etc/wireplumber/"))

if __name__ == "__main__":
    unittest.main()
