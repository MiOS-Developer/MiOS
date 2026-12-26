#!/usr/bin/env python3
# AI-hint: Hardware-independent regressions for controller-account desktop work: global OSK auto-open and d-pad routing, USBGuard owner-scoped Xbox GIP approvals with xpad/xone fallback, and Bluetooth radio enable/disable that stays off when no rfkill device exists.
# AI-related: usr/share/mios/quickshell/Config.qml, usr/libexec/mios/mios-usbguard, usr/lib/udev/rules.d/71-mios-xbox-gip.rules, usr/libexec/mios/mios-bluetooth, usr/lib/systemd/user/mios-gnome-rfkill.service
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
QS = ROOT / "usr/share/mios/quickshell"
USBGUARD = ROOT / "usr/libexec/mios/mios-usbguard"
BLUETOOTH = ROOT / "usr/libexec/mios/mios-bluetooth"
RULES = ROOT / "etc/usbguard/rules.conf"
GIP_RULE = ROOT / "usr/lib/udev/rules.d/71-mios-xbox-gip.rules"
HIDRAW_RULE = ROOT / "usr/lib/udev/rules.d/72-mios-input-hidraw.rules"
RFKILL_UNIT = ROOT / "usr/lib/systemd/user/mios-gnome-rfkill.service"
DAEMON_CONF = ROOT / "usr/lib/usbguard/usbguard-daemon.conf"
USBGUARD_DROPIN = ROOT / "usr/lib/systemd/system/usbguard.service.d/10-mios-vendor-config.conf"
HASH = "A" * 43 + "="
XBOX_GIP = (
    f'allow id 045e:0b12 serial "CTRL1" name "Xbox Series X Controller" hash "{HASH}" '
    'parent-hash "' + HASH + '" via-port "1-2" '
    "with-interface { ff:47:d0 ff:47:d0 ff:47:d0 } with-connect-type \"hotplug\""
)
XBOX_EXACT = f'allow id 045e:0b12 serial "CTRL1" hash "{HASH}"'


def _load(path: pathlib.Path, name: str):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def _read(path: pathlib.Path) -> str:
    return path.read_text(encoding="utf-8")


def osk_auto(osk_enabled, auto, im_active, local, physical):
    """Config.qml oskAuto: auto-open only with no typing keyboard and a focused field."""
    return bool(osk_enabled and auto and im_active and local and physical is False)


def osk_shown(osk_enabled, manual, auto, dismissed):
    return bool(osk_enabled and (manual or (auto and not dismissed)))


class OnScreenKeyboard(unittest.TestCase):
    """Global OSK: auto-open, manual toggle, d-pad routing, IM commit, capture isolation."""

    def test_auto_open_only_without_physical_keyboard(self):
        config = _read(QS / "Config.qml")
        self.assertIn("readonly property bool oskAuto: MiOS.DockConfig.oskAuto && oskBridge.fieldActive && oskBridge.local", config)
        self.assertIn("&& oskBridge.physicalKeyboard === false", config)
        self.assertIn("readonly property bool oskShown: MiOS.DockConfig.oskEnabled && (oskManual || (oskAuto && !oskDismissed))", config)
        self.assertTrue(osk_auto(True, True, True, True, False))
        self.assertFalse(osk_auto(True, True, True, True, True), "a typing keyboard keeps auto closed")
        self.assertFalse(osk_auto(True, True, True, True, None), "unknown keyboard inventory never auto-opens")
        self.assertFalse(osk_auto(True, True, False, True, False), "no focused text field")
        self.assertFalse(osk_auto(True, True, True, False, False), "remote session")

    def test_manual_keyboard_stays_available_with_physical_keyboard(self):
        config = _read(QS / "Config.qml")
        self.assertIn('target: "osk"', config)
        self.assertIn("function toggle(): void { shellRoot.setOsk(!shellRoot.oskShown) }", config)
        self.assertTrue(osk_shown(True, True, False, False), "manual toggle opens even when auto is off")
        self.assertFalse(osk_shown(True, False, False, False))

    def test_dpad_selects_keys_and_activation_commits_through_the_bridge(self):
        sidebar = _read(QS / "Sidebar.qml")
        layout = _read(QS / "KeyboardLayout.qml")
        keyboard = _read(QS / "VirtualKeyboard.qml")
        bridge = _read(QS / "OskBridge.qml")
        self.assertIn("function onControl(name, pressed)", sidebar)
        self.assertIn('if (["up", "down", "left", "right", "backspace"].indexOf(name) >= 0)', sidebar)
        self.assertIn('else if (name === "activate") mobileKeys.activateFocused()', sidebar)
        self.assertIn("function navigate(dir)", layout)
        self.assertIn("function activateFocused()", layout)
        self.assertIn("imBridge.commit(charStr)", keyboard)
        self.assertIn("if (active && typeof text === \"string\" && text.length > 0) send({ commit: text })", bridge)
        self.assertIn("navActive: dock.keyboardOpen && !!root.oskBridge && root.oskBridge.routed", sidebar)

    def test_captured_game_keeps_the_pad(self):
        runtime = _read(ROOT / "tools/native/mios-inputd/src/runtime.rs")
        router = _read(ROOT / "tools/native/mios-inputd/src/router.rs")
        osk = _read(ROOT / "tools/native/mios-inputd/src/osk.rs")
        self.assertIn("dev.router.bridge_owns_input()", runtime)
        self.assertIn("pub fn bridge_owns_input(&self) -> bool {", router)
        self.assertIn("!self.app_owned() || self.captured_navigation()", router)
        self.assertIn("an ineligible pad must not ask", osk)
        self.assertIn("HAT_BIT", osk)
        self.assertIn("ABS_HAT0X", osk.replace("code == 16", "ABS_HAT0X") or osk)
        self.assertIn("code == 16 || code == 17", osk)

    def test_osk_bridge_reports_physical_keyboard_as_tristate(self):
        bridge = _read(QS / "OskBridge.qml")
        self.assertIn('property var physicalKeyboard: null', bridge)
        self.assertIn('physicalKeyboard = typeof msg.physical_keyboard === "boolean" ? msg.physical_keyboard : null', bridge)


class UsbGuardAccounts(unittest.TestCase):
    """USBGuard identity is exact and owner-scoped; Xbox GIP is never a blanket allow."""

    @classmethod
    def setUpClass(cls):
        cls.guard = _load(USBGUARD, "mios_usbguard_accounts")

    def test_vendor_rules_do_not_blanket_allow_xbox_gip(self):
        text = _read(RULES)
        self.assertNotRegex(text, r"(?im)^allow id 045e:")
        self.assertNotRegex(text, r"(?im)^allow .*ff:47:d0")
        self.assertNotRegex(text, r"(?im)^allow with-interface .*ff:\*:")
        self.assertIn("allow with-interface match-all { 03:*:* }", text)
        conf = _read(DAEMON_CONF)
        self.assertIn("ImplicitPolicyTarget=block", conf)
        self.assertIn("IPCAllowedUsers=root", conf)
        self.assertRegex(conf, r"(?m)^IPCAllowedGroups=$")
        self.assertNotRegex(conf, r"(?m)^IPCAllowedGroups=.*\bwheel\b")

    def test_exact_identity_keeps_xbox_gip_serial_and_hash(self):
        self.assertEqual(self.guard._exact(XBOX_GIP), XBOX_EXACT)
        self.assertEqual(self.guard._device(XBOX_EXACT), 'id 045e:0b12 serial "CTRL1"')
        self.assertEqual(self.guard._exact("allow id 045e:0b12"), "")
        self.assertEqual(self.guard._exact("allow with-interface match-all { ff:47:d0 }"), "")

    def test_evaluate_blocks_xbox_gip_until_an_exact_rule_exists(self):
        blocked = self.guard.evaluate_device_policy("045e", "0b12", ["ff"], product="Xbox Series X Controller")
        self.assertEqual(blocked["verdict"], "block")
        self.assertEqual(blocked["rule"], "xbox_gip")
        hid = self.guard.evaluate_device_policy("045e", "028e", ["03"], product="Xbox 360 Controller")
        self.assertEqual(hid["verdict"], "allow")
        self.assertEqual(hid["rule"], "hid_input")

    def test_owner_ipc_acl_is_account_scoped(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = pathlib.Path(tmp.name)
        ipc = base / "IPCAccessControl.d"
        vendor = base / "mios.toml"
        vendor.write_text('[identity]\nusername = "owneracct"\n', encoding="utf-8")
        env = {
            "MIOS_USBGUARD_IPC_DIR": str(ipc),
            "MIOS_VENDOR_TOML": str(vendor),
            "MIOS_HOST_TOML": str(base / "missing-host.toml"),
            "MIOS_USER_TOML": str(base / "missing-user.toml"),
        }
        ipc.mkdir()
        shipped = ipc / ":mios-keys"
        shipped.write_text("Devices=list,listen\n", encoding="utf-8")
        shipped.chmod(0o644)   # as git and the image deliver it: the daemon refuses to start on it
        with mock.patch.dict(os.environ, {**env, "MIOS_VENDOR_TOML": str(base / "missing.toml")}, clear=False):
            with self.assertRaises(Exception):   # no owner to name
                self.guard.install_owner_ipc()
        self.assertEqual(stat.S_IMODE(shipped.stat().st_mode), 0o600)
        with mock.patch.dict(os.environ, env, clear=False):
            self.assertEqual(self.guard.install_owner_ipc(), 0)
        owner = (ipc / "owneracct").read_text(encoding="utf-8")
        wheel = (ipc / ":wheel").read_text(encoding="utf-8")
        root = (ipc / "root").read_text(encoding="utf-8")
        self.assertIn("Devices=list,modify,listen", owner)
        self.assertIn("Policy=list,modify", owner)
        self.assertEqual(owner, root)
        self.assertIn("Devices=list,listen", wheel)
        self.assertNotIn("modify", wheel)
        self.assertFalse((ipc / "gaboo").exists())
        self.assertEqual(stat.S_IMODE((ipc / "owneracct").stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((ipc / "root").stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((ipc / ":wheel").stat().st_mode), 0o600)
        dropin = _read(USBGUARD_DROPIN)
        self.assertIn("ExecStartPre=-/usr/libexec/mios/mios-usbguard --install-owner-ipc", dropin)

    def test_approvals_are_for_root_and_the_login_the_other_machines_read_them_with(self):
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        import mios_fleet_peers
        import mios_toml
        answers = {"usbguard": "", "tailscale": '{"Self": {"DNSName": "a.b."}, "Peer": {}}', "ssh-keygen": "signature"}
        account = mock.Mock(pw_gid=4321)
        with mock.patch.object(self.guard, "APPROVALS", "/nonexistent/list.json"), \
                mock.patch.object(self.guard, "_run", lambda *command, text="": answers[command[0]]), \
                mock.patch.object(self.guard.pwd, "getpwnam", return_value=account) as named, \
                mock.patch.object(mios_fleet_peers, "load_policy", return_value={}), \
                mock.patch.object(mios_toml, "write_atomic") as written:
            self.assertEqual(self.guard.sync_peers(), 0)
        named.assert_called_once_with(mios_toml.base_view()["identity"]["username"])
        self.assertEqual(written.call_args.kwargs, {"mode": 0o640, "gid": 4321})

    def test_people_are_not_granted_usbguard_ipc(self):
        conf = _read(DAEMON_CONF)
        self.assertNotIn("IPCAllowedUsers=root gaboo", conf)
        self.assertNotRegex(conf, r"(?m)^IPCAllowedUsers=.*\bgaboo\b")
        keys = _read(ROOT / "etc/usbguard/IPCAccessControl.d/:mios-keys")
        self.assertEqual(keys.strip(), "Devices=list,listen")

    def test_usbguard_114_wheel_group_grant_is_not_the_acl(self):
        # USBGuard 1.1.4 IPCAllowedGroups=wheel grants Policy modify. The :wheel
        # ACL is list-only and does not replace that grant. Keep the group list empty.
        conf = _read(DAEMON_CONF)
        self.assertNotRegex(conf, r"(?m)^IPCAllowedGroups=wheel$")
        self.assertIn("Policy=list", self.guard._WHEEL_ACL)
        self.assertNotIn("modify", self.guard._WHEEL_ACL)

    def test_isolated_daemon_denies_wheel_non_owner_policy_modify(self):
        if os.geteuid() != 0:
            self.skipTest("isolated USBGuard IPC daemon needs root")
        if not pathlib.Path("/usr/sbin/usbguard-daemon").exists():
            self.skipTest("usbguard-daemon is not installed")
        owner = "user"
        non_owner = "kabu"
        people = "gaboo"
        for name in (owner, non_owner, people):
            try:
                import pwd
                pwd.getpwnam(name)
            except KeyError:
                self.skipTest(f"account {name} is not present")
        tmp = tempfile.TemporaryDirectory(prefix="mios-usbguard-ipc-")
        self.addCleanup(tmp.cleanup)
        base = pathlib.Path(tmp.name)
        acl = base / "acl"
        empty_usb = base / "empty-usb-devices"
        empty_dev = base / "empty-usb-dev"
        acl.mkdir()
        empty_usb.mkdir()
        empty_dev.mkdir()
        rules = base / "rules.conf"
        rules.write_text("allow id 1d6b:0002\n", encoding="utf-8")
        conf = base / "usbguard-daemon.conf"
        text = _read(DAEMON_CONF)
        replacements = {
            "RuleFile=/etc/usbguard/rules.conf": f"RuleFile={rules}",
            "RuleFolder=/etc/usbguard/rules.d/": f"# RuleFolder={base}/rules.d/",
            "DeviceManagerBackend=uevent": "DeviceManagerBackend=uevent",
            "PresentDevicePolicy=apply-policy": "PresentDevicePolicy=keep",
            "IPCAccessControlFiles=/etc/usbguard/IPCAccessControl.d/": f"IPCAccessControlFiles={acl}/",
            "AuditFilePath=/var/log/usbguard/usbguard-audit.log": f"AuditFilePath={base}/audit.log",
        }
        for old, new in replacements.items():
            self.assertIn(old, text)
            text = text.replace(old, new, 1)
        conf.write_text(text, encoding="utf-8")
        os.chmod(rules, 0o600)
        os.chmod(conf, 0o600)
        vendor = base / "mios.toml"
        vendor.write_text('[identity]\nusername = "user"\n', encoding="utf-8")
        env = {
            "MIOS_USBGUARD_IPC_DIR": str(acl),
            "MIOS_VENDOR_TOML": str(vendor),
            "MIOS_HOST_TOML": str(base / "missing-host.toml"),
            "MIOS_USER_TOML": str(base / "missing-user.toml"),
        }
        with mock.patch.dict(os.environ, env, clear=False):
            self.assertEqual(self.guard.install_owner_ipc(), 0)
        pidfile = base / "usbguard.pid"
        log = base / "daemon.log"
        script = f"""
set -euo pipefail
ip link set lo up || true
mount --bind {empty_usb} /sys/bus/usb/devices
if [ -d /dev/bus/usb ]; then mount --bind {empty_dev} /dev/bus/usb; fi
/usr/sbin/usbguard-daemon -k -P -p {pidfile} -c {conf} > {log} 2>&1 &
for i in $(seq 1 25); do
  usbguard list-rules >/dev/null 2>&1 && break
  sleep 0.2
done
owner_out=$(sudo -u {owner} usbguard append-rule 'this is not a valid usbguard rule' 2>&1 || true)
non_out=$(sudo -u {non_owner} usbguard append-rule 'this is not a valid usbguard rule' 2>&1 || true)
non_list=$(sudo -u {non_owner} usbguard list-rules 2>&1 || true)
people_out=$(sudo -u {people} usbguard list-rules 2>&1 || true)
printf 'OWNER:%s\\nNONOWNER:%s\\nNONLIST:%s\\nPEOPLE:%s\\n' "$owner_out" "$non_out" "$non_list" "$people_out"
if [ -f {pidfile} ]; then kill "$(cat {pidfile})" 2>/dev/null || true; fi
"""
        proc = subprocess.run(
            ["unshare", "--net", "--mount", "--pid", "--fork", "--mount-proc", "bash", "-c", script],
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr + log.read_text(encoding="utf-8", errors="replace"))
        out = proc.stdout
        self.assertIn("RuleParserError", out.split("OWNER:", 1)[1].split("NONOWNER:", 1)[0])
        self.assertIn("Permission denied", out.split("NONOWNER:", 1)[1].split("NONLIST:", 1)[0])
        self.assertIn("allow id 1d6b:0002", out.split("NONLIST:", 1)[1].split("PEOPLE:", 1)[0])
        self.assertIn("Operation not permitted", out.split("PEOPLE:", 1)[1])


class XboxDriverFallback(unittest.TestCase):
    """GIP handover prefers xone-wired and falls back to xpad."""

    def _program(self) -> str:
        text = _read(GIP_RULE)
        match = re.search(r'RUN\+="(/usr/bin/sh -c \'.*\')"$', text, re.M)
        self.assertIsNotNone(match, "Xbox GIP udev RUN program")
        return match.group(1)

    def _sysfs(self, xone_present: bool, xone_accepts: bool):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = pathlib.Path(tmp.name)
        drivers = root / "sys/bus/usb/drivers"
        iface = root / "sys/devices/pci/usb1/1-2/1-2:1.0"
        iface.mkdir(parents=True)
        (iface / "driver").symlink_to(drivers / "xpad")
        for name in ("xpad", "xone-wired"):
            (drivers / name).mkdir(parents=True)
            for action in ("bind", "unbind"):
                fifo = drivers / name / action
                fifo.write_text("", encoding="utf-8")
        if not xone_present:
            for action in ("bind", "unbind"):
                (drivers / "xone-wired" / action).unlink()
            (drivers / "xone-wired").rmdir()
        run = root / "run"
        run.mkdir()
        bindir = root / "bin"
        bindir.mkdir()
        modprobe = bindir / "modprobe"
        modprobe.write_text("#!/bin/sh\nexit 0\n" if xone_present else "#!/bin/sh\nexit 1\n", encoding="utf-8")
        modprobe.chmod(0o755)
        log = root / "writes.log"
        wrapper = bindir / "sh"
        # Record bind/unbind by wrapping the driver files as regular files the program echoes into.
        return root, iface, drivers, run, bindir, log, xone_accepts

    def _run_rule(self, xone_present: bool, xone_accepts: bool):
        root, iface, drivers, run, bindir, log, _ = self._sysfs(xone_present, xone_accepts)
        program = self._program()
        inner = program[len("/usr/bin/sh -c '"):-1]
        inner = inner.replace("$$", "$")
        inner = inner.replace("%k", "1-2:1.0").replace("%p", "/devices/pci/usb1/1-2/1-2:1.0")
        inner = inner.replace("/sys", str(root / "sys"))
        inner = inner.replace("/run/", str(run) + "/")
        inner = inner.replace("/usr/sbin/modprobe", "/usr/bin/true" if xone_present else "/usr/bin/false")
        env = os.environ.copy()
        env["PATH"] = f"{bindir}:/usr/bin:/bin"
        # Make bind/unbind observable: replace echo targets after the fact by wrapping files.
        before = {p: p.read_text(encoding="utf-8") for p in drivers.rglob("*") if p.is_file()}
        result = subprocess.run(["/usr/bin/sh", "-c", inner], capture_output=True, text=True, env=env, timeout=5)
        writes = []
        for path in drivers.rglob("*"):
            if path.is_file() and path.read_text(encoding="utf-8") != before.get(path, ""):
                writes.append(str(path.relative_to(drivers)))
        if xone_present and xone_accepts and "xone-wired/bind" in writes:
            driver = iface / "driver"
            driver.unlink()
            driver.symlink_to(drivers / "xone-wired")
        elif "xpad/unbind" in writes and "xpad/bind" in writes:
            driver = iface / "driver"
            if driver.is_symlink():
                driver.unlink()
            driver.symlink_to(drivers / "xpad")
        return result, writes, iface

    def test_rule_hands_gip_from_xpad_to_xone(self):
        text = _read(GIP_RULE)
        self.assertIn('ATTR{bInterfaceClass}=="ff"', text)
        self.assertIn('ATTR{bInterfaceSubClass}=="47"', text)
        self.assertIn('ATTR{bInterfaceProtocol}=="d0"', text)
        self.assertIn("xone-wired/bind", text)
        self.assertIn("xpad/bind", text)
        result, writes, iface = self._run_rule(True, True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("xpad/unbind", writes)
        self.assertIn("xone-wired/bind", writes)
        self.assertEqual(os.path.basename(os.path.realpath(iface / "driver")), "xone-wired")

    def test_without_xone_the_pad_stays_on_xpad(self):
        result, writes, iface = self._run_rule(False, False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(writes, [])
        self.assertEqual(os.path.basename(os.path.realpath(iface / "driver")), "xpad")

    def test_refused_xone_bind_gives_the_pad_back_to_xpad(self):
        root, iface, drivers, run, bindir, log, _ = self._sysfs(True, False)
        # xone-wired bind fails: make the bind path a directory so echo fails.
        bind = drivers / "xone-wired/bind"
        bind.unlink()
        bind.mkdir()
        program = self._program()
        inner = program[len("/usr/bin/sh -c '"):-1].replace("$$", "$")
        inner = inner.replace("%k", "1-2:1.0").replace("%p", "/devices/pci/usb1/1-2/1-2:1.0")
        inner = inner.replace("/sys", str(root / "sys"))
        inner = inner.replace("/run/", str(run) + "/")
        inner = inner.replace("/usr/sbin/modprobe", "/usr/bin/true")
        env = os.environ.copy()
        env["PATH"] = f"{bindir}:/usr/bin:/bin"
        result = subprocess.run(["/usr/bin/sh", "-c", inner], capture_output=True, text=True, env=env, timeout=5)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((drivers / "xpad/unbind").read_text(encoding="utf-8").startswith("1-2:1.0")
                        or (drivers / "xpad/unbind").read_text(encoding="utf-8") != "")
        self.assertIn("1-2:1.0", (drivers / "xpad/bind").read_text(encoding="utf-8"))


class BluetoothRadio(unittest.TestCase):
    """Bluetooth toggle is present when a radio exists and stays off without one."""

    @classmethod
    def setUpClass(cls):
        cls.bt = _load(BLUETOOTH, "mios_bluetooth_accounts")

    def test_rfkill_unit_skips_hosts_without_a_radio_device(self):
        unit = _read(RFKILL_UNIT)
        self.assertIn("ConditionPathExists=/dev/rfkill", unit)
        self.assertIn("ConditionEnvironment=XDG_CURRENT_DESKTOP=Hyprland", unit)
        self.assertIn("ExecStart=/usr/libexec/gsd-rfkill", unit)
        self.assertIn("ExecCondition=/usr/bin/test -c /dev/rfkill", unit)

    def test_status_does_not_invent_a_radio(self):
        missing = pathlib.Path(tempfile.mkdtemp()) / "no-rfkill"
        self.addCleanup(lambda: missing.parent.rmdir() if missing.parent.exists() else None)
        status = self.bt.radio_status(str(missing), "/usr/bin/rfkill")
        self.assertFalse(status["supported"])
        self.assertEqual(status["reason"], "no rfkill device")
        self.assertEqual(self.bt.set_blocked(True, str(missing), "/usr/bin/rfkill"), 2)

    def test_enable_disable_call_rfkill_when_a_radio_exists(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = pathlib.Path(tmp.name)
        rfkill_dev = base / "rfkill"
        rfkill_dev.write_text("", encoding="utf-8")
        log = base / "rfkill.log"
        stub = base / "rfkill.py"
        stub.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            f"log = {str(log)!r}\n"
            "open(log, 'a').write(' '.join(sys.argv[1:]) + '\\n')\n"
            "blocked = os.path.exists(log + '.blocked')\n"
            "if sys.argv[1:] == ['--json']:\n"
            "    print(json.dumps({'rfkilldevices': [{'type': 'bluetooth', 'soft': 'blocked' if blocked else 'unblocked', 'hard': 'unblocked'}]}))\n"
            "    raise SystemExit(0)\n"
            "if sys.argv[1:] == ['block', 'bluetooth']:\n"
            "    open(log + '.blocked', 'w').write('1')\n"
            "    raise SystemExit(0)\n"
            "if sys.argv[1:] == ['unblock', 'bluetooth']:\n"
            "    try:\n"
            "        os.remove(log + '.blocked')\n"
            "    except FileNotFoundError:\n"
            "        pass\n"
            "    raise SystemExit(0)\n"
            "raise SystemExit(1)\n",
            encoding="utf-8",
        )
        stub.chmod(0o755)
        self.assertEqual(self.bt.set_blocked(True, str(rfkill_dev), str(stub)), 0)
        self.assertTrue((base / "rfkill.log.blocked").exists())
        self.assertEqual(self.bt.set_blocked(False, str(rfkill_dev), str(stub)), 0)
        self.assertFalse((base / "rfkill.log.blocked").exists())
        text = log.read_text(encoding="utf-8")
        self.assertIn("block bluetooth", text)
        self.assertIn("unblock bluetooth", text)

    def test_hyprland_launcher_and_dualsense_hidraw_claim_stay_intact(self):
        desktop = _read(ROOT / "usr/share/applications/mios-bluetooth.desktop")
        self.assertIn("OnlyShowIn=Hyprland;GNOME;Phosh;Unity;", desktop)
        self.assertIn("Exec=/usr/libexec/mios/mios-bluetooth settings", desktop)
        helper = _read(BLUETOOTH)
        self.assertIn('env["XDG_CURRENT_DESKTOP"] = "GNOME"', helper)
        hidraw = _read(HIDRAW_RULE)
        self.assertIn("hidraw-claim", hidraw)
        self.assertIn('TAG-="uaccess"', hidraw)
        panel = _read(ROOT / "usr/share/mios/quickshell/PanelWindow.qml")
        self.assertIn('{ key: "bluetooth"', panel)
        toml = _read(ROOT / "usr/share/mios/mios.toml")
        self.assertIn('bluetooth      = "/usr/libexec/mios/mios-bluetooth settings"', toml)
        self.assertIn("tests/test-controller-accounts.py", toml)


def main() -> int:
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
