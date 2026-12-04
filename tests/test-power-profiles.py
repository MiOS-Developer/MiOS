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
        # A real executable on a private PATH works under both dash and Fedora's bash-as-sh;
        # dash rejects a function named nvidia-smi before it can exercise the hook at all.
        with tempfile.TemporaryDirectory(prefix="mios-power-hook-") as bindir:
            fake = Path(bindir, "nvidia-smi")
            fake.write_text('#!/bin/sh\ncase $1 in --query*) printf "0, 450.00\\n1, [N/A]\\n" ;; *) echo "$@" >&2 ;; esac\n')
            fake.chmod(0o755)
            env = dict(os.environ, PATH=bindir + os.pathsep + os.defpath,
                       TUNED_gpu_power_pct=str(profile["variables"]["gpu_power_pct"]))
            for argument, want in (("start", "-i 0 -pl 247"), ("verify", ""), ("stop", "-i 0 -pl 450")):
                got = subprocess.run([ROOT + hook, argument], env=env, capture_output=True, text=True)
                self.assertEqual(got.returncode, 0, got.stderr)
                self.assertEqual(got.stderr.strip(), want)


class ThermalGovernor(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = tmp.name
        for path, value in (("class/hwmon/hwmon0/temp1_label", "Tctl"),
                            ("class/drm/card0/device/hwmon/hwmon1/temp1_input", "45000"),   # an iGPU: no limit to set
                            ("class/drm/card1/device/hwmon/hwmon2/temp1_input", "45000")):
            self.write(path, value)
        self.profile("power", 450)

    def write(self, path, value):
        path = os.path.join(self.root, "sys", path)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(value + "\n")

    EPP = "devices/system/cpu/cpu0/cpufreq/energy_performance_preference"

    def profile(self, epp, watts):
        self.write(self.EPP, epp)
        self.write("class/drm/card1/device/hwmon/hwmon2/power1_cap", str(watts * 1000000))

    def run_at(self, degrees, ticks):
        """The CPU EPP and the GPU limit (W) after `ticks` seconds at this CPU temperature."""
        self.write("class/hwmon/hwmon0/temp1_input", str(degrees * 1000))
        r = subprocess.run([sys.executable, f"{ROOT}/usr/libexec/mios/mios-thermald", "daemon", "--ticks", str(ticks), "--dt", "1",
                            "--mock", "--sysfs-root", self.root], capture_output=True, text=True, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        sys_ = Path(self.root, "sys")
        return ((sys_ / self.EPP).read_text().strip(),
                int((sys_ / "class/drm/card1/device/hwmon/hwmon2/power1_cap").read_text()) // 1000000)

    def test_a_cool_machine_keeps_the_profile(self):
        self.assertEqual(self.run_at(45, 3), ("power", 450))

    def test_a_hot_machine_gets_the_profile_back(self):
        self.assertEqual(self.run_at(82, 3), ("power", 360), "never above the profile's own CPU setting")
        self.assertEqual(self.run_at(60, 12), ("power", 450))

    def test_a_profile_chosen_while_hot_wins(self):
        self.run_at(82, 3)
        self.profile("balance_performance", 247)
        self.assertEqual(self.run_at(82, 3), ("balance_power", 197))
        self.assertEqual(self.run_at(60, 12), ("balance_performance", 247))

    def test_profiles_that_differ_only_in_the_cpu_keep_the_gpu_limit(self):
        for epp in ("balance_performance", "performance") * 2:
            self.write(self.EPP, epp)
            self.assertEqual(self.run_at(82, 3), ("balance_power", 360))
        self.assertEqual(self.run_at(60, 12), ("performance", 450))

    def test_the_temperature_of_every_gpu_counts(self):
        self.write("class/drm/card0/device/hwmon/hwmon1/temp1_input", "82000")
        self.assertEqual(self.run_at(45, 3), ("power", 360))

    def test_an_nvidia_gpu_is_limited_and_given_back(self):
        """nvidia-smi is a process: the daemon runs it every few seconds, not on every tick."""
        loader = importlib.machinery.SourceFileLoader("thermald", f"{ROOT}/usr/libexec/mios/mios-thermald")
        thermald = importlib.util.module_from_spec(importlib.util.spec_from_loader("thermald", loader))
        loader.exec_module(thermald)
        limits, queries = [450.0], []

        def cpu_temp(_):
            limits.append(limits[-1])   # one entry per tick
            return (82.0 if len(limits) < 20 else 60.0), "fake"

        def set_limit(_, watts):
            limits[-1] = watts
            return True
        patch = unittest.mock.patch
        with patch.multiple(thermald.ThermalSensors, read_cpu_temp=cpu_temp, read_cpufreq_and_epp=lambda _: ("power", 3000.0, 1),
                            query_nvidia=lambda _: queries.append(1) or (45.0, 50.0, limits[-1])), \
                patch.multiple(thermald.ThermalActuator, set_cpu_epp=lambda *_: True, set_gpu_power_cap=set_limit), \
                patch.multiple(thermald, load_state=lambda _: None, save_state=lambda *_: None), \
                patch("time.monotonic", lambda: len(limits)), patch("glob.glob", lambda _: []), patch("os.path.isdir", lambda _: True):
            thermald.run_daemon(1.0, ticks_limit=50, dt_step=1.0)
        self.assertEqual((limits[18], limits[-1]), (360.0, 450.0))
        self.assertLessEqual(len(queries), 10)


class SettingsNames(unittest.TestCase):
    def test_gnome_settings_shows_the_mios_names(self):
        rows = [r for r in ssot()["desktop"]["topbar"]["power_profiles"] if "settings" in r]
        self.assertEqual({r["profile"] for r in rows}, {"power-saver", "balanced", "performance"})
        with tempfile.TemporaryDirectory() as tmp:
            out = os.path.join(tmp, "en_US/LC_MESSAGES/gnome-control-center-2.0.mo")
            env = dict(os.environ, MIOS_VENDOR_TOML=f"{ROOT}/usr/share/mios/mios.toml", MIOS_HOST_TOML="/nonexistent",
                       MIOS_USER_TOML="/nonexistent")
            subprocess.run([sys.executable, f"{ROOT}/usr/libexec/mios/mios-settings-names", out], env=env, check=True, timeout=60)
            names = gettext.translation("gnome-control-center-2.0", tmp, ["en_US"])
        for r in rows:
            self.assertEqual(names.pgettext("Power profile", r["settings"]).replace("_", ""), r["label"])
        self.assertEqual(names.gettext("Power Mode"), "Power Mode", "every other text stays")

    @unittest.skipUnless(shutil.which("gnome-control-center"), "GNOME Settings missing")
    def test_the_installed_settings_app_still_uses_these_names(self):
        app = Path(shutil.which("gnome-control-center")).read_bytes()
        names = [r["settings"] for r in ssot()["desktop"]["topbar"]["power_profiles"] if "settings" in r]
        self.assertEqual([n for n in names if f"Power profile\x04{n}\0".encode() not in app], [])


# A power-profiles service and a GameMode service on a private bus. Each write and call is appended to the log.
SERVICES = r"""
import sys
from gi.repository import Gio, GLib
address, log = sys.argv[1:]
PPD, GAME = "org.freedesktop.UPower.PowerProfiles", "com.feralinteractive.GameMode"
state = {"ActiveProfile": "balanced"}
XML = '''<node><interface name="%s">
  <property name="ActiveProfile" type="s" access="readwrite"/><property name="Profiles" type="aa{sv}" access="read"/>
  <property name="PerformanceDegraded" type="s" access="read"/><property name="ActiveProfileHolds" type="aa{sv}" access="read"/>
</interface><interface name="%s">
  <method name="RegisterGame"><arg type="i" direction="in"/><arg type="i" direction="out"/></method>
  <method name="UnregisterGame"><arg type="i" direction="in"/><arg type="i" direction="out"/></method>
  <method name="QueryStatus"><arg type="i" direction="in"/><arg type="i" direction="out"/></method>
</interface></node>''' % (PPD, GAME)
bus = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT
                                              | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
def note(text):
    with open(log, "a") as f: f.write(text + "\n")
def get(c, sender, path, iface, prop):
    return {"ActiveProfile": GLib.Variant("s", state["ActiveProfile"]), "PerformanceDegraded": GLib.Variant("s", ""),
            "ActiveProfileHolds": GLib.Variant("aa{sv}", []),
            "Profiles": GLib.Variant("aa{sv}", [{"Profile": GLib.Variant("s", p)} for p in ("power-saver", "balanced", "performance")])}[prop]
def put(c, sender, path, iface, prop, value):
    state[prop] = value.unpack(); note(state[prop])
    c.emit_signal(None, path, "org.freedesktop.DBus.Properties", "PropertiesChanged", GLib.Variant("(sa{sv}as)", (iface, {prop: value}, [])))
    return True
def call(c, sender, path, iface, method, args, invocation):
    note(method); invocation.return_value(GLib.Variant("(i)", (2 if method == "QueryStatus" else 0,)))
ppd, game = Gio.DBusNodeInfo.new_for_xml(XML).interfaces
bus.register_object("/" + PPD.replace(".", "/"), ppd, None, get, put)
bus.register_object("/" + GAME.replace(".", "/"), game, call, None, None)
for name in (PPD, GAME): Gio.bus_own_name_on_connection(bus, name, Gio.BusNameOwnerFlags.NONE, None, None)
note("ready")
GLib.MainLoop().run()
"""
# settings(): GNOME Settings selects a mode, without the panel.
SHELL = """import Quickshell
import Quickshell.Io
import Quickshell.Services.UPower
ShellRoot { IpcHandler { target: "power"
    function select(name: string): void { PowerModes.select(name) }
    function settings(): void { PowerProfiles.profile = PowerProfile.Balanced }
    function active(): string { return PowerModes.active } } }
"""


@unittest.skipUnless(shutil.which("quickshell") and shutil.which("dbus-daemon") and shutil.which("gamemoded"),
                     "quickshell, dbus-daemon or gamemoded missing")
class Panel(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-power-")
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.log = Path(self.tmp, "log")
        runtime = os.path.join(self.tmp, "run")
        os.mkdir(runtime, 0o700)
        # Its own runtime folder: a second document portal would unmount the one of the running desktop.
        bus = self.spawn(["dbus-daemon", "--session", "--nofork", "--print-address"],
                         env=dict(os.environ, XDG_RUNTIME_DIR=runtime), stdout=subprocess.PIPE, text=True)
        self.addCleanup(bus.stdout.close)
        address = bus.stdout.readline().strip()
        self.spawn([sys.executable, "-c", SERVICES, address, str(self.log)])
        self.until(lambda: "ready" in self.seen())
        shutil.copy(f"{ROOT}/usr/share/mios/quickshell/PowerModes.qml", self.tmp)
        self.shell = os.path.join(self.tmp, "shell.qml")
        Path(self.shell).write_text(SHELL)
        tuned_adm = Path(self.tmp, "tuned-adm")
        tuned_adm.write_text(f"#!/bin/sh\necho tuned-adm $1 >> {self.log}\n")
        tuned_adm.chmod(0o755)
        self.env = dict(os.environ, QT_QPA_PLATFORM="offscreen", XDG_RUNTIME_DIR=runtime,
                        PATH=f"{self.tmp}:{os.environ['PATH']}",
                        DBUS_SYSTEM_BUS_ADDRESS=address, DBUS_SESSION_BUS_ADDRESS=address)
        self.panel = self.spawn(["quickshell", "--path", self.shell], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.until(lambda: self.ipc("active") == "balanced")

    def spawn(self, argv, **kw):
        p = subprocess.Popen(argv, **kw)
        self.addCleanup(p.wait, 10)
        self.addCleanup(p.terminate)
        return p

    def ipc(self, *args):
        return subprocess.run(["quickshell", "ipc", "--path", self.shell, "--any-display", "call", "power", *args], env=self.env,
                              capture_output=True, text=True, timeout=20).stdout.strip()

    def seen(self):
        return self.log.read_text().splitlines() if self.log.exists() else []

    def until(self, condition):
        end = time.monotonic() + 15
        while not condition():
            self.assertLess(time.monotonic(), end, f"not reached; the services saw {self.seen()}")
            time.sleep(0.1)

    def test_each_listed_profile_can_be_chosen(self):
        rows = ssot()["desktop"]["topbar"]["power_profiles"]
        self.assertTrue(all(row["label"].startswith("MiOS ") for row in rows), rows)
        for name in (row["profile"] for row in rows):
            self.ipc("select", name)
            self.until(lambda: self.ipc("active") == name)
        self.assertEqual([x for x in self.seen() if x in ("power-saver", "balanced", "performance")][:3],
                         ["power-saver", "balanced", "performance"])

    def play(self):
        """Choose Gaming and forget what the services saw until then."""
        self.ipc("select", "gaming")
        self.until(lambda: self.ipc("active") == "gaming" and "RegisterGame" in self.seen())
        self.assertIn("performance", self.seen())
        self.log.write_text("")

    def test_gaming_ends_before_the_next_profile_applies(self):
        """GameMode puts back the CPU governor that it found at the start, over the profile in force."""
        self.play()
        self.ipc("select", "power-saver")
        self.until(lambda: self.ipc("active") == "power-saver")
        self.assertEqual(self.seen(), ["UnregisterGame", "power-saver"])
        for leave, mode in ((("select", "performance"), "performance"), (("settings",), "balanced")):
            self.play()
            self.ipc(*leave)
            self.until(lambda: self.ipc("active") == mode and "tuned-adm profile" in self.seen())
            self.assertIn("UnregisterGame", self.seen())
            self.assertEqual(self.seen()[-1], "tuned-adm profile")

    def test_gaming_ends_with_the_panel(self):
        """mios-shell.service has KillMode=process."""
        self.play()
        self.panel.terminate()
        self.until(lambda: "UnregisterGame" in self.seen())


if __name__ == "__main__":
    unittest.main()
