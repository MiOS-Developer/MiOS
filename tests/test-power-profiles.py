#!/usr/bin/env python3
# AI-hint: The MiOS power profiles as a person at the machine meets them: the panel's data is rebuilt at boot and when mios.toml changes, every desktop power mode is a MiOS TuneD profile, an install keeps the chosen one, the thermal governor gives its values back, GNOME Settings shows the MiOS names, and the panel lists the profiles by name and selects them (PowerModes.qml in a window-less Quickshell against private D-Bus services).
# AI-related: usr/share/mios/mios.toml [host.tuning.profiles], etc/tuned/ppd.conf, automation/41-services.sh, usr/lib/tuned/profiles/mios-host-powersave/gpu-power-cap.sh, usr/libexec/mios/mios-thermald, usr/libexec/mios/mios-sync-theme, usr/share/mios/quickshell/PowerModes.qml, usr/libexec/mios/mios-settings-names
"""MiOS power profiles: definition, installation, enforcement and the desktop's lists."""

from __future__ import annotations

import configparser
import gettext
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
import unittest.mock
from pathlib import Path

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


def ssot() -> dict:
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
        return tomllib.load(f)


class PanelData(unittest.TestCase):
    def settings_from(self, service: dict, env: dict) -> None:
        """Run the service's command; it must write the panel's theme.json below MIOS_THEME_OUT_DIR."""
        env = dict(env, MIOS_VENDOR_TOML=f"{ROOT}/usr/share/mios/mios.toml", MIOS_HOST_TOML="/nonexistent",
                   MIOS_USER_TOML="/nonexistent")
        command = service["ExecStart"].split()
        r = subprocess.run(["bash", ROOT + command[0], *command[1:]], env=env, capture_output=True, text=True, timeout=120)
        self.assertEqual(r.returncode, 0, r.stderr)
        with open(os.path.join(env["MIOS_THEME_OUT_DIR"], "theme.json")) as f:
            self.assertEqual(json.load(f)["topbar"], ssot()["desktop"]["topbar"])

    def test_the_boot_service_writes_the_shared_settings(self):
        """systemd gives mios-sync-theme.service no HOME."""
        env = {k: v for k, v in os.environ.items() if k not in ("HOME", "XDG_CONFIG_HOME", "MIOS_TOML")}
        with tempfile.TemporaryDirectory() as out:
            self.settings_from(ssot()["units"]["mios-sync-theme.service"]["Service"], dict(env, MIOS_THEME_OUT_DIR=out))

    def test_a_change_to_mios_toml_reaches_the_running_panel(self):
        """A session has its own theme.json. The login writes it, and then these units do."""
        units = ssot()["user_units"]
        self.assertIn("mios-shell-settings.path", units["mios-desktop.target"]["Unit"]["Wants"].split())
        sys.path.insert(0, os.path.join(ROOT, "usr/lib/mios"))
        import mios_toml
        layers = mios_toml._tier_dirs({"MIOS_VENDOR_TOML": "/usr/share/mios/mios.toml", "XDG_CONFIG_HOME": "%E"})
        self.assertEqual(set(units["mios-shell-settings.path"]["Path"]["PathChanged"]), set(layers))
        service = units["mios-shell-settings.service"]["Service"]
        name, value = service["Environment"].split("=")
        self.assertEqual(value, "%S/mios/theme", "the directory of the session entry (mios-gen session)")
        with tempfile.TemporaryDirectory() as out:
            self.settings_from(service, dict(os.environ, **{name: out}))


class Profiles(unittest.TestCase):
    def setUp(self):
        self.profiles = ssot()["host"]["tuning"]["profiles"]

    def test_every_desktop_power_mode_is_a_mios_profile(self):
        """tuned-ppd refuses to start when a mapped profile does not exist."""
        conf = configparser.ConfigParser()
        conf.read(os.path.join(ROOT, "etc/tuned/ppd.conf"))
        self.assertEqual(set(conf["profiles"]), {"power-saver", "balanced", "performance"})
        for section in ("profiles", "battery"):
            for mode, profile in (conf[section] if section in conf else {}).items():
                self.assertIn(profile, self.profiles, f"[{section}] {mode}")

    def test_an_install_selects_only_mios_profiles_and_keeps_the_chosen_mode(self):
        with open(os.path.join(ROOT, "automation/41-services.sh")) as f:
            step = "".join(x for x in f if "tuned-adm profile" in x or x.startswith("_mode="))
        with tempfile.TemporaryDirectory() as tmp:
            shutil.copy(os.path.join(ROOT, "etc/tuned/ppd.conf"), tmp)
            for active, mode, want in (("mios-host-performance", "performance", ""), ("mios-host-powersave", "power-saver", ""),
                                       ("throughput-performance", "performance", "profile mios-host-performance"),
                                       ("throughput-performance", None, "profile mios-host")):
                Path(tmp, "active_profile").write_text(active + "\n")
                Path(tmp, "ppd_base_profile").write_text(mode + "\n") if mode else Path(tmp, "ppd_base_profile").unlink()
                script = f'set -euo pipefail\ntuned-adm() {{ echo "$@"; }}\n{step.replace("/etc/tuned", tmp)}'
                got = subprocess.run(["bash", "-c", script], capture_output=True, text=True)
                self.assertEqual((got.returncode, got.stdout.strip()), (0, want), (active, got.stderr))

    def test_the_power_saver_caps_the_gpu_and_gives_the_limit_back(self):
        """Two GPUs, one without a settable limit."""
        profile = self.profiles["mios-host-powersave"]
        hook = profile["script"]["script"]
        self.assertTrue(hook.startswith("/usr/lib/tuned/profiles/"), "TuneD ignores a script outside its profile directories")
        self.assertTrue(os.access(ROOT + hook, os.X_OK))
        self.assertIn("/usr/lib/tuned/profiles", ssot()["security"]["fapolicyd_trust"]["roots"], "fapolicyd refuses the script")
        fake = ('nvidia-smi() { case $1 in --query*) printf "0, 450.00\\n1, [N/A]\\n" ;; *) echo "$@" >&2 ;; esac; }\n')
        with open(ROOT + hook) as f:
            script = fake + f.read()
        env = dict(os.environ, TUNED_gpu_power_pct=str(profile["variables"]["gpu_power_pct"]))
        for argument, want in (("start", "-i 0 -pl 247"), ("verify", ""), ("stop", "-i 0 -pl 450")):
            got = subprocess.run(["sh", "-c", script, "hook", argument], env=env, capture_output=True, text=True)
            self.assertEqual(got.stderr.strip(), want)


if __name__ == "__main__":
    unittest.main()
