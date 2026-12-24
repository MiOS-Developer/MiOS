#!/usr/bin/env python3
# AI-hint: Tests of mios-keys (ADR-0033 D4-D9): every D6 case with jumping clocks, cancel, postpone, partition, peer reboot, forged records, crash, broken settings, X570. Unprivileged, fakes only.
# AI-related: usr/libexec/mios/mios-keys, usr/share/mios/mios.toml [security.keys], etc/usbguard/rules.conf, etc/usbguard/IPCAccessControl.d/:mios-keys, usr/lib/systemd/system/mios-keys.service
"""Tests for mios-keys.

Safety: the module reads MIOS_KEYS_ROOT and MIOS_KEYS_BIN, so every file is under a throwaway folder and every program
is a fake there, called by absolute path: a fake that cannot run fails, it never falls through to the real systemctl.
The suite refuses to run as root outside a container. ssh-keygen is a wrapper around the real one, used only with
throwaway keys to sign and verify records.
"""
from __future__ import annotations

import base64
import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
import pathlib
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import tomllib
import unittest
from unittest import mock

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parents[2]
if os.geteuid() == 0 and not (os.path.exists("/run/.containerenv") or os.path.exists("/.dockerenv")):
    raise SystemExit("test_mios_keys: refusing to run as root on a machine; run it as an ordinary login")
sys.path.insert(0, str(REPO / "usr/lib/mios"))

SSOT = tomllib.loads((REPO / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
HASH = "A" * 43 + "="
STICK = {"id": "0781:5581", "serial": '"4C530001"', "hash": f'"{"S" * 43}="'}
FIDO = {"id": "1050:0407", "serial": '""', "hash": f'"{"F" * 43}="'}
CRED = base64.b64encode(b"credential-of-the-owner").decode()
PUB = base64.b64encode(b"public-key-of-the-credential").decode()

FAKES = {
    # Each fake logs its call to $FAKE/log and answers from files in $FAKE.
    "usbguard": r'''#!/bin/sh
echo "usbguard $*" >> "$FAKE/log"
[ -e "$FAKE/usbguard-down" ] && exit 1
case "$1" in
  list-devices) cat "$FAKE/devices" 2>/dev/null ;;
  list-rules) cat "$FAKE/rules" 2>/dev/null ;;
  append-rule) n=$(($(wc -l < "$FAKE/rules") + 1)); echo "$n: $2" >> "$FAKE/rules" ;;
  watch) exec sleep 3600 ;;
esac
''',
    "loginctl": r'''#!/bin/sh
echo "loginctl $*" >> "$FAKE/log"
case "$1" in
  list-sessions) for f in "$FAKE"/sessions/*; do [ -e "$f" ] && echo "${f##*/} 1000 user"; done ;;
  show-session) cat "$FAKE/sessions/$2" ;;
esac
''',
    "systemctl": '#!/bin/sh\necho "systemctl $*" >> "$FAKE/log"\n',
    "wall": '#!/bin/sh\nprintf "wall %s\\n" "$(cat)" >> "$FAKE/log"\n',
    "fido2-token": '#!/bin/sh\necho "fido2-token $*" >> "$FAKE/log"\ncat "$FAKE/fido2-token" 2>/dev/null\n',
    "runuser": '#!/bin/sh\nwhile [ "$1" != "--" ]; do shift; done; shift; exec "$@"\n',
    "ssh-keygen": None,   # a link to the real one: only throwaway keys, to sign and verify
    "tailscale": '#!/bin/sh\n[ -e "$FAKE/tailscale.json" ] || exit 1\ncat "$FAKE/tailscale.json"\n',
    "ssh": r'''#!/bin/sh
# The second-to-last argument is the address; $FAKE/../peers/<address> names the peer's folder.
for a in "$@"; do prev2="$prev"; prev="$a"; done
peer="$FAKE/../peers/$prev2"
[ -e "$peer/online" ] || { echo "ssh: connect to host $prev2: No route to host" >&2; exit 255; }
read -r root < "$peer/root"
show() { [ -e "$1" ] && while IFS= read -r l || [ -n "$l" ]; do printf '%s\n' "$l"; done < "$1"; }
case "$prev" in "cat /"*\;*) ;; "cat /"*) f="${prev#cat }"; [ -r "$root$f" ] || exit 1; show "$root$f"; exit 0 ;; esac
show "$root/var/lib/mios/key-presence/record.json"; echo; echo --mios-keys--
show "$root/proc/uptime"; show "$root/proc/sys/kernel/random/boot_id"
''',
    "fido2-assert": r'''#!/usr/bin/env python3
import os, sys
fake = os.environ["FAKE"]
open(os.path.join(fake, "log"), "a").write("fido2-assert " + " ".join(sys.argv[1:]) + "\n")
lines = sys.stdin.read().split("\n")
creds = open(os.path.join(fake, "fido2-creds")).read().split() if os.path.exists(os.path.join(fake, "fido2-creds")) else []
if "-G" in sys.argv:
    if "up=false" not in sys.argv or lines[2] not in creds:
        sys.exit(1)
    print(lines[0]); print(lines[1]); print("AUTHDATA"); print("SIG:" + lines[0] + ":" + lines[2])
else:
    key = open(sys.argv[sys.argv.index("-V") + 1]).read()
    body = "".join(l for l in key.split("\n") if l and not l.startswith("-----"))
    import base64
    cred = base64.b64encode(base64.b64decode(body).replace(b"public-key-of-the-credential", b"credential-of-the-owner")).decode()
    sys.exit(0 if lines[3] == "SIG:" + lines[0] + ":" + cred else 1)
''',
    "fido2-cred": r'''#!/usr/bin/env python3
import base64, os, sys
fake = os.environ["FAKE"]
open(os.path.join(fake, "log"), "a").write("fido2-cred " + " ".join(sys.argv[1:]) + "\n")
lines = sys.stdin.read().split("\n")
cred = base64.b64encode(b"credential-of-the-owner").decode()
if "-M" in sys.argv:
    assert sys.argv[sys.argv.index("-c") + 1] == "2"
    open(os.path.join(fake, "fido2-creds"), "a").write(cred + "\n")
    print("\n".join([lines[0], lines[1], "packed", "AUTH", cred, "SIG"]))
else:
    print(cred); print("-----BEGIN PUBLIC KEY-----"); print(base64.b64encode(b"public-key-of-the-credential").decode())
    print("-----END PUBLIC KEY-----")
''',
}


def load(name: str, path: pathlib.Path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(module)
    return module


def device_line(number: int, d: dict, target: str = "allow") -> str:
    return (f'{number}: {target} id {d["id"]} serial {d["serial"]} name "Key \\"serial\\" x" hash {d["hash"]} '
            f'parent-hash "{HASH}" via-port "1-{number}" with-interface {{ 03:00:00 08:06:50 }} with-connect-type "hotplug"')


RULES = {"fido2": f'allow id {FIDO["id"]} hash {FIDO["hash"]} label "mios-key:fido2"',
         "stick": f'allow id {STICK["id"]} serial {STICK["serial"]} hash {STICK["hash"]} label "mios-key:stick"'}
RULES_FILE = SSOT["security"]["keys"]["usb_rules_file"]


def rules_toml(rules: dict) -> str:
    return "".join(f'[{kind}]\nusb_rule = {json.dumps(rule)}\n' for kind, rule in rules.items() if rule)


def keys_config(**override) -> dict:
    """The shipped [security.keys] with the fixture's machines and enrolled presence credential, plus overrides. The
    USB rules are in each machine's usb_rules_file (RULES)."""
    keys = json.loads(json.dumps(SSOT["security"]["keys"]))
    keys["mode"] = "dry-run"   # the shipped default is "off"; the fleet tests start from a dry run
    keys.update({"machines": ["mios-a", "mios-b", "mios-c"], "fido2": {"credential_id": CRED, "public_key": PUB}})
    keys.update(override)
    return keys


class Fleet(unittest.TestCase):
    """Three machines, each with its own throwaway root, fake programs, SSH host key and boot clock."""

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.tmp = pathlib.Path(folder.name)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        for name, text in FAKES.items():
            if text is None:
                (self.bin / name).symlink_to("/usr/bin/" + name)
                continue
            (self.bin / name).write_text(text)
            (self.bin / name).chmod(0o755)
        (self.tmp / "peers").mkdir()
        self.mk = load("mios_keys_under_test", HERE / "mios-keys")
        self.mk.BIN = str(self.bin)
        self.wall_now = 1_800_000_000.0
        self.patches = [mock.patch("time.time", side_effect=lambda: self.wall_now),
                        mock.patch("mios_fleet_peers.load_policy", return_value={"tag:mios-blade"})]
        for p in self.patches:
            p.start()
            self.addCleanup(p.stop)
        self.nodes, known = {}, ""
        for number, name in enumerate(("mios-a", "mios-b", "mios-c"), 1):
            root, fake = self.tmp / name, self.tmp / f"{name}-fake"
            for d in ("proc/sys/kernel/random", "var/lib/mios/key-presence", "run/mios-keys", "run/motd.d", "proc/1"):
                (root / d).mkdir(parents=True, exist_ok=True)
            (fake / "sessions").mkdir(parents=True)
            (fake / "log").write_text("")
            (fake / "rules").write_text("1: allow with-interface match-all { 03:*:* }\n")
            (fake / "devices").write_text(f'1: allow id 1d6b:0002 serial "" hash "{HASH}" with-interface 09:00:00\n')
            (root / "proc/cmdline").write_text("BOOT_IMAGE=/vmlinuz root=/dev/x quiet\n")
            (root / "proc/sys/kernel/random/boot_id").write_text(f"boot-{name}-1\n")
            (root / "proc/1/comm").write_text("systemd\n")
            rules = root / RULES_FILE.lstrip("/")
            rules.parent.mkdir(parents=True)
            rules.write_text(rules_toml(RULES))
            rules.chmod(0o640)
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", fake / "host"], check=True)
            address = f"100.64.0.{number}"
            known += f"[{address}]:8100 {(fake / 'host.pub').read_text()}"
            peer = self.tmp / "peers" / address
            peer.mkdir()
            (peer / "root").write_text(str(root))
            (peer / "online").write_text("")
            self.nodes[name] = {"root": root, "fake": fake, "address": address, "uptime": 0.0,
                                "node": {"DNSName": f"{name}.example.ts.net.", "OS": "linux", "UserID": 9,
                                         "Tags": ["tag:mios-blade"], "TailscaleIPs": ["fd7a::1", address]}}
        (self.tmp / "known_hosts").write_text(known)
        self.watches = {}

    # -- the fixture's knobs --
    def config(self, name: str, **override) -> dict:
        return {"security": {"keys": keys_config(**override)}, "identity": {"username": "user"}, "ports": {"ssh": 8100},
                "terminal": {"sessions": {"known_hosts_file": str(self.tmp / "known_hosts"), "mesh_identity_file": "/k"}},
                "ssh": {"host_ca": {"host_key_file": str(self.nodes[name]["fake"] / "host.pub")}},
                "tailscale": {"status": {"wsl_source": "windows-host", "windows_cli": f"{self.bin}/tailscale.exe"}},
                "recipes": {"lock-screen": {"windows": f"{self.bin}/rundll32.exe user32.dll,LockWorkStation"},
                            "shutdown": {"windows": f"{self.bin}/shutdown.exe /s /t {{delay_sec}}"},
                            "run-powershell": {"windows": f"{self.bin}/powershell.exe -NoProfile -Command {{cmd}}"}}}

    @contextlib.contextmanager
    def on(self, name: str):
        node = self.nodes[name]
        (node["root"] / "proc/uptime").write_text(f"{node['uptime']:.2f} 0.00\n")
        online = {n for n in self.nodes if (self.tmp / "peers" / self.nodes[n]["address"] / "online").exists()}
        tail = node["fake"] / "tailscale.json"
        if name in online and not (node["fake"] / "alone").exists():
            peers = {n: dict(v["node"], Online=n in online) for n, v in self.nodes.items() if n != name}
            tail.write_text(json.dumps({"Self": node["node"], "Peer": peers}))
        elif tail.exists():
            tail.unlink()
        with mock.patch.multiple(self.mk, ROOT=str(node["root"])), mock.patch.dict(os.environ, {"FAKE": str(node["fake"])}), \
                contextlib.redirect_stdout(io.StringIO()):
            yield node

    def start(self, name: str, **override) -> object:
        with self.on(name) as node:
            s = self.mk.settings(self.config(name, **override))
            watch = self.mk.Watch(s, name, node["uptime"])
        self.watches[name] = watch
        return watch

    def advance(self, seconds: float, *names: str, step: float = 0) -> None:
        """Run the boot clock of every running machine on by `seconds`, step by step, and tick the named ones (all
        started ones by default). Every clock moves first, so a peer's /proc/uptime is its current time when read."""
        names = names or tuple(self.watches)
        step = step or (5.0 if seconds <= 900 else 150.0)
        done = 0.0
        while done < seconds:
            dt = min(step, seconds - done)
            done += dt
            running = [n for n in self.nodes if (self.tmp / "peers" / self.nodes[n]["address"] / "online").exists()]
            for name in running:
                self.nodes[name]["uptime"] += dt
                (self.nodes[name]["root"] / "proc/uptime").write_text(f"{self.nodes[name]['uptime']:.2f} 0.00\n")
            for name in names:
                if name in running:
                    with self.on(name):
                        self.watches[name].tick(self.nodes[name]["uptime"])

    def plug(self, name: str, *keys: dict) -> None:
        lines = [device_line(n, d) for n, d in enumerate(keys, 5)]
        (self.nodes[name]["fake"] / "devices").write_text("\n".join(["1: allow id 1d6b:0002 serial \"\" hash "
                                                                      f'"{HASH}" with-interface 09:00:00'] + lines) + "\n")
        fido = self.nodes[name]["fake"]
        if FIDO in keys:
            (fido / "fido2-token").write_text("/dev/hidraw7: vendor=0x1050, product=0x0407 (Yubico YubiKey)\n")
            (fido / "fido2-creds").write_text(CRED + "\n")

    def log(self, name: str) -> str:
        return (self.nodes[name]["fake"] / "log").read_text()

    def power_offs(self, name: str) -> int:
        return self.log(name).count("systemctl poweroff")

    def boot_at(self, name: str, seconds: float) -> None:
        self.nodes[name]["uptime"] = seconds

    def off(self, name: str) -> None:
        (self.tmp / "peers" / self.nodes[name]["address"] / "online").unlink()

    def back(self, name: str) -> None:
        (self.tmp / "peers" / self.nodes[name]["address"] / "online").write_text("")


GRACE = SSOT["security"]["keys"]["removal_grace_min"] * 60
BOOT_GRACE = SSOT["security"]["keys"]["boot_grace_min"] * 60
LIMIT = SSOT["security"]["keys"]["mesh_absence_h"] * 3600


class Defaults(unittest.TestCase):
    def test_off_is_the_vendor_default_and_the_settings_are_shipped_exactly(self):
        keys = SSOT["security"]["keys"]
        self.assertEqual(keys["mode"], "off")
        self.assertEqual({k: v for k, v in keys.items() if not isinstance(v, dict)}, {
            "mode": "off", "presence": ["fido2", "stick"], "machines": [], "witness": True,
            "removal_grace_min": 15, "mesh_absence_h": 48, "warn_before_min": [1440, 720, 360, 60, 10],
            "boot_grace_min": 30, "postpone_h": 24, "exchange_interval_s": 60, "max_record_age_s": 600,
            "screen_types": ["wayland", "x11", "mir"], "screen_services": ["greetd", "mios-remote-login"],
            "usb_rules_file": "/etc/mios/keys/usb-rules.toml"})
        # Every login reads the settings: the presence credential is there, a USB rule (serial, hash) never.
        self.assertEqual(keys["fido2"], {"credential_id": "", "public_key": ""})
        self.assertNotIn("stick", keys)

    def test_the_service_ships_preset_disabled(self):
        preset = (REPO / "usr/lib/systemd/system-preset/90-mios.preset").read_text().splitlines()
        self.assertIn("disable mios-keys.service", preset)
        self.assertNotIn("enable mios-keys.service", preset)
        self.assertIs(SSOT["units"]["mios-keys.service"]["enable"], False)

    def test_the_nanokvm_rule_stays(self):
        rules = (REPO / "etc/usbguard/rules.conf").read_text().splitlines()
        self.assertIn("allow id 3346:1009", [line.strip() for line in rules])

    def test_the_watch_group_may_only_list_and_listen(self):
        acl = (REPO / "etc/usbguard/IPCAccessControl.d/:mios-keys").read_text()
        self.assertEqual([line for line in acl.splitlines() if line and not line.startswith("#")], ["Devices=list,listen"])

    def test_the_service_is_root_hardened_and_never_touches_ssh_tailscale_firewall_or_usb_rules(self):
        unit = SSOT["units"]["mios-keys.service"]
        service = unit["Service"]
        self.assertEqual(service["ExecStart"], "/usr/libexec/mios/mios-keys watch")
        self.assertNotIn("User", service)
        for key in ("NoNewPrivileges", "ProtectSystem", "PrivateTmp", "ProtectKernelModules", "RestrictRealtime"):
            self.assertIn(key, service)
        rendered = (REPO / "usr/lib/systemd/system/mios-keys.service").read_text()
        self.assertIn("ExecStart=/usr/libexec/mios/mios-keys watch", rendered)
        source = (HERE / "mios-keys").read_text()
        watch_part = source[source.index("class Watch"):source.index("def cmd_status")]
        calls = set(re.findall(r'run\("([^"]+)"(?:, "([^"]+)")?', watch_part))
        programs = {program for program, _ in calls}
        self.assertTrue(programs <= {"loginctl", "systemctl", "wall", "setpriv", "usbguard"}, programs)
        self.assertEqual({arg for program, arg in calls if program == "systemctl"}, {"poweroff"})
        self.assertEqual({arg for program, arg in calls if program == "usbguard"}, set())
        for forbidden in ("append-rule", "remove-rule", "tailscaled", "firewall-cmd", "nft ", "iptables", "ScheduleShutdown",
                          "rules.conf", '"suspend"', '"hibernate"', '"hybrid-sleep"'):
            self.assertFalse(forbidden in watch_part, forbidden)

    def test_the_loader_line_is_in_the_shell(self):
        config = (REPO / "usr/share/mios/quickshell/Config.qml").read_text()
        self.assertEqual(config.count('"KeyWarning.qml"'), 1)


class Settings(unittest.TestCase):
    def setUp(self):
        self.mk = load("mios_keys_settings", HERE / "mios-keys")

    def config(self, **override):
        return {"security": {"keys": keys_config(**override)}}

    def test_the_shipped_settings_are_accepted(self):
        self.assertEqual(self.mk.settings(self.config(), usb_rules=RULES)["mode"], "dry-run")

    def test_broken_settings_are_refused(self):
        for bad, rules in (({"mode": "maybe"}, RULES), ({"presence": []}, RULES), ({"presence": ["phone"]}, RULES),
                           ({"removal_grace_min": 0}, RULES), ({"removal_grace_min": 2}, RULES),
                           ({"warn_before_min": [3000]}, RULES), ({"max_record_age_s": 60}, RULES),
                           ({"witness": "no"}, RULES), ({"machines": ["Bad Name"]}, RULES),
                           ({"exchange_interval_s": 1.5}, RULES), ({"screen_types": "wayland"}, RULES),
                           ({"screen_services": ["Bad Name"]}, RULES), ({"usb_rules_file": "keys.toml"}, RULES),
                           ({}, dict(RULES, stick="allow with-interface 08:*:*")),
                           ({"fido2": {"credential_id": "", "public_key": ""}}, RULES)):
            with self.subTest(bad=bad, rules=rules), self.assertRaises(self.mk.Broken):
                self.mk.settings(self.config(**bad), usb_rules=rules)
        with self.assertRaises(self.mk.Broken):
            self.mk.settings({"security": {}})

    def test_a_usb_rule_in_the_settings_every_login_reads_is_refused(self):
        # The owner's default: the stick's serial and hash are readable by the owner's login only, so never in a tier.
        for kind in ("stick", "fido2"):
            table = {"usb_rule": RULES[kind], **({"credential_id": CRED, "public_key": PUB} if kind == "fido2" else {})}
            with self.subTest(kind=kind), self.assertRaises(self.mk.Broken) as caught:
                self.mk.settings(self.config(**{kind: table}), usb_rules={})
            self.assertIn("usb_rules_file", str(caught.exception).replace(RULES_FILE, "usb_rules_file"))

    def test_the_owners_group_counts_only_when_no_other_account_is_in_it(self):
        import mios_toml
        from types import SimpleNamespace as NS
        accounts = [NS(pw_name="user", pw_uid=1000, pw_gid=1000), NS(pw_name="guest", pw_uid=1001, pw_gid=100)]

        def private(groups, everyone=accounts):
            return mios_toml.private_group("user", getpw=lambda n: next(a for a in everyone if a.pw_name == n),
                                           getgr=lambda g: groups[g], getall=lambda: everyone)
        self.assertEqual(private({1000: NS(gr_mem=[])}), 1000)
        self.assertEqual(private({1000: NS(gr_mem=["user"])}), 1000)
        self.assertIsNone(private({1000: NS(gr_mem=["guest"])}))
        self.assertIsNone(private({1000: NS(gr_mem=[])}, accounts + [NS(pw_name="other", pw_uid=1002, pw_gid=1000)]))
        self.assertIsNone(private({}))
        self.assertIsNone(mios_toml.private_group("no-such-login-here"))

    def test_the_usb_rules_file_is_read_only_when_only_its_owner_may_change_it(self):
        with tempfile.TemporaryDirectory() as folder:
            path = pathlib.Path(folder, "usb-rules.toml")
            self.assertEqual(self.mk.read_usb_rules(str(path)), {})      # nothing enrolled
            path.write_text(rules_toml(RULES))
            path.chmod(0o640)
            self.assertEqual(self.mk.read_usb_rules(str(path)), RULES)
            for mode in (0o660, 0o646):
                path.chmod(mode)
                with self.subTest(mode=oct(mode)), self.assertRaises(self.mk.Broken):
                    self.mk.read_usb_rules(str(path))
            path.chmod(0o640)
            path.write_text("[stick\n")
            with self.assertRaises(self.mk.Broken):
                self.mk.read_usb_rules(str(path))

    def test_a_host_tier_that_does_not_parse_is_broken_settings(self):
        with tempfile.TemporaryDirectory() as folder:
            host = pathlib.Path(folder, "mios.toml")
            host.write_text("[security.keys\nmode = on\n")
            with mock.patch.dict(os.environ, {"MIOS_HOST_TOML": str(host), "MIOS_HOST_TOML_D": folder}), \
                    self.assertRaises(self.mk.Broken):
                self.mk.load_config()

    def test_rules_are_read_exactly(self):
        line = device_line(5, STICK)
        parsed = self.mk.list_devices(line)[0]
        self.assertEqual((parsed["id"], parsed["serial"], parsed["hash"]), (STICK["id"], STICK["serial"], STICK["hash"]))
        rule = self.mk.exact_rule(parsed, "stick")
        self.assertEqual(rule, f'allow id {STICK["id"]} serial {STICK["serial"]} hash {STICK["hash"]} label "mios-key:stick"')
        self.assertTrue(self.mk.same_device(parsed, self.mk.parse_rule(rule)))
        other = dict(parsed, hash=f'"{"B" * 43}="')    # same model and serial, other descriptors
        self.assertFalse(self.mk.same_device(other, self.mk.parse_rule(rule)))
        self.assertIsNone(self.mk.parse_rule('allow id 0781:5581 if localtime(00:00-01:00)'))


class Removal(Fleet):
    """D5 and D6 for one machine whose key leaves."""

    def test_dry_run_locks_nothing_and_powers_nothing_off_but_says_what_it_would_do(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[])
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(GRACE + 300)
        self.assertNotIn("lock-sessions", self.log("mios-a"))
        self.assertNotIn("terminate-session", self.log("mios-a"))
        self.assertEqual(self.power_offs("mios-a"), 0)
        notes = "\n".join(watch.notes)
        self.assertIn("would lock every screen now", notes)
        self.assertIn("would power off now (key removed", notes)

    def locker(self, name: str, pid: int, cgroup: str = "", environ: bytes = b"") -> None:
        proc = self.nodes[name]["root"] / f"proc/{pid}"
        proc.mkdir()
        (proc / "comm").write_text("hyprlock\n")
        if cgroup:
            (proc / "cgroup").write_text(cgroup)
        if environ:
            (proc / "environ").write_bytes(environ)

    def test_on_a_removal_only_screens_lock_a_screen_that_did_not_lock_ends_and_it_powers_off_after_the_grace(self):
        # Owner decision of 5 December 04:50: only screens with a person at them lock; console, Cockpit and locked
        # remote sessions are spared like SSH until the shutdown.
        self.boot_at("mios-a", BOOT_GRACE + 300)
        fake, me = self.nodes["mios-a"]["fake"], os.getuid()
        sessions = {
            "2": f"Class=user\nService=greetd\nLockedHint=yes\nSeat=seat0\nUser={me}\nType=wayland\n",   # locked desktop
            "3": f"Class=user\nService=login\nLockedHint=no\nSeat=seat0\nUser={me}\nType=tty\n",        # console
            "4": f"Class=user\nService=greetd\nLockedHint=no\nSeat=seat0\nUser={me}\nType=wayland\n",    # the desktop
            "5": f"Class=user\nService=cockpit\nLockedHint=no\nSeat=\nUser={me}\nRemote=yes\nType=web\n",     # Cockpit
            "6": f"Class=user\nService=mios-remote-login\nLockedHint=no\nSeat=\nUser={me}\nRemote=yes\nType=tty\n",
            "7": f"Class=user\nService=mios-remote-login\nLockedHint=no\nSeat=\nUser={me}\nRemote=yes\nType=tty\n",
            "8": f"Class=user\nService=mios-remote-login\nLockedHint=no\nSeat=\nUser={me}\nRemote=yes\nType=tty\n",
            "9": f"Class=user\nService=sshd\nLockedHint=no\nSeat=\nUser={me}\nRemote=yes\nType=tty\n",
            "c1": "Class=greeter\nService=greetd\nLockedHint=no\nSeat=seat0\nUser=980\nType=wayland\n",
            # A desktop greetd started without naming its type (an autologin): logind records "tty".
            "10": f"Class=user\nService=greetd\nLockedHint=no\nSeat=seat0\nUser={me}\nType=tty\n",
        }
        for sid, text in sessions.items():
            (fake / "sessions" / sid).write_text(text)
        # Remote desktop 6 is locked already: its lock screen runs in its login scope. It must not count for the
        # desktop on the seat, although it runs as the same login.
        self.locker("mios-a", 4243, cgroup=f"0::/user.slice/user-{me}.slice/session-6.scope\n")
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK, FIDO)
        self.advance(10)
        self.plug("mios-a", FIDO)        # one key left: still keyed
        self.advance(10)
        self.assertNotIn("lock-session", self.log("mios-a"))
        self.plug("mios-a")
        self.advance(5)
        lines = set(self.log("mios-a").splitlines())
        self.assertEqual({line for line in lines if "lock-session" in line},
                         {"loginctl lock-session 4", "loginctl lock-session 7", "loginctl lock-session 8",
                          "loginctl lock-session 10"})
        self.locker("mios-a", 4242)                                   # the desktop on the seat locked
        self.locker("mios-a", 4244, environ=b"HOME=/home/user\0XDG_SESSION_ID=8\0")   # remote desktop 8 locked
        self.advance(30)
        ended = {line for line in self.log("mios-a").splitlines() if "terminate-session" in line}
        self.assertEqual(ended, {"loginctl terminate-session 7"})    # a remote desktop that did not lock
        self.advance(GRACE - 60)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.assertEqual({line for line in self.log("mios-a").splitlines() if "terminate-session" in line}, ended)
        self.advance(60)
        self.assertEqual(self.power_offs("mios-a"), 1)
        self.assertNotIn("suspend", self.log("mios-a"))
        self.assertNotIn("hibernate", self.log("mios-a"))

    def test_logind_that_cannot_list_its_sessions_is_still_asked_to_lock(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        (self.bin / "loginctl").write_text('#!/bin/sh\necho "loginctl $*" >> "$FAKE/log"\n[ "$1" = list-sessions ] && exit 1\nexit 0\n')
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(40)
        self.assertIn("loginctl lock-sessions", self.log("mios-a"))
        self.assertNotIn("terminate-session", self.log("mios-a"))

    def test_a_session_logind_cannot_describe_still_gets_the_lock_request(self):
        # It might be the owner's desktop: then LockSessions() asks all, as when logind cannot list its sessions.
        self.boot_at("mios-a", BOOT_GRACE + 300)
        fake = self.nodes["mios-a"]["fake"]
        (fake / "sessions" / "4").write_text("")
        (fake / "sessions" / "7").write_text(f"Class=user\nService=mios-remote-login\nLockedHint=no\nSeat=\n"
                                             f"User={os.getuid()}\nRemote=yes\nType=tty\n")
        (self.bin / "loginctl").write_text('#!/bin/sh\necho "loginctl $*" >> "$FAKE/log"\ncase "$1" in\n'
                                           '  list-sessions) echo "4 1000 user"; echo "7 1000 user" ;;\n'
                                           '  show-session) [ "$2" = 4 ] && exit 1; cat "$FAKE/sessions/$2" ;;\nesac\n')
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(5)
        self.assertIn("loginctl lock-sessions", self.log("mios-a"))
        self.advance(30)   # a screen that can be described and did not lock is still ended
        self.assertEqual([l for l in self.log("mios-a").splitlines() if "terminate-session" in l],
                         ["loginctl terminate-session 7"])

    def test_a_lock_screen_of_another_login_never_makes_the_owners_desktop_look_locked(self):
        # Any process may call itself hyprlock, set XDG_SESSION_ID, or make a "session-4.scope" in its own user
        # manager. This test's login plays such another account; the owner's desktop (4) must still lock or end.
        self.boot_at("mios-a", BOOT_GRACE + 300)
        fake, other = self.nodes["mios-a"]["fake"], os.getuid()
        owner = other + 1
        (fake / "sessions" / "4").write_text(f"Class=user\nService=greetd\nLockedHint=no\nSeat=seat0\nUser={owner}\n"
                                             "Type=wayland\n")
        self.locker("mios-a", 4245, environ=b"XDG_SESSION_ID=4\0",
                    cgroup=f"0::/user.slice/user-{other}.slice/user@{other}.service/app.slice/session-4.scope\n")
        self.locker("mios-a", 4246, cgroup=f"0::/user.slice/user-{owner}.slice/session-4.scope\n")
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(30)
        self.assertIn("loginctl lock-session 4", self.log("mios-a"))
        self.assertIn("loginctl terminate-session 4", self.log("mios-a"))

    def test_a_key_that_comes_back_stops_the_countdown(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(GRACE / 2)
        self.plug("mios-a", STICK)
        self.advance(GRACE)
        self.assertEqual(self.power_offs("mios-a"), 0)

    def test_a_machine_that_starts_without_a_key_does_not_count_down(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a")
        self.advance(GRACE * 2)
        self.assertNotIn("lock-sessions", self.log("mios-a"))
        self.assertEqual(self.power_offs("mios-a"), 0)

    def test_boot_grace_holds_the_power_off_until_it_ends(self):
        self.boot_at("mios-a", 60)
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(GRACE + 300)                 # the countdown has run out, still in boot grace
        self.assertIn("lock-sessions", self.log("mios-a"))   # locking is never held
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(BOOT_GRACE - self.nodes["mios-a"]["uptime"] + 10)
        self.assertEqual(self.power_offs("mios-a"), 1)

    def test_the_kernel_switch_turns_every_action_off(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        (self.nodes["mios-a"]["root"] / "proc/cmdline").write_text("root=/dev/x mios.keys=off quiet\n")
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(GRACE + 300)
        self.assertNotIn("lock-sessions", self.log("mios-a"))
        self.assertEqual(self.power_offs("mios-a"), 0)

    def test_a_cloned_fido2_key_does_not_count(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on", presence=["fido2"])
        self.plug("mios-a", FIDO)
        (self.nodes["mios-a"]["fake"] / "fido2-creds").write_text("another-credential\n")   # same USB identity
        self.advance(10)
        self.assertFalse(watch.keyed)
        self.assertIn("fido2-assert -G -t up=false", self.log("mios-a"))
        self.plug("mios-a", FIDO)          # the real key: it answers the silent assertion
        watch.fido2_seen = False
        self.advance(10)
        self.assertTrue(watch.keyed)

    def test_a_fido2_key_that_did_not_answer_once_is_asked_again(self):
        # A busy key (pam_u2f, a timeout) must not stay uncounted while it is plugged in until the 48 hours run out.
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on", presence=["fido2"])
        self.plug("mios-a", FIDO)
        (self.nodes["mios-a"]["fake"] / "fido2-creds").write_text("")   # no answer this time
        self.advance(10)
        self.assertFalse(watch.keyed)
        (self.nodes["mios-a"]["fake"] / "fido2-creds").write_text(CRED + "\n")
        self.advance(SSOT["security"]["keys"]["exchange_interval_s"] + 10)
        self.assertTrue(watch.keyed)
        self.assertEqual(watch.count, 0)

    def test_a_fido2_tool_that_times_out_is_not_a_crash(self):
        with mock.patch.object(self.mk, "run", side_effect=subprocess.TimeoutExpired("fido2-assert", 15)):
            self.assertFalse(self.mk.silent_assertion("/dev/hidraw7", CRED, PUB))
        with mock.patch.object(self.mk, "run", side_effect=FileNotFoundError("fido2-assert")):
            self.assertFalse(self.mk.silent_assertion("/dev/hidraw7", CRED, PUB))

    def test_a_restart_after_the_removal_deadline_warns_before_it_powers_off(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(10)
        with self.on("mios-a"):
            watch.save(self.nodes["mios-a"]["uptime"])
        self.nodes["mios-a"]["uptime"] += GRACE + 600   # the watch was down past the deadline (a crash, an update)
        self.start("mios-a", machines=[], mode="on")
        self.advance(30)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.assertIn("running again", self.log("mios-a"))
        self.advance(3 * SSOT["security"]["keys"]["exchange_interval_s"])
        self.assertEqual(self.power_offs("mios-a"), 1)

    def test_the_wall_clock_jumping_either_way_changes_nothing(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(60)
        self.wall_now += 30 * 86400        # NTP, a dead RTC battery, a forged answer
        self.advance(60)
        self.wall_now -= 90 * 86400
        self.advance(60)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(GRACE - 180 - 10)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(20)
        self.assertEqual(self.power_offs("mios-a"), 1)

    def test_a_boot_clock_that_goes_back_counts_nothing(self):
        self.boot_at("mios-a", BOOT_GRACE + 600)
        watch = self.start("mios-a", machines=[], mode="on")
        self.advance(60)
        count = watch.count
        self.nodes["mios-a"]["uptime"] -= 500
        self.advance(5)
        self.assertEqual(watch.count, count)

    def test_unreadable_usbguard_does_nothing_and_says_the_watch_is_not_running(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on")
        self.plug("mios-a", STICK)
        self.advance(10)
        (self.nodes["mios-a"]["fake"] / "usbguard-down").write_text("")
        self.advance(GRACE + 300)
        self.assertNotIn("lock-sessions", self.log("mios-a"))
        self.assertEqual(self.power_offs("mios-a"), 0)
        status = watch.status(self.nodes["mios-a"]["uptime"])
        self.assertFalse(status["running"])
        self.assertIn("Key watch is not running", status["message"])

    def test_the_count_continues_after_a_restart_and_after_a_reboot_without_the_off_time(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[])
        self.advance(3600)
        with self.on("mios-a"):
            watch.save(self.nodes["mios-a"]["uptime"])
        self.advance(0)
        self.nodes["mios-a"]["uptime"] += 120          # the service was down for two minutes
        again = self.start("mios-a", machines=[])
        self.assertAlmostEqual(again.count, 3600 + 120, delta=1)
        with self.on("mios-a"):
            again.save(self.nodes["mios-a"]["uptime"])
        (self.nodes["mios-a"]["root"] / "proc/sys/kernel/random/boot_id").write_text("boot-mios-a-2\n")
        self.boot_at("mios-a", 10)                      # off for a day, then started again
        rebooted = self.start("mios-a", machines=[])
        self.assertAlmostEqual(rebooted.count, 3600 + 120, delta=1)

    def test_an_unreadable_saved_count_starts_at_zero(self):
        (self.nodes["mios-a"]["root"] / "var/lib/mios/key-presence/state.json").write_text('{"count": "NaN"')
        self.assertEqual(self.start("mios-a", machines=[]).count, 0)


# Three machines over 48 hours is slow with real signatures, so the mesh tests run the same rules on a 3-hour mesh.
SHORT = {"mesh_absence_h": 3, "warn_before_min": [120, 60, 10], "exchange_interval_s": 300, "max_record_age_s": 900,
         "postpone_h": 2}
SHORT_LIMIT = 3 * 3600


class Lone(Fleet):
    """D7.4 with the shipped 48 hours: a machine that hears nobody counts its own."""

    def test_a_lone_machine_warns_at_every_step_and_powers_off_after_48_hours_and_only_then(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", mode="on", machines=[])
        self.advance(LIMIT - 1500, step=900)
        walls = [line for line in self.log("mios-a").splitlines() if line.startswith("wall") and "no trusted key" in line]
        self.assertEqual(len(walls), 4)                  # 1440, 720, 360 and 60 minutes before
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(1500 - 60, step=60)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(120 + 600, step=60)
        self.assertEqual(self.power_offs("mios-a"), 1)
        self.assertEqual(len([l for l in self.log("mios-a").splitlines() if "no trusted key seen for" in l]), 5)

    def test_dry_run_powers_nothing_off_after_48_hours(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[])
        self.advance(LIMIT + 3600, step=1800)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.assertIn("would power off now (48-hour rule", "\n".join(watch.notes))
        self.assertTrue(watch.status(self.nodes["mios-a"]["uptime"])["message"].startswith("No trusted key seen"))

    def test_a_suspend_like_jump_of_the_boot_clock_still_shows_the_last_warning_first(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", mode="on", machines=[])
        self.advance(60)
        self.nodes["mios-a"]["uptime"] += LIMIT + 3600   # 49 hours in one step
        self.advance(5)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(min(SSOT["security"]["keys"]["warn_before_min"]) * 60 - 30)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.advance(60)
        self.assertEqual(self.power_offs("mios-a"), 1)

    def reboot(self, name: str, number: int) -> None:
        (self.nodes[name]["root"] / "proc/sys/kernel/random/boot_id").write_text(f"boot-{name}-{number}\n")
        self.boot_at(name, 20)

    def test_a_machine_started_after_the_48_hour_shutdown_without_a_key_gets_a_full_postpone(self):
        # Owner decision of 5 December 04:50: not powered off again 30 minutes after its start.
        postpone = SSOT["security"]["keys"]["postpone_h"] * 3600
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", mode="on", machines=[])
        self.advance(60)
        self.nodes["mios-a"]["uptime"] += LIMIT + 3600
        self.advance(min(SSOT["security"]["keys"]["warn_before_min"]) * 60 + 60, step=60)
        self.assertEqual(self.power_offs("mios-a"), 1)
        self.reboot("mios-a", 2)                         # started again, without a key
        again = self.start("mios-a", mode="on", machines=[])
        self.assertAlmostEqual(LIMIT - again.count, postpone, delta=1)
        self.assertIn(f"no shutdown for {postpone // 3600} h", "\n".join(again.notes))
        self.advance(postpone - 900, step=900)
        self.assertEqual(self.power_offs("mios-a"), 1)
        self.advance(900 + 900, step=60)                 # then the rule holds again, with its last warning first
        self.assertEqual(self.power_offs("mios-a"), 2)

    def test_only_the_48_hour_shutdown_gives_the_next_start_a_postpone(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", mode="on", machines=[])
        self.plug("mios-a", STICK)
        self.advance(10)
        self.plug("mios-a")
        self.advance(60)
        self.nodes["mios-a"]["uptime"] += LIMIT - 3600   # a removal shutdown late in the count
        self.advance(GRACE + 60, step=60)
        self.assertEqual(self.power_offs("mios-a"), 1)
        count = watch.count
        self.reboot("mios-a", 2)
        self.assertAlmostEqual(self.start("mios-a", mode="on", machines=[]).count, count, delta=300)


class Mesh(Fleet):
    """D6.2, D6.5, D7: the mesh rule across three machines."""

    def start_all(self, **override):
        for name in self.nodes:
            self.boot_at(name, BOOT_GRACE + 300)
            self.start(name, **{**SHORT, **override})

    def test_a_record_is_signed_with_the_host_key_in_the_presence_namespace(self):
        self.start_all()
        self.advance(5)
        envelope = json.loads((self.nodes["mios-a"]["root"] / "var/lib/mios/key-presence/record.json").read_text())
        signers = self.tmp / "allowed"
        signers.write_text(f"mios-a {' '.join((self.nodes['mios-a']['fake'] / 'host.pub').read_text().split()[:2])}\n")
        (self.tmp / "sig").write_text(envelope["signature"])
        subprocess.run(["ssh-keygen", "-Y", "verify", "-f", signers, "-I", "mios-a", "-n", "mios-key-presence",
                        "-s", self.tmp / "sig"], input=envelope["payload"], text=True, check=True, capture_output=True)
        self.assertNotIn("password", envelope["payload"].lower())

    def test_news_of_a_key_spreads_and_a_key_in_a_machine_that_is_off_counts_as_not_seen(self):
        self.start_all(mode="on")
        self.plug("mios-b", STICK)
        self.advance(3600)
        for name in self.nodes:
            self.assertLess(self.watches[name].count, SHORT["max_record_age_s"], name)
        self.off("mios-b")                               # the key is in a machine that is off
        self.advance(3600, "mios-a", "mios-c")
        self.assertAlmostEqual(self.watches["mios-a"].count, 3600, delta=300)
        self.assertIn("(last on mios-b, which has not answered since", self.watches["mios-a"].where())
        self.advance(SHORT_LIMIT, "mios-a", "mios-c")
        self.assertEqual((self.power_offs("mios-a"), self.power_offs("mios-c")), (1, 1))

    def test_a_partitioned_machine_powers_off_alone_while_the_others_hear_the_key(self):
        self.start_all(mode="on")
        self.plug("mios-b", STICK)
        (self.nodes["mios-a"]["fake"] / "alone").write_text("")   # mios-a hears nobody
        self.advance(SHORT_LIMIT + 900)
        self.assertEqual(self.power_offs("mios-a"), 1)
        self.assertEqual(self.power_offs("mios-b") + self.power_offs("mios-c"), 0)
        self.assertLess(self.watches["mios-c"].count, 300)

    def test_with_no_key_anywhere_every_machine_powers_off_at_the_limit_and_not_before(self):
        self.start_all(mode="on")
        self.advance(SHORT_LIMIT - 120)
        self.assertEqual(sum(self.power_offs(n) for n in self.nodes), 0)
        self.advance(900)
        self.assertEqual([self.power_offs(n) for n in self.nodes], [1, 1, 1])

    def test_a_cancel_from_another_machine_stops_a_removal_shutdown(self):
        self.start_all(mode="on")
        self.plug("mios-a", STICK)
        self.advance(30)
        self.plug("mios-a")
        self.advance(60)
        with self.on("mios-c"):
            text = self.watches["mios-c"].request({"machine": "mios-a"}, "user", self.nodes["mios-c"]["uptime"])
        self.assertIn("cancelled", text)
        self.advance(GRACE)
        self.assertEqual(self.power_offs("mios-a"), 0)
        self.assertIn("cancelled by user on mios-c", "\n".join(self.watches["mios-a"].notes))

    def test_an_old_cancel_does_not_stop_a_later_removal(self):
        self.start_all(mode="on")
        with self.on("mios-c"):
            self.watches["mios-c"].request({}, "user", self.nodes["mios-c"]["uptime"])
        self.advance(300)
        self.plug("mios-a", STICK)
        self.advance(30)
        self.plug("mios-a")
        self.advance(GRACE + 300)
        self.assertEqual(self.power_offs("mios-a"), 1)

    def test_a_peer_reboot_makes_its_old_record_count_for_nothing(self):
        self.start_all()
        self.plug("mios-b", STICK)
        self.advance(150)
        self.plug("mios-b")
        self.off("mios-c")
        self.advance(1800)
        before = self.watches["mios-a"].count
        # mios-b restarts: new boot ID, its clock starts again; its old record must not be read with the new clock.
        (self.nodes["mios-b"]["root"] / "proc/sys/kernel/random/boot_id").write_text("boot-mios-b-2\n")
        self.nodes["mios-b"]["uptime"] = 5.0
        self.advance(SHORT["exchange_interval_s"] + 10, "mios-a")
        self.assertIn("mios-b: written before the machine last started", self.watches["mios-a"].refused)
        self.assertGreater(self.watches["mios-a"].count, before)

    def test_forged_and_stale_records_are_refused(self):
        self.start_all()
        self.advance(5)
        self.off("mios-c")
        record = self.nodes["mios-b"]["root"] / "var/lib/mios/key-presence/record.json"
        payload = json.loads(json.loads(record.read_text())["payload"])
        forger = self.tmp / "forger"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", forger], check=True)

        def plant(changed: dict, key: pathlib.Path) -> None:
            text = json.dumps(dict(payload, **changed), sort_keys=True)
            signature = subprocess.run(["ssh-keygen", "-Y", "sign", "-f", key, "-n", "mios-key-presence"], input=text,
                                       text=True, capture_output=True, check=True).stdout
            record.write_text(json.dumps({"payload": text, "signature": signature}))

        host_b = self.nodes["mios-b"]["fake"] / "host"
        b_now = self.nodes["mios-b"]["uptime"]
        cases = [({"count": 0, "keyed": True}, forger, "not signed with the SSH host key"),
                 ({"count": 0, "machine": "mios-c"}, host_b, "signed for 'mios-c'"),
                 ({"count": 0, "uptime": b_now - 1000}, host_b, "old by its own clock"),
                 ({"count": 0, "uptime": b_now + 1000}, host_b, "old by its own clock"),
                 ({"count": 0, "boot_id": "boot-mios-b-0"}, host_b, "written before the machine last started"),
                 ({"count": -5}, host_b, "not a number"),
                 ({"count": 0, "events": [{"id": "0" * 16, "kind": "postpone"}] * 40}, host_b, "too many events")]
        watch = self.watches["mios-a"]
        watch.count = 7200.0
        for changed, key, reason in cases:
            with self.subTest(reason=reason):
                plant(changed, key)
                watch.next_exchange = 0
                self.advance(5, "mios-a")
                self.assertTrue(any(reason in r for r in watch.refused), watch.refused)
                self.assertGreater(watch.count, 7200)
        record.write_text("{" * 50_000)
        watch.next_exchange = 0
        self.advance(5, "mios-a")
        self.assertGreater(watch.count, 7200)

    def test_a_forged_cancel_is_not_applied(self):
        self.start_all(mode="on")
        self.plug("mios-a", STICK)
        self.advance(30)
        self.plug("mios-a")
        self.advance(5)
        self.off("mios-c")
        record = self.nodes["mios-b"]["root"] / "var/lib/mios/key-presence/record.json"
        payload = json.loads(json.loads(record.read_text())["payload"])
        forger = self.tmp / "forger"
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", forger], check=True)
        text = json.dumps(dict(payload, events=[{"id": "1" * 16, "kind": "cancel", "target": "*", "by": "x"}]))
        signature = subprocess.run(["ssh-keygen", "-Y", "sign", "-f", forger, "-n", "mios-key-presence"], input=text,
                                   text=True, capture_output=True, check=True).stdout
        record.write_text(json.dumps({"payload": text, "signature": signature}))
        self.advance(GRACE + 60, "mios-a")
        self.assertEqual(self.power_offs("mios-a"), 1)


class Postpone(Fleet):
    def start_all(self, **override):
        for name in self.nodes:
            self.boot_at(name, BOOT_GRACE + 300)
            self.start(name, **{**SHORT, **override})

    def test_a_postpone_from_any_machine_moves_the_limit_on_every_machine(self):
        self.start_all(mode="on")
        self.advance(SHORT_LIMIT - 1800)
        with self.on("mios-b"):
            self.watches["mios-b"].request({"postpone": True}, "user", self.nodes["mios-b"]["uptime"])
        self.advance(3600)
        self.assertEqual(sum(self.power_offs(n) for n in self.nodes), 0)
        for name, watch in self.watches.items():
            self.assertAlmostEqual(SHORT_LIMIT - watch.count, SHORT["postpone_h"] * 3600 - 3600, delta=300, msg=name)
        self.assertIn("postponed by user on mios-b", "\n".join(self.watches["mios-a"].notes))

    def test_a_postpone_means_postpone_h_from_now_and_never_less_than_was_left(self):
        # Owner decision of 5 December 04:50 (as built): Postpone = no shutdown for postpone_h from now.
        self.start_all()
        self.advance(1800)                         # 2.5 h left, more than postpone_h
        with self.on("mios-a"):
            self.watches["mios-a"].request({"postpone": True}, "user", self.nodes["mios-a"]["uptime"])
        self.assertAlmostEqual(SHORT_LIMIT - self.watches["mios-a"].count, SHORT_LIMIT - 1800, delta=10)
        self.advance(3600)                         # 30 min left: now it gives postpone_h from this moment
        with self.on("mios-a"):
            self.watches["mios-a"].request({"postpone": True}, "user", self.nodes["mios-a"]["uptime"])
        self.assertAlmostEqual(SHORT_LIMIT - self.watches["mios-a"].count, SHORT["postpone_h"] * 3600, delta=10)

    def test_a_relayed_postpone_is_applied_once(self):
        self.start_all()
        self.advance(SHORT_LIMIT - 1800)
        with self.on("mios-b"):
            self.watches["mios-b"].request({"postpone": True}, "user", self.nodes["mios-b"]["uptime"])
        self.advance(SHORT["postpone_h"] * 3600 + 600)
        for name, watch in self.watches.items():
            self.assertGreater(watch.count, SHORT_LIMIT, name)   # it ran out again: not postponed twice


class Crash(Fleet):
    def test_a_crash_says_the_watch_is_not_running_and_powers_nothing_off(self):
        node = self.nodes["mios-a"]
        (node["root"] / "proc/uptime").write_text("5000.00 0.00\n")
        config = self.config("mios-a", mode="on", machines=[])
        with self.on("mios-a"), mock.patch.object(self.mk, "load_config", return_value=config), \
                mock.patch.object(self.mk.Watch, "tick", side_effect=RuntimeError("bug")), \
                contextlib.redirect_stderr(io.StringIO()), self.assertRaises(RuntimeError):
            self.mk.watch_loop()
        status = json.loads((node["root"] / "run/mios-keys/status.json").read_text())
        self.assertFalse(status["running"])
        self.assertIn("Key watch is not running", status["message"])
        self.assertIn("not running", (node["root"] / "run/motd.d/50-mios-keys").read_text())
        self.assertEqual(self.power_offs("mios-a"), 0)

    def test_broken_settings_in_the_loop_say_so_and_do_nothing(self):
        node = self.nodes["mios-a"]
        (node["root"] / "proc/uptime").write_text("5000.00 0.00\n")
        calls = {"n": 0}

        def stop_after_one(*_):
            calls["n"] += 1
            os.kill(os.getpid(), 15) if calls["n"] > 1 else None
            return [], [], []

        bad = self.config("mios-a", mode="whenever")
        with self.on("mios-a"), mock.patch.object(self.mk, "load_config", return_value=bad), \
                mock.patch("time.sleep", side_effect=lambda s: stop_after_one()), \
                contextlib.redirect_stderr(io.StringIO()):
            old = __import__("signal").getsignal(15)
            try:
                self.assertEqual(self.mk.watch_loop(), 0)
            finally:
                __import__("signal").signal(15, old)
        status = json.loads((node["root"] / "run/mios-keys/status.json").read_text())
        self.assertFalse(status["running"])
        self.assertEqual(self.log("mios-a").count("systemctl"), 0)

    def test_settings_that_break_while_it_runs_close_the_cancel_socket(self):
        # Otherwise a cancel left waiting on a socket nobody accepts makes select() return at once, every loop.
        node = self.nodes["mios-a"]
        (node["root"] / "proc/uptime").write_text("5000.00 0.00\n")
        sock_path = node["root"] / "run/mios-keys/control.sock"
        seen, calls = [], {"n": 0}

        def step(*_args, **_kw):
            calls["n"] += 1
            seen.append(sock_path.exists())
            (node["root"] / "proc/uptime").write_text(f"{5000 + 1000 * calls['n']}.00 0.00\n")   # the next reload
            if calls["n"] > 2:
                os.kill(os.getpid(), 15)
            return [], [], []

        good, bad = self.config("mios-a"), self.config("mios-a", mode="whenever")
        with self.on("mios-a"), mock.patch.object(self.mk, "load_config", side_effect=[good, bad, bad, bad]), \
                mock.patch("select.select", side_effect=step), mock.patch("time.sleep", side_effect=step), \
                contextlib.redirect_stderr(io.StringIO()):
            old = __import__("signal").getsignal(15)
            try:
                self.assertEqual(self.mk.watch_loop(), 0)
            finally:
                __import__("signal").signal(15, old)
        self.assertEqual(seen[:2], [True, False])


class Owner(Fleet):
    """cancel over the control socket: the owner's login and root only."""

    def serve_once(self, watch, username, peer_uid=None):
        watch.s["username"] = username
        path = self.nodes["mios-a"]["root"] / "run/mios-keys/control.sock"
        if path.exists():
            path.unlink()
        server = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        server.bind(str(path))
        server.listen(1)
        self.addCleanup(server.close)
        thread = threading.Thread(target=lambda: self.mk.serve(server, watch, self.nodes["mios-a"]["uptime"]))
        original_getsockopt = socket.socket.getsockopt

        def peer_credentials(sock, level, optname, *args):
            value = original_getsockopt(sock, level, optname, *args)
            if peer_uid is not None and level == socket.SOL_SOCKET and optname == socket.SO_PEERCRED:
                pid, _, gid = struct.unpack("3i", value)
                return struct.pack("3i", pid, peer_uid, gid)
            return value

        out = io.StringIO()
        # The image build runs the suite as root. Use explicit non-root peer identities
        # at the kernel-credential boundary; the real socket, request and handler remain in use.
        with mock.patch.object(socket.socket, "getsockopt", new=peer_credentials), \
                contextlib.redirect_stdout(out), mock.patch.multiple(self.mk, ROOT=str(self.nodes["mios-a"]["root"])):
            thread.start()
            code = self.mk.main(["cancel"])
            thread.join(5)
        return code, out.getvalue()

    def test_the_owner_can_cancel_and_another_login_cannot(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on")
        watch.removal = watch.last + 100
        import pwd
        owner = pwd.getpwnam("nobody") if os.getuid() == 0 else pwd.getpwuid(os.getuid())
        other_uid = 1 if owner.pw_uid != 1 else 2
        code, text = self.serve_once(watch, owner.pw_name, other_uid)
        self.assertEqual(code, 1)
        self.assertIsNotNone(watch.removal)
        code, text = self.serve_once(watch, owner.pw_name, owner.pw_uid)
        self.assertEqual(code, 0, text)
        self.assertIsNone(watch.removal)

    def test_root_can_cancel_for_the_owner(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        watch = self.start("mios-a", machines=[], mode="on")
        watch.removal = watch.last + 100
        code, text = self.serve_once(watch, "nobody", 0)
        self.assertEqual(code, 0, text)
        self.assertIsNone(watch.removal)

    def test_cancel_without_a_running_watch_says_so(self):
        err = io.StringIO()
        with contextlib.redirect_stderr(err), mock.patch.multiple(self.mk, ROOT=str(self.nodes["mios-a"]["root"])):
            self.assertEqual(self.mk.main(["cancel"]), 1)
        self.assertIn("not running", err.getvalue())


class Enrol(Fleet):
    def enrol(self, name: str, *argv: str, private: bool = True) -> int:
        """`mios-keys enrol` on a machine with nothing enrolled; the owner's private group is this login's."""
        rules = self.nodes[name]["root"] / RULES_FILE.lstrip("/")
        if rules.exists() and "--copy" not in argv:
            rules.unlink()
        config = self.config(name, fido2={"credential_id": "", "public_key": ""})
        with self.on(name), mock.patch.object(self.mk, "load_config", return_value=config), \
                mock.patch.object(self.mk, "owner_group", return_value=os.getgid() if private else None), \
                mock.patch.dict(os.environ, {"MIOS_HOST_TOML_D": str(self.tmp / f"{name}-host.d")}), \
                contextlib.redirect_stderr(io.StringIO()):
            return self.mk.main(["enrol", *argv])

    def test_the_stick_gets_an_exact_labelled_rule_readable_by_the_owner_only_and_never_in_the_settings(self):
        self.plug("mios-a", STICK)
        self.assertEqual(self.enrol("mios-a", "stick", "--device", "5"), 0)
        rule = f'allow id {STICK["id"]} serial {STICK["serial"]} hash {STICK["hash"]} label "mios-key:stick"'
        self.assertIn(f"usbguard append-rule {rule}", self.log("mios-a"))
        self.assertEqual((self.nodes["mios-a"]["fake"] / "rules").read_text().count("mios-key:stick"), 1)
        # Owner default: the stick's serial and hash are readable by the owner's login only.
        path = self.nodes["mios-a"]["root"] / RULES_FILE.lstrip("/")
        self.assertEqual(tomllib.loads(path.read_text()), {"stick": {"usb_rule": rule}})
        info = path.stat()
        self.assertEqual((oct(info.st_mode & 0o777), info.st_gid), (oct(0o640), os.getgid()))
        frag = self.tmp / "mios-a-host.d" / "60-mios-keys.toml"
        self.assertFalse(frag.exists() and "4C530001" in frag.read_text())

    def test_enrol_moves_the_usb_rules_an_older_enrol_left_in_the_host_tier(self):
        # The watch refuses them there and says "enrol again": enrol itself must then work, and move both keys.
        old = {"fido2": {"usb_rule": RULES["fido2"], "credential_id": CRED, "public_key": PUB},
               "stick": {"usb_rule": RULES["stick"]}}
        host = self.tmp / "mios-a-host.d"
        host.mkdir()
        (host / "60-mios-keys.toml").write_text(self.mk.toml_fragment(old))
        with self.assertRaises(self.mk.Broken), self.on("mios-a"):
            self.mk.settings(self.config("mios-a", **old))
        rules = self.nodes["mios-a"]["root"] / RULES_FILE.lstrip("/")
        rules.unlink()
        self.plug("mios-a", STICK)
        config = self.config("mios-a", **old)
        with self.on("mios-a"), mock.patch.object(self.mk, "load_config", return_value=config), \
                mock.patch.object(self.mk, "owner_group", return_value=os.getgid()), \
                mock.patch.dict(os.environ, {"MIOS_HOST_TOML_D": str(host)}), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.mk.main(["enrol", "stick", "--device", "5"]), 0)
        self.assertEqual(tomllib.loads(rules.read_text()), {kind: {"usb_rule": rule} for kind, rule in RULES.items()})
        fragment = (host / "60-mios-keys.toml").read_text()
        self.assertNotIn("usb_rule", fragment)
        self.assertNotIn("4C530001", fragment)
        # A stick-only enrolment leaves no table at all in the host tier: the old rule still has to go.
        (host / "60-mios-keys.toml").write_text(self.mk.toml_fragment({"stick": {"usb_rule": RULES["stick"]}}))
        rules.unlink()
        config = self.config("mios-a", stick={"usb_rule": RULES["stick"]})
        with self.on("mios-a"), mock.patch.object(self.mk, "load_config", return_value=config), \
                mock.patch.object(self.mk, "owner_group", return_value=os.getgid()), \
                mock.patch.dict(os.environ, {"MIOS_HOST_TOML_D": str(host)}), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(self.mk.main(["enrol", "stick", "--device", "5"]), 0)
        self.assertNotIn("usb_rule", (host / "60-mios-keys.toml").read_text())
        # The watch then takes the settings, and the old vendor default (an empty usb_rule) names no device.
        with self.on("mios-a"):
            self.assertEqual(self.mk.settings(self.config("mios-a", stick={"usb_rule": ""}))["stick"]["usb_rule"],
                             RULES["stick"])

    def test_without_a_private_group_of_the_owner_the_rules_are_root_only(self):
        self.plug("mios-a", STICK)
        self.assertEqual(self.enrol("mios-a", "stick", "--device", "5", private=False), 0)
        path = self.nodes["mios-a"]["root"] / RULES_FILE.lstrip("/")
        self.assertEqual(oct(path.stat().st_mode & 0o777), oct(0o600))

    def test_the_fido2_key_gets_a_silent_presence_credential(self):
        self.plug("mios-a", FIDO)
        (self.nodes["mios-a"]["fake"] / "fido2-creds").write_text("")
        self.assertEqual(self.enrol("mios-a", "fido2", "--device", "5"), 0)
        self.assertIn("fido2-cred -M -c 2", self.log("mios-a"))
        written = tomllib.loads((self.tmp / "mios-a-host.d" / "60-mios-keys.toml").read_text())["security"]["keys"]
        self.assertEqual(written, {"fido2": {"credential_id": CRED, "public_key": PUB}})
        rule = tomllib.loads((self.nodes["mios-a"]["root"] / RULES_FILE.lstrip("/")).read_text())["fido2"]["usb_rule"]
        self.assertIn('label "mios-key:fido2"', rule)
        self.assertNotIn("serial", rule)      # this key has no serial number

    def test_the_record_others_can_read_has_no_serial_and_no_hash(self):
        self.boot_at("mios-a", BOOT_GRACE + 300)
        self.start("mios-a", **SHORT)
        self.advance(5)
        record = (self.nodes["mios-a"]["root"] / "var/lib/mios/key-presence/record.json").read_text()
        for secret in ("4C530001", "S" * 43, "F" * 43):
            self.assertNotIn(secret, record)
        self.assertIn(CRED, record)            # the presence credential is not a secret

    def test_another_machine_copies_the_keys_from_the_owner_readable_rules_and_the_signed_record(self):
        for name in ("mios-a", "mios-b"):
            self.boot_at(name, BOOT_GRACE + 300)
            self.start(name, **SHORT)
        self.advance(5)
        (self.nodes["mios-b"]["root"] / RULES_FILE.lstrip("/")).unlink()   # nothing enrolled on mios-b yet
        self.assertEqual(self.enrol("mios-b", "--copy", "mios-a"), 0)
        copied = tomllib.loads((self.nodes["mios-b"]["root"] / RULES_FILE.lstrip("/")).read_text())
        self.assertEqual(copied, {kind: {"usb_rule": rule} for kind, rule in RULES.items()})
        written = tomllib.loads((self.tmp / "mios-b-host.d" / "60-mios-keys.toml").read_text())["security"]["keys"]
        self.assertEqual(written, {"fido2": {"credential_id": CRED, "public_key": PUB}})

    def test_the_nanokvm_and_a_stick_without_serial_are_never_keys(self):
        nanokvm = {"id": "3346:1009", "serial": '"K1"', "hash": f'"{"K" * 43}="'}
        plain = dict(STICK, serial='""')
        for device, kind in ((nanokvm, "stick"), (plain, "stick")):
            self.plug("mios-a", device)
            with self.subTest(device=device["id"]), self.on("mios-a"), \
                    mock.patch.object(self.mk, "load_config", return_value=self.config("mios-a")), \
                    contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(self.mk.main(["enrol", kind, "--device", "5"]), 1)
            self.assertNotIn("append-rule", self.log("mios-a"))


class Windows(Fleet):
    """D9: the X570 runs MiOS in WSL. No USB there; lock and shutdown go through Windows."""

    @unittest.skipIf(os.geteuid() == 0, "root reads every file")
    def test_the_owner_sees_bitlocker_without_reading_the_keys_rules(self):
        # mios-keys status --bitlocker runs as the owner's login; the rules file is root's (and the owner's group's).
        (self.nodes["mios-c"]["root"] / RULES_FILE.lstrip("/")).chmod(0)
        with self.on("mios-c"), mock.patch.object(self.mk, "load_config", return_value=self.config("mios-c")):
            self.assertEqual(self.mk.bitlocker(), "unknown ('')")

    def setUp(self):
        super().setUp()
        root = self.nodes["mios-c"]["root"]
        (root / "proc/sys/fs/binfmt_misc").mkdir(parents=True)
        (root / "proc/sys/fs/binfmt_misc/WSLInterop").write_text("enabled\n")
        (self.bin / "tailscale.exe").symlink_to(self.bin / "tailscale")   # the Windows host's tailnet view
        for exe in ("rundll32.exe", "shutdown.exe"):
            (self.bin / exe).write_text(f'#!/bin/sh\necho "{exe} $*" >> "$FAKE/log"\n')
            (self.bin / exe).chmod(0o755)
        (self.bin / "powershell.exe").write_text('#!/bin/sh\necho "powershell.exe" >> "$FAKE/log"\n'
                                                 'case "$*" in *VID_0781*PID_5581*) cat "$FAKE/windows-usb" 2>/dev/null;; esac\n'
                                                 'exit 0\n')
        (self.bin / "powershell.exe").chmod(0o755)

    def test_the_x570_is_no_witness_locks_and_shuts_windows_down_and_a_cancel_aborts_it(self):
        for name in self.nodes:
            self.boot_at(name, BOOT_GRACE + 300)
        self.start("mios-a", mode="on", machines=["mios-c"])
        watch = self.start("mios-c", mode="on", witness=False, machines=["mios-a", "mios-c"])
        (self.nodes["mios-c"]["fake"] / "windows-usb").write_text("USB\\VID_0781&PID_5581\\4C530001\r\n")
        self.plug("mios-c", STICK)         # a USB list in the guest is never read
        self.advance(LIMIT - 1200, "mios-a", "mios-c", step=900)
        self.assertNotIn("usbguard", self.log("mios-c"))
        self.assertEqual(watch.windows.get("keys_seen"), ["stick"])
        self.assertIn("Windows sees a trusted key (not counted)", watch.status(0)["message"])
        self.assertGreater(watch.count, LIMIT - 1300)
        self.advance(1200 + 700, "mios-a", "mios-c", step=60)
        log = self.log("mios-c")
        self.assertIn("rundll32.exe user32.dll,LockWorkStation", log)
        self.assertIn("shutdown.exe /s /t 60", log)
        self.assertNotIn("systemctl poweroff", log)
        with self.on("mios-c"):
            watch.request({"machine": "mios-c"}, "user", self.nodes["mios-c"]["uptime"])
        self.assertIn("shutdown.exe /a", self.log("mios-c"))
        self.advance(600, "mios-c", step=60)
        self.assertEqual(self.log("mios-c").count("shutdown.exe /s"), 1)   # not again at once

    def test_an_x570_that_hears_no_other_machine_never_shuts_windows_down(self):
        # It never sees a key itself, so counting alone it would always reach the limit, even with the key plugged
        # into the next machine (and again 40 minutes after every start, since the count survives the restart).
        self.boot_at("mios-c", BOOT_GRACE + 300)
        watch = self.start("mios-c", mode="on", witness=False, machines=["mios-a", "mios-c"])
        self.off("mios-a")
        self.off("mios-b")
        self.advance(LIMIT + 3600, "mios-c", step=1800)
        self.assertNotIn("shutdown.exe /s", self.log("mios-c"))
        now = self.nodes["mios-c"]["uptime"]
        self.assertIn("this machine cannot see a key itself and hears no other machine", watch.holds(now))
        self.assertIn("Would power off", watch.status(now)["message"])


if __name__ == "__main__":
    unittest.main()
