# AI-hint: Validate scoped Vault selection and portable native RetroArch playlists.
# AI-related: /usr/libexec/mios/mios-game-catalogue, /usr/libexec/mios/mios-tailscale-sync, docs/research/mios-gaming-rollout.md
# AI-functions: TestRomMHostLayer, TestGamingCatalogueLauncher
import contextlib
import copy
import hashlib
import io
import json
import os
import runpy
import sys
import tempfile
import tomllib
import unittest
import zlib
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

tool = runpy.run_path(str(Path(__file__).resolve().parents[1] / "usr/libexec/mios/mios-game-catalogue"))


class TestRomMHostLayer(unittest.TestCase):
    """Exercise the host fragment without publishing a service or applying policy."""

    def setUp(self):
        root = Path(__file__).resolve().parents[1]
        rollout = (root / "docs/research/mios-gaming-rollout.md").read_text()
        section = rollout.split("## Private RomM service on one host\n", 1)[1]
        layer = tomllib.loads(section.split("```toml\n", 1)[1].split("```", 1)[0])
        self.enterContext(patch.object(sys, "path", sys.path.copy()))
        with patch.object(sys, "argv", ["mios-tailscale-sync"]):
            self.sync = runpy.run_path(str(root / "usr/libexec/mios/mios-tailscale-sync"))
        self.base = tomllib.loads((root / "usr/share/mios/mios.toml").read_text())
        self.data = copy.deepcopy(self.base)
        self.sync["mios_toml"].deep_merge(self.data, layer)
        self.sync["mios_toml"].derive_ports(self.data)
        services, errors, self.settings = self.sync["render_services"](self.data)
        self.assertEqual(errors, [])
        self.service, = [s for s in services if s["svc"] == "svc:romm"]
        self.endpoint, = self.service["endpoints"]

    def test_private_pinned_service(self):
        s, ep = self.service, self.endpoint
        self.assertEqual(s["data"], "pinned")
        self.assertEqual(s["hosts"], ["host:mios-b550"])
        self.assertTrue(ep["require_auth"])
        self.assertFalse(self.data["tailscale"]["serve"]["routes"]["romm"]["enabled"])
        self.assertFalse(self.data["k3s"].get("tailscale_operator", {}).get("services", {})
                         .get("romm", {}).get("enabled", False))
        self.assertEqual(self.sync["render_routes"](self.base), self.sync["render_routes"](self.data))
        self.assertEqual(self.sync["svc_cmd"]("tailscale", "add", s["svc"], ep),
                         ["tailscale", "serve", "--bg", "--service=svc:romm", "--https=443",
                          "--set-path=/", "http://127.0.0.1:19081"])
        for host, eligible in (("mios-b550", True), ("mios-x570", False), ("mios-x570-dev", False)):
            self.assertEqual(self.sync["selects"](s["hosts"], {"tag:mios-blade"}, {host}), eligible)
        for hosts in (["tag:mios-blade"], ["host:mios-b550", "host:mios-x570"]):
            self.data["tailscale"]["services"]["romm"]["hosts"] = hosts
            self.assertTrue(any("svc:romm" in e for e in self.sync["render_services"](self.data)[1]))

    def test_login_and_withdrawal(self):
        s, ep = self.service, self.endpoint
        gate = self.sync["gate_service"]
        self.assertIn(ep["target"] + "/api/roms", ep["probes"])
        for answer, expected in (("open", "refused"), ("down", "down"), ("login", "up")):
            with patch.dict(gate.__globals__, {"_probe": lambda url, answer=answer: answer}):
                self.assertEqual(gate(self.data, copy.deepcopy(s)).split(":")[0], expected)
        self.data["tailscale"]["serve"]["routes"]["romm"]["require_auth"] = False
        self.assertTrue(any("svc:romm" in e for e in self.sync["render_services"](self.data)[1]))
        key = "https:443:/"
        for state, target, owned, action in (("up", "http://127.0.0.1:1", {}, "conflict"),
                                              ("down", ep["target"], {"svc:romm|" + key: ep["target"]}, "drain")):
            plan = self.sync["plan_services"]([dict(s, state=state)], {"svc:romm": {key: target}},
                                               {}, owned, frozenset({"svc:romm"}), 0, self.settings["drain_s"])
            self.assertEqual([(a, n) for a, n, _ in plan], [(action, "svc:romm")])


class TestSteamAccountControllerProfile(unittest.TestCase):
    def test_steam_and_direct_launch_keep_account_input_for_every_core(self):
        runtime = Path.home() / ".local/share/Steam/steamrt64"
        wrapper = [str(runtime / "steam-launch-wrapper"), "--", str(runtime / "reaper"),
                   "SteamLaunch", "AppId=123", "--"]
        environment = {
            "HOME": str(Path.home()),
            "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD": "1",
            "SDL_GAMECONTROLLER_IGNORE_DEVICES": "0x054c/0x0ce6,",
            "SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT": "0x28de/0x11ff",
            "SDL_JOYSTICK_HIDAPI": "1", "LD_PRELOAD": "overlay", "SteamAppId": "0",
        }
        with patch.dict(os.environ, environment, clear=True):
            for core in ("pcsx2", "dolphin", "mupen64plus_next", "desmume2015", "pcsx_rearmed"):
                for prefix in ([], wrapper):
                    for display in ([], ["-f"]):
                        argv = [*prefix, "/usr/bin/retroarch", *display, "-L",
                                f"/usr/lib64/libretro/{core}_libretro.so", "/media/Game Name.iso"]
                        original = list(argv)
                        with (self.subTest(core=core, wrapped=bool(prefix), fullscreen=bool(display)),
                              patch.object(os, "execv") as execute,
                              patch.object(os, "execve", side_effect=AssertionError("environment replaced")),
                              patch.object(os, "memfd_create", side_effect=AssertionError("input override"), create=True)):
                            tool["_exec_steam_retroarch"](argv)
                            execute.assert_called_once_with(original[0], original)
                            self.assertEqual(argv, original)
                            self.assertEqual(dict(os.environ), environment)

    def test_steam_helper_rejects_option_in_place_of_content_or_core(self):
        runtime = Path.home() / ".local/share/Steam/steamrt64"
        wrapper = [str(runtime / "steam-launch-wrapper"), "--", str(runtime / "reaper"),
                   "SteamLaunch", "AppId=123", "--"]
        game = ["/usr/bin/retroarch", "-L", "dolphin_libretro.so", "Game Name.iso"]
        with patch.object(os, "execv") as execute:
            for prefix in ([], wrapper):
                for index, bad in ((0, "/bin/false"), (1, "--config"), (2, "--appendconfig"),
                                   (2, ""), (3, "--config"), (3, "")):
                    argv = game.copy()
                    argv[index] = bad
                    with self.subTest(index=index, value=bad), self.assertRaises(ValueError):
                        tool["_exec_steam_retroarch"](prefix + argv)
            for bad in ("AppId=invalid", "AppId=-1", "AppId=1 --help"):
                with self.subTest(wrapper=bad), self.assertRaises(ValueError):
                    tool["_exec_steam_retroarch"]([*wrapper[:4], bad, "--", *game])
            execute.assert_not_called()


class TestNativeControllerEnvironment(unittest.TestCase):
    """The entire inputd, proc, sysfs and device tree is synthetic."""

    def setUp(self):
        import stat
        import time
        from pathlib import PurePosixPath

        self.detect = tool["_native_controller_env"]
        self.record = "/run/user/1001/mios-inputd-active.json"
        self.doc = dict(pid=4100, timestamp_ms=int(time.time() * 1000), native_remote=False,
                        devices=[{"path": "/dev/input/event7"}])
        self.meta = dict(st_uid=1001, st_mode=stat.S_IFREG | 0o600, st_size=256)
        self.process = dict(st_uid=1001)
        self.links = {"/proc/4100/exe": "/usr/libexec/mios/mios-inputd"}
        self.nodes, self.files, self.events = {}, {}, []
        self.allowed = set()
        self.env = {"SDL_GAMECONTROLLER_IGNORE_DEVICES": "0x054c/0x0ce6",
                    "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD": "0",
                    "SDL_JOYSTICK_DEVICE": "/dev/input/event267",
                    "SteamAppId": "123", "LD_PRELOAD": "overlay"}
        fixture = self

        class SyntheticPath(PurePosixPath):
            def is_file(path):
                return str(path) == fixture.record and bool(fixture.meta)

            def resolve(path, strict=False):
                return SyntheticPath(fixture.links.get(str(path), str(path)))

            def glob(path, pattern):
                fixture.assertEqual(str(path), "/sys/class/input")
                return iter(e for e in fixture.events if e.match(pattern))

            def read_bytes(path):
                fixture.assertEqual(str(path), fixture.record)
                return getattr(fixture, "raw", json.dumps(fixture.doc).encode())

            def read_text(path):
                if str(path) not in fixture.files:
                    raise FileNotFoundError(str(path))
                return fixture.files[str(path)]

            def stat(path):
                if str(path) == fixture.record:
                    return SimpleNamespace(**fixture.meta)
                if str(path) == "/proc/4100":
                    return SimpleNamespace(**fixture.process)
                if str(path) not in fixture.nodes:
                    raise FileNotFoundError(str(path))
                return SimpleNamespace(st_mode=fixture.nodes[str(path)])

            lstat = stat

        for number, name, vendor, product in (
            (267, "Steam Virtual Gamepad", "28de", "11ff"),
            (15, "mios-vctl-event70", "054c", "0ce6"),
            (11, "mios-vctl-event7", "054C", "0CE6"),
            (268, "Steam Virtual Gamepad", "28de", "11ff"),
        ):
            event = SyntheticPath(f"/sys/class/input/event{number}")
            self.events.append(event)
            self.links[str(event)] = f"/sys/devices/virtual/input/input{number}/{event.name}"
            self.files[str(event / "device/name")] = name + "\n"
            self.files[str(event / "device/id/vendor")] = vendor + "\n"
            self.files[str(event / "device/id/product")] = product + "\n"
            self.nodes["/dev/input/" + event.name] = stat.S_IFCHR | 0o660
            self.allowed.add("/dev/input/" + event.name)

        def access(path, mode):
            self.assertEqual(mode, os.R_OK)
            return str(path) in self.allowed

        self.enterContext(patch.dict(self.detect.__globals__, {
            "pathlib": SimpleNamespace(Path=SyntheticPath),
            "os": SimpleNamespace(getuid=lambda: 1001, environ=self.env, R_OK=os.R_OK, access=access),
        }))

    def test_local_pad_and_steam_exception(self):
        self.doc["devices"] *= 2
        self.env["SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD"] = "1"
        before = self.env.copy()
        # Steam's own virtual-gamepad path must not be replaced by the
        # upstream MiOS virtual pad while the overlay is active.
        self.assertEqual(self.detect(), {})
        self.assertEqual(self.env, before)
        self.env["SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD"] = "0"
        before = self.env.copy()
        self.assertEqual(self.detect(), {
            "SDL_JOYSTICK_DEVICE": "/dev/input/event11",
            "SDL_JOYSTICK_HIDAPI": "0",
            "SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD": "0",
            "SDL_GAMECONTROLLER_IGNORE_DEVICES": "",
            "SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT": "0x054c/0x0ce6",
        })
        self.assertEqual(self.env, before)

    def test_only_blocked_controller_ids(self):
        self.env["SDL_GAMECONTROLLER_ALLOW_STEAM_VIRTUAL_GAMEPAD"] = "0"
        key = "SDL_GAMECONTROLLER_IGNORE_DEVICES"
        for ignored in ("", "0x28de/0x11ff", "0x054c/0x0ce60"):
            with self.subTest(ignored=ignored), patch.dict(self.env, {key: ignored}):
                self.assertEqual(self.detect(), {})
        self.env[key] = "0x9999/0x1234,0x054C/0x0CE6"
        self.doc["devices"].append({"path": "/dev/input/event70"})
        found = self.detect()
        self.assertEqual(found["SDL_JOYSTICK_DEVICE"], "/dev/input/event11:/dev/input/event15")
        self.assertEqual(found["SDL_GAMECONTROLLER_IGNORE_DEVICES_EXCEPT"], "0x054c/0x0ce6")

    def test_missing_stale_or_remote_input(self):
        now = self.doc["timestamp_ms"]
        for value in ({"timestamp_ms": now - 9000}, {"timestamp_ms": now + 90000},
                      {"timestamp_ms": float("nan")}, {"timestamp_ms": 10**420},
                      {"pid": 4101}, {"native_remote": True}, {"devices": []},
                      {"devices": [{"path": "/tmp/event7"}]}, {"devices": [None]}):
            with self.subTest(value=value), patch.dict(self.doc, value):
                self.assertEqual(self.detect(), {})
        self.meta.clear()
        self.assertEqual(self.detect(), {})

    def test_untrusted_record_or_process(self):
        for value in ({"st_uid": 1002}, {"st_mode": 0o100666}, {"st_mode": 0o120600},
                      {"st_size": 1048577}):
            with self.subTest(value=value), patch.dict(self.meta, value):
                self.assertEqual(self.detect(), {})
        with patch.dict(self.process, st_uid=1002):
            self.assertEqual(self.detect(), {})
        self.links["/proc/4100/exe"] = "/tmp/mios-inputd"
        self.assertEqual(self.detect(), {})

    def test_malformed_or_ambiguous_record(self):
        original = json.dumps(self.doc).encode()
        for raw in (b"{", b'{"pid":4100,' + original[1:], b"null"):
            with self.subTest(raw=raw):
                self.raw = raw
                self.assertEqual(self.detect(), {})

    def test_nonvirtual_redirected_or_unreadable_pad(self):
        dev = "/dev/input/event11"
        for key, value in (("/sys/class/input/event11", "/sys/devices/pci/input/event11"),
                           (dev, "/dev/input/event267"), (self.record, "/tmp/other")):
            with self.subTest(key=key), patch.dict(self.links, {key: value}):
                self.assertEqual(self.detect(), {})
        with patch.dict(self.nodes, {dev: 0o100600}):
            self.assertEqual(self.detect(), {})
        self.allowed.remove(dev)
        self.assertEqual(self.detect(), {})

    def test_hot_unplug_or_invalid_device_identity(self):
        product = "/sys/class/input/event11/device/id/product"
        for value in ("0ce6,0x28de/0x11ff", "0cf0", "0x0ce6"):
            with self.subTest(value=value), patch.dict(self.files, {product: value}):
                self.assertEqual(self.detect(), {})
        del self.files[product]
        self.assertEqual(self.detect(), {})


class TestGamingCatalogueLauncher(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.mount = Path(tmp.name).resolve()
        self.root = self.mount / "roms"
        self.game = self.root / "psx/cue/A & B"
        self.game.mkdir(parents=True)
        self.records = []
        for number in (2, 1):
            cue = self.game / f"Original (Disc {number}).cue"
            cue.with_suffix(".bin").write_bytes(b"fixture")
            cue.write_text(f'FILE "{cue.stem}.bin" BINARY\n  TRACK 01 MODE2/2352\n')
            self.records.append(dict(verified=True, platform="psx", serial="test-123",
                                     title="A & B", disc=number, rel_path=cue.relative_to(self.root).as_posix()))
        self.ssot = self.mount / "policy.toml"
        self.ssot.write_text(fr'''
[gaming.catalogue]
storage_backends = ["smb"]
copy_per_device = false
allow_external_acquisition = false
control_socket_public = false
launcher_bin = "/usr/bin/retroarch"
[gaming.catalogue.trusted_cores]
psx = "/usr/lib64/libretro/pcsx_rearmed_libretro.so"
[gaming.catalogue.mounts.smb]
mount_point = "{self.mount}"
roms = "roms"
[gaming.catalogue.playlists.psx]
database = "Sony - PlayStation.lpl"
windows_root = 'V:\roms\psx'
''')
        self.policy = tool["load_policy"](self.ssot)
        self.args = ["--launch-id", "psx:TEST-123", "--disc", "2"]

    def cli(self, *args, success=False, mounted=True):
        records = getattr(self, "records_file", self.mount / "records.json")
        records.write_text(json.dumps(self.records))
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err), \
                patch.object(Path, "is_mount", return_value=mounted):
            snapshot = [] if getattr(self, "use_layers", False) else ["--ssot", str(self.ssot)]
            rc = tool["main"]([*snapshot, "--records-json", str(records), *args])
        self.assertEqual(rc, 0 if success else 1, err.getvalue())
        if success:
            return json.loads(out.getvalue())
        self.assertEqual(out.getvalue(), "")
        self.assertTrue(err.getvalue())

    def steam_fixture(self):
        self.view = self.mount / "media"
        self.view.mkdir()
        with self.ssot.open("a") as file:
            file.write(f'''
[services.romm]
vault_mount = "{self.root}"
[containers.mios-romm.Container]
Volume = ["%h/media:/romm/library/roms:ro"]
''')
        self.vdf = self.mount / "shortcuts.vdf"
        self.owned = self.mount / "owned.json"
        self.exe = '"/usr/bin/retroarch"'
        self.appid = zlib.crc32((self.exe + "A & B").encode()) | 0x80000000
        self.core = self.policy["trusted_cores"]["psx"]
        self.rel = self.records[0]["rel_path"]
        self.options = f'-L "{self.core}" "{self.root / self.rel}"'
        self.entry = {"appid": self.appid, "gameid": str((self.appid << 32) | 0x02000000),
                      "name": "A & B", "launch_sha256": hashlib.sha256(self.options.encode()).hexdigest()}
        self.ownership = {"entries": {"psx:TEST-123": self.entry}}
        self.owned.write_text(json.dumps(self.ownership))
        self.row = (b"\x02appid\0" + self.appid.to_bytes(4, "little") + b"\x01AppName\0A & B\0"
                    + b"\x01Exe\0" + self.exe.encode() + b"\0\x01LaunchOptions\0" + self.options.encode()
                    + b"\0\x01icon\0personal-art.png\0\x00tags\0\x010\0Original tag\0\x08\x08")
        self.prefix = (b"\x00shortcuts\0\x000\0\x02appid\0\x01\x00\x00\x80\x01LaunchOptions\0"
                       + self.options.encode() + b"\0\x08\x001\0")
        self.raw = self.prefix + self.row + b"\x08\x08"
        self.vdf.write_bytes(self.raw)
        self.plan = ["--steam-readonly-plan", str(self.vdf), str(self.owned)]
        self.enterContext(patch.object(Path, "home", return_value=self.mount))

    def simulate_projection(self):
        # Simulate a one-lower mount, including a distinct device and equal inode numbers.
        for record in self.records:
            rel = record["rel_path"]
            (self.view / rel).parent.mkdir(parents=True, exist_ok=True)
            for src in (self.root / rel, (self.root / rel).with_suffix(".bin")):
                (self.view / src.relative_to(self.root)).write_bytes(src.read_bytes())
        real_stat = Path.stat

        def projected(path, *args, **kwargs):
            if not path.is_relative_to(self.view) or not kwargs.get("follow_symlinks", True):
                return real_stat(path, *args, **kwargs)
            info = real_stat(self.root / path.relative_to(self.view))
            return SimpleNamespace(st_mode=info.st_mode, st_dev=info.st_dev + 1, st_ino=info.st_ino,
                                   st_size=info.st_size, st_mtime_ns=info.st_mtime_ns)

        self.enterContext(patch.object(Path, "stat", projected))
        self.enterContext(patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)))

    def test_private_romm_export_does_not_replace_the_steam_media_view(self):
        self.steam_fixture()
        self.simulate_projection()
        old = self.ssot.read_text()
        direct = "%h/media:/romm/library/roms:ro"
        export = "%h/private-export:/romm/library:ro,rbind"
        key = 'steam_read_only_view = "%h/media"'
        candidate = old.replace(direct, export).replace("[services.romm]", "[services.romm]\n" + key)
        self.ssot.write_text(candidate)
        result = self.cli(*self.plan, success=True)
        self.assertEqual(result["changed"], 1)
        self.assertIn(str(self.view / self.rel), result["entries"][0]["launch_options"])
        self.assertNotIn("private-export", result["entries"][0]["launch_options"])
        for bad in (candidate.replace(key, ""), candidate.replace(export, direct),
                    candidate.replace(":ro,rbind", ":rw,rbind"),
                    candidate.replace(key, 'steam_read_only_view = "%h/private-export/roms"'),
                    candidate.replace(key, 'steam_read_only_view = "%h/../media"'),
                    candidate.replace(export, export + '", "' + direct),
                    candidate.replace(export, export + '", "' + export),
                    candidate + 'Mount = ["type=bind,source=/other,destination=/romm/library,ro=true"]\n'):
            self.ssot.write_text(bad)
            self.cli(*self.plan)
        self.ssot.write_text(candidate)
        self.cli(*self.plan, mounted=False)
        with patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=0)):
            self.cli(*self.plan)
        self.assertEqual(self.vdf.read_bytes(), self.raw)

    def test_export_template_and_unrelated_tmpfs_mount(self):
        self.steam_fixture()
        self.simulate_projection()
        original = self.ssot.read_text()
        config = original.replace("%h/media:/romm/library/roms:ro",
                                  "${MIOS_SERVICES_ROMM_PRIVATE_EXPORT_ROOT}:/romm/library:ro,rbind")
        config = config.replace("[services.romm]", '[services.romm]\nsteam_read_only_view = "%h/media"\n'
                                                  'private_export_root = "%h/private-export"')
        config += '\nMount = "type=tmpfs,destination=/run,tmpfs-mode=0755,U=true"\n'
        self.ssot.write_text(config)
        self.assertEqual(self.cli(*self.plan, success=True)["changed"], 1)
        for bad in (config.replace("MIOS_SERVICES_ROMM_PRIVATE_EXPORT_ROOT", "UNKNOWN"),
                    config.replace("%h/private-export", "/tmp"),
                    config.replace("%h/private-export", "%h/media"),
                    config.replace("destination=/run", "destination=/romm/library")):
            self.ssot.write_text(bad)
            self.cli(*self.plan)

    def test_steam_chooser(self):
        plan = tool["project_steam_shortcuts"]
        home = Path("/home/test")
        view = home / "ro"
        script = home / ".local/share/mios/mios-retroarch/mios-port-selector/mios-choose.py"

        def sha(data):
            return hashlib.sha256(data).hexdigest()

        exe = '"/usr/bin/python3"'
        for serial in ("CZLE", "NZSE"):
            gid = "n64:" + serial
            policy = dict(copy_per_device=False, allow_external_acquisition=False, control_socket_public=False,
                          launcher_bin="/usr/bin/retroarch", trusted_cores={"n64": "/usr/lib64/libretro/n_libretro.so"},
                          native_ports={gid: {"disc": 1}}, steam_selector_sha256=sha(b"approved"))
            doc = {"gaming": {"catalogue": policy}}
            records = [dict(verified=True, serial=serial, title=serial, platform="n64", disc=1,
                            rel_path="n64/z64/Cart/Cart.z64")]
            catalogue = tool["build_catalogue"](records, policy)
            app = zlib.crc32((exe + serial).encode()) | 0x80000000
            cmd = f'-I -B "{script}" --game-id {gid}'

            def case(opt=cmd, start=script.parent, launcher=exe, receipt=None, extra=b""):
                raw = (b"\0shortcuts\0\x000\0\x02appid\0" + app.to_bytes(4, "little")
                       + f'\x01AppName\0{serial}\0\x01Exe\0{launcher}\0\x01StartDir\0"{start}"\0'
                         f'\x01LaunchOptions\0{opt}\0'.encode() + extra + b"\x08\x08\x08")
                item = dict(name=serial, appid=app, gameid=str((app << 32) | 0x02000000),
                            launch_sha256=receipt or sha(opt.encode()))
                new, result = plan(catalogue, doc, raw, {"entries": {gid: item}})
                self.assertEqual((new, result["changed"], result["entries"][0]["appid"]), (raw, 0, app))

            mocks = dict(_romm_roots=lambda d: (home / "lower", view), _check_projection=lambda *a: None,
                         _romm_media=lambda *a: None, _steam_read=lambda p: b"approved",
                         installed_binary=lambda *a: None, _choice_plan=lambda *a, **k: {"retroarch", "native"})
            with (patch.dict(plan.__globals__, mocks), patch.object(Path, "home", return_value=home),
                  patch.object(Path, "resolve", autospec=True, side_effect=lambda p, **k: p),
                  patch.object(Path, "is_file", return_value=True), patch.object(os, "access", return_value=True),
                  patch.object(Path, "stat", return_value=SimpleNamespace(st_dev=42, st_size=512, st_nlink=1)),
                  patch.object(Path, "read_bytes", side_effect=lambda: json.dumps(records).encode())):
                case()
                for change in (dict(start=home), dict(opt=cmd + " --check"), dict(opt=cmd.replace("-I ", "")),
                               dict(opt=cmd.replace(gid, "n64:OTHER")), dict(receipt="0" * 64),
                               dict(launcher='"/bin/sh"'), dict(extra=b"\x01ShortcutPath\0/bin/sh\0"),
                               dict(extra=b"\x01FlatpakAppID\0other\0")):
                    self.assertRaises(ValueError, case, **change)
                with patch.dict(policy, steam_selector_sha256="0" * 64):
                    self.assertRaises(ValueError, case)
                with patch.dict(policy, native_ports={}):
                    self.assertRaises(ValueError, case)
                with patch.dict(plan.__globals__, _choice_plan=lambda *a, **k: {"retroarch"}):
                    self.assertRaises(ValueError, case)
                records[0]["rel_path"] = "n64/z64/Other/Other.z64"
                self.assertRaises(ValueError, case)

    def test_steam_only_owned_options_and_roundtrip(self):
        self.steam_fixture()
        self.simulate_projection()
        plan = self.cli(*self.plan, success=True)
        append = tool["_steam_append"]
        title = "Second title"
        row = dict(AppName=title, Exe=self.exe, LaunchOptions=self.options, IsHidden=0,
                   appid=zlib.crc32((self.exe + title).encode()) | 0x80000000,
                   AllowOverlay=1, tags={"0": "MiOS"})
        extra = append(self.raw, [row])
        self.assertTrue(extra.startswith(self.raw[:-2]))
        self.assertEqual(append(extra, []), extra)
        self.assertEqual(tool["_steam_fields"](extra)[0]["2"]["appname"], title)
        for changed in (row, dict(row, AllowOverlay=0), dict(row, appid=123),
                        dict(row, LaunchOptions="invalid\0options")):
            with self.assertRaises(ValueError):
                append(extra if changed is row else self.raw, [changed])

        projected = f'-L "{self.core}" "{self.view / self.rel}"'
        expected = self.prefix + self.row.replace(self.options.encode(), projected.encode()) + b"\x08\x08"
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(plan["before"], hashlib.sha256(self.raw).hexdigest())
        self.assertEqual(plan["after"], hashlib.sha256(expected).hexdigest())
        self.assertEqual(plan["changed"], 1)
        row, = plan["entries"]
        self.assertEqual((row["appid"], row["disc"], row["tracks"], row["launch_options"]),
                         (self.appid, 2, 1, projected))
        self.vdf.write_bytes(expected)
        self.entry["launch_sha256"] = row["launch_sha256"]
        self.owned.write_text(json.dumps(self.ownership))
        replay = self.cli(*self.plan, success=True)
        self.assertEqual(replay["changed"], 0)
        self.assertEqual(replay["after"], plan["after"])

    def test_steam_refuses_unmounted_writable_wrong_or_aliased_view(self):
        self.steam_fixture()
        self.cli(*self.plan, mounted=False)
        with patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=0)):
            self.cli(*self.plan)
        with patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)):
            self.cli(*self.plan)
        self.view.rmdir()
        self.view.symlink_to(self.root)
        self.cli(*self.plan)
        self.view.unlink()
        self.cli(*self.plan)
        self.assertEqual(self.vdf.read_bytes(), self.raw)

    def test_steam_no_writable_track_mount_or_cross_target(self):
        self.steam_fixture()
        self.simulate_projection()
        self.cli(*self.plan, "--target", "windows")
        self.cli(*self.plan, "--mount-root", str(self.root))
        with patch.object(os, "statvfs", side_effect=lambda p: SimpleNamespace(
                f_flag=0 if p.suffix == ".bin" else os.ST_RDONLY)):
            self.cli(*self.plan)
        self.ssot.write_text(self.ssot.read_text().replace("roms:ro", "roms:rw"))
        self.cli(*self.plan)

    def test_steam_wrong_disc_or_substituted_track(self):
        self.steam_fixture()
        self.simulate_projection()
        foreign = self.options.replace(self.rel, "psx/cue/B/B.cue")
        self.vdf.write_bytes(self.raw.replace(self.options.encode(), foreign.encode()))
        self.entry["launch_sha256"] = hashlib.sha256(foreign.encode()).hexdigest()
        self.owned.write_text(json.dumps(self.ownership))
        self.cli(*self.plan)
        self.vdf.write_bytes(self.raw)
        self.entry["launch_sha256"] = hashlib.sha256(self.options.encode()).hexdigest()
        self.owned.write_text(json.dumps(self.ownership))
        track = (self.view / self.rel).with_suffix(".bin")
        track.unlink()
        track.symlink_to((self.root / self.rel).with_suffix(".bin"))
        self.cli(*self.plan)

    def test_steam_changed_ownership_duplicate_and_corrupt_shortcuts(self):
        self.steam_fixture()
        self.simulate_projection()
        for data in (self.raw[:-1], self.raw + b"\0", self.raw.replace(b"A & B", b"Other"),
                     self.raw.replace(b"-L ", b"-v "), self.raw[:-2] + b"\x002\0" + self.row + b"\x08\x08"):
            self.vdf.write_bytes(data)
            self.cli(*self.plan)
        self.vdf.write_bytes(self.raw)
        self.owned.write_text('{"entries": {}}')
        self.cli(*self.plan)
        self.assertEqual(self.vdf.read_bytes(), self.raw)

    def transaction_fixture(self):
        self.steam_fixture()
        account = "12345"
        token = "mios-" + hashlib.sha256(account.encode()).hexdigest()[:16]
        self.vdf = self.mount / ".local/share/Steam/userdata" / account / "config/shortcuts.vdf"
        self.owned = self.mount / ".local/share/mios/mios-retroarch/mios-steam" / token / "owned.json"
        for path in (self.vdf, self.owned):
            path.parent.mkdir(mode=0o700, parents=True)
        self.vdf.write_bytes(self.raw)
        self.original_ledger = json.dumps(self.ownership).encode()
        self.owned.write_bytes(self.original_ledger)
        self.plan = ["--steam-readonly-plan", str(self.vdf), str(self.owned)]
        self.records_file = self.view / "assets/mios/catalogue.json"
        (self.root / "assets/mios").mkdir(parents=True)
        self.records_file.parent.mkdir(parents=True)
        (self.root / "assets/mios/catalogue.json").write_text(json.dumps(self.records))
        self.simulate_projection()
        self.idle = self.enterContext(patch.dict(tool["main"].__globals__, {"_steam_idle": lambda: None}))
        self.guard = self.cli(*self.plan, success=True)["transaction_sha256"]
        self.apply = [*self.plan, "--steam-apply", self.guard]
        self.rollback = [*self.plan, "--steam-rollback", self.guard]

    def test_transaction_apply_retry_rollback(self):
        self.transaction_fixture()
        self.assertEqual(self.cli(*self.apply, success=True)["files_updated"], 2)
        options = self.options.replace(str(self.root), str(self.view))
        self.assertEqual(self.vdf.read_bytes(), self.prefix + self.row.replace(
            self.options.encode(), options.encode()) + b"\x08\x08")
        ledger = json.loads(self.owned.read_bytes())
        self.assertEqual(ledger["after"], hashlib.sha256(self.vdf.read_bytes()).hexdigest())
        self.assertEqual(ledger["entries"]["psx:TEST-123"]["launch_sha256"],
                         hashlib.sha256(options.encode()).hexdigest())
        self.assertEqual(self.cli(*self.apply, success=True)["files_updated"], 0)
        self.assertEqual(self.cli(*self.plan, success=True)["changed"], 0)
        self.assertEqual(self.cli(*self.rollback, success=True)["files_updated"], 2)
        self.assertEqual(self.cli(*self.rollback, success=True)["files_updated"], 0)
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)
        self.assertEqual(list(self.owned.parent.glob("*.vdf")), [])

    def test_transaction_refuses_stale_digest_busy_or_unmounted(self):
        self.transaction_fixture()
        self.cli(*self.plan, "--steam-apply", "0" * 64)
        self.cli(*self.apply, mounted=False)
        self.cli(*self.rollback)
        with patch.dict(tool["main"].__globals__, {"_steam_idle": tool["_steam_idle"]}), \
                patch("subprocess.run", return_value=SimpleNamespace(returncode=0)):
            self.cli(*self.apply)
        self.owned.write_bytes(self.original_ledger + b" ")
        self.cli(*self.apply)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger + b" ")
        self.owned.write_bytes(self.original_ledger)
        self.vdf.write_bytes(self.raw.replace(b"Original tag", b"Personal tag"))
        self.cli(*self.apply)
        self.assertIn(b"Personal tag", self.vdf.read_bytes())
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)
        self.assertFalse(list(self.owned.parent.glob("mios-steam-*.json")))

    def test_transaction_recovers_split_write_without_replaying_shortcuts(self):
        self.transaction_fixture()
        replace = os.replace

        def interrupt(src, dest):
            if dest == self.vdf:
                raise OSError("simulated failure before Steam commit")
            replace(src, dest)

        for retry in (self.rollback, self.apply):
            with patch.object(os, "replace", side_effect=interrupt):
                self.cli(*self.apply)
            self.assertEqual(self.vdf.read_bytes(), self.raw)
            self.assertNotEqual(self.owned.read_bytes(), self.original_ledger)
            self.assertFalse(list(self.vdf.parent.glob(".mios-steam-*")))
            self.assertEqual(self.cli(*retry, success=True)["files_updated"], 1)
        self.vdf.write_bytes(self.vdf.read_bytes().replace(b"Original tag", b"Edited tag"))
        self.cli(*self.rollback)
        self.assertIn(b"Edited tag", self.vdf.read_bytes())

    def test_transaction_refuses_other_account_or_hardlinked_file(self):
        self.transaction_fixture()
        other = self.owned.parent.parent / "mios-0000000000000000" / "owned.json"
        other.parent.mkdir(mode=0o700)
        other.write_bytes(self.original_ledger)
        wrong = [*self.plan[:2], str(other)]
        token = self.cli(*wrong, success=True)["transaction_sha256"]
        self.cli(*wrong, "--steam-apply", token)
        os.link(self.vdf, self.vdf.with_name("linked.vdf"))
        self.cli(*self.apply)
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)

    def test_transaction_refuses_changed_recovery_record(self):
        self.transaction_fixture()
        self.cli(*self.apply, success=True)
        before = (self.vdf.read_bytes(), self.owned.read_bytes())
        journal, = self.owned.parent.glob("mios-steam-*.json")
        self.assertEqual(journal.read_bytes(), self.original_ledger)
        journal.write_bytes(self.original_ledger + b" ")
        self.cli(*self.rollback)
        self.assertEqual(before, (self.vdf.read_bytes(), self.owned.read_bytes()))

    def test_transaction_refuses_mount_loss_before_game_list_commit(self):
        self.transaction_fixture()
        real_replace = os.replace
        mounted = True

        def detach(src, dest):
            nonlocal mounted
            real_replace(src, dest)
            if dest == self.owned:
                mounted = False

        with patch.object(os, "replace", side_effect=detach), \
                patch.object(os, "statvfs", side_effect=lambda p: SimpleNamespace(
                    f_flag=os.ST_RDONLY if mounted else 0)):
            self.cli(*self.apply)
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(self.cli(*self.rollback, success=True)["files_updated"], 1)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)

    def dolphin_fixture(self, rules="", *, suffix="nkit.iso", revision=1):
        self.ssot.write_text(self.ssot.read_text().replace("[gaming.catalogue.trusted_cores]",
            '[gaming.catalogue.trusted_cores]\nngc = "/usr/lib64/libretro/dolphin_libretro.so"') + rules)
        name = "Display test"
        rel = "ngc/" + suffix.split(".")[-1] + "/" + name + "/" + name + "." + suffix
        p = self.root / rel
        p.parent.mkdir(parents=True)
        header = b"GABCDE" + bytes((0, revision)) + bytes(20) + bytes.fromhex("c2339f3d")
        with p.open("wb") as stream:
            if suffix == "ciso":
                stream.write(b"CISO" + (0x200000).to_bytes(4, "little") + b"\x01" + bytes(0x8000 - 9))
            stream.write(header)
            if suffix == "ciso":
                stream.truncate(0x208000)
        self.records = [dict(verified=True, platform="ngc", serial="GABCDE",
                             title=name, disc=1, rel_path=rel)]
        self.records_file = self.root / "assets/mios/catalogue.json"
        self.records_file.parent.mkdir(parents=True)
        return p

    def dolphin_cli(self, *args, success=False):
        with patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)):
            return self.cli("--dolphin-profiles", *args, success=success)

    def test_dolphin_nkit_profiles_keep_the_real_stem_across_targets(self):
        self.dolphin_fixture("""
[gaming.retroarch.dolphin]
prefer_verified_widescreen = true
[gaming.retroarch.dolphin.wide_profiles.GABCDEr1]
method = "native_menu"
""")
        profiles = self.dolphin_cli(success=True)
        self.assertEqual(profiles, self.dolphin_cli("--target", "windows", success=True))
        row, = profiles
        self.assertEqual((row["cfg"], row["opt"]), ("Display test.nkit.cfg", "Display test.nkit.opt"))
        self.assertEqual(row["game_ini"], "GABCDEr1.ini")
        self.assertEqual(row["display"], {"method": "native_menu", "requires": "native_selection"})

    def test_dolphin_ciso_uses_header_revision_and_named_sys_rule_only(self):
        self.dolphin_fixture("""
[gaming.retroarch.dolphin]
prefer_verified_widescreen = true
[gaming.retroarch.dolphin.wide_profiles.GABCDEr1]
method = "bundled_gecko"
name = "16:9 Widescreen"
game_ini_sha256 = "%s"
""" % ("a"*64), suffix="ciso")
        row, = self.dolphin_cli(success=True)
        self.assertEqual(row["cfg"], "Display test.cfg")
        self.assertEqual(row["display"]["requires"], "verified_core_and_system_data")
        self.assertEqual(row["display"]["name"], "16:9 Widescreen")
        self.ssot.write_text(self.ssot.read_text().replace("GABCDEr1", "GABCDEr0"))
        self.assertEqual(self.dolphin_cli(success=True)[0]["display"], {"method": "original"})

    def test_dolphin_default_tiers_resolve_disc_rules_and_opt_out(self):
        self.dolphin_fixture("""
[gaming.retroarch.dolphin]
prefer_verified_widescreen = true
[gaming.retroarch.dolphin.wide_profiles.GABCDEr1]
method = "native_menu"
""")
        explicit = self.dolphin_cli(success=True)
        self.steam_fixture()
        self.default_layers()
        self.volumes.unlink()
        self.assertEqual(self.dolphin_cli(success=True), explicit)
        custom = self.drop / "95-graphics.toml"
        custom.write_text("[gaming.retroarch.dolphin]\nprefer_verified_widescreen = false\n")
        self.assertEqual(self.dolphin_cli(success=True)[0]["display"], {"method": "original"})
        custom.write_text("[gaming.retroarch]\ndolphin = 0\n")
        self.dolphin_cli()

    def test_dolphin_settings_do_not_rekey_steam(self):
        self.transaction_fixture()
        self.default_layers()
        guard = self.cli(*self.plan, success=True)["transaction_sha256"]
        (self.drop / "95-graphics.toml").write_text("""[gaming.retroarch.dolphin]
prefer_verified_widescreen = true
[gaming.retroarch.dolphin.wide_profiles.GABCDEr1]
method = "native_menu"
""")
        self.assertEqual(guard, self.cli(*self.plan, success=True)["transaction_sha256"])

    def test_dolphin_unknown_game_and_metadata_override_are_inert(self):
        self.dolphin_fixture()
        self.records[0].update(display={"method": "bundled_gecko"}, revision=0, aspect_ratio_index=1)
        row, = self.dolphin_cli(success=True)
        self.assertEqual(row["display"], {"method": "original"})
        self.assertEqual(row["revision"], 1)

    def test_dolphin_rejects_unowned_nondisc_or_ambiguous_profiles(self):
        disc = self.dolphin_fixture(suffix="iso")
        self.cli("--dolphin-profiles")
        self.dolphin_cli("--disc", "1")
        self.records[0]["disc"] = 2
        self.dolphin_cli()
        self.records[0]["disc"] = 1
        other = self.root / "ngc/iso/Other/DISPLAY TEST.iso"
        other.parent.mkdir()
        other.write_bytes(b"G12345" + disc.read_bytes()[6:])
        self.records.append(dict(verified=True, platform="ngc", serial="G12345", title="Other",
                                 disc=1, rel_path=other.relative_to(self.root).as_posix()))
        self.dolphin_cli()

    def test_dolphin_rejects_stale_catalogue_alias_and_unmounted_media(self):
        self.dolphin_fixture()
        self.cli("--dolphin-profiles", mounted=False)
        with patch.object(os, "statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)):
            self.cli("--dolphin-profiles", success=True)
            self.records_file = self.mount / "stale.json"
            self.records[0]["title"] = "Stale"
            self.cli("--dolphin-profiles")
            p = self.root / "assets/mios/catalogue.json"
            p.rename(self.mount / "prior.json")
            p.symlink_to(self.records_file)
            self.cli("--dolphin-profiles")

    def test_dolphin_never_accepts_raw_or_unqualified_hacks(self):
        rule = {"method": "bundled_gecko", "name": "16:9 Widescreen v2", "game_ini_sha256": "1"*64}
        for change in ({"code": "custom"}, {"name": "unreviewed"}, {"method": "force_wide"},
                       {"game_ini_sha256": "garbage"}, {"method": "native_menu"}):
            with self.subTest(change=change), self.assertRaises(ValueError):
                tool["_dolphin_rule"]({"prefer_verified_widescreen": True,
                    "wide_profiles": {"GABCDEr0": {**rule, **change}}}, "GABCDE", 0)
        self.assertEqual(tool["_dolphin_rule"]({"prefer_verified_widescreen": False,
            "wide_profiles": {"GABCDEr0": rule}}, "GABCDE", 0), {"method": "original"})

    def test_gamecube_ciso(self):
        rel = "ngc/ciso/Example/Example.ciso"
        path = self.root / rel
        path.parent.mkdir(parents=True)
        header = b"CISO" + (0x200000).to_bytes(4, "little") + b"\x01" + bytes(0x8000 - 9)
        content = b"GABCDE" + bytes(22) + bytes.fromhex("c2339f3d")
        with path.open("wb") as stream:
            stream.write(header + content)
            stream.truncate(0x208000)
        check = tool["media_path"]
        self.assertEqual(check(self.root, rel, "ngc", "GABCDE"), path)
        with path.open("ab") as stream:
            stream.write(b"NKIT  v2" + bytes(0x238))
        self.assertEqual(check(self.root, rel, "ngc", "GABCDE"), path)
        with self.assertRaises(ValueError):
            check(self.root, rel, "ngc", "GZZZZZ")
        other = self.root / "psx/ciso/Example/Example.ciso"
        other.parent.mkdir(parents=True)
        path.rename(other)
        with self.assertRaises(ValueError):
            check(self.root, other.relative_to(self.root).as_posix(), "psx", "GABCDE")
        other.rename(path)
        for offset, bad in [(0, b"CSO!"), (4, bytes(4)), (8, b"\x00"), (9, b"\x02"),
                            (0x801c, bytes(4)), (0x208000, b"bad!")]:
            with path.open("r+b") as stream:
                stream.seek(offset)
                saved = stream.read(len(bad))
                stream.seek(offset)
                stream.write(bad)
            with self.assertRaises(ValueError):
                check(self.root, rel, "ngc", "GABCDE")
            with path.open("r+b") as stream:
                stream.seek(offset)
                stream.write(saved)
        with path.open("r+b") as stream:
            stream.truncate(0x8070)
        with self.assertRaises(ValueError):
            check(self.root, rel, "ngc", "GABCDE")

    def default_layers(self):
        """Isolate all six tier inputs, including when running in a system test account."""
        self.use_layers = True
        self.drop = self.mount / "operator.d"
        self.drop.mkdir()
        settings = self.ssot.read_text().split("[services.romm]", 1)
        base = self.mount / "vendor.toml"
        base.write_text(settings[0] + "\n[security.operator_tier]\nvalues = []\ntoggles = []\n")
        host = self.mount / "host.toml"
        host.write_text("[services.romm]" + settings[1].split("[containers.", 1)[0])
        self.volumes = self.drop / "90-romm.toml"
        self.volumes.write_text("[containers." + settings[1].split("[containers.", 1)[1])
        self.enterContext(patch.dict(os.environ, {
            "MIOS_VENDOR_TOML": str(base), "MIOS_VENDOR_TOML_D": str(self.mount / "vendor.d"),
            "MIOS_HOST_TOML": str(host), "MIOS_HOST_TOML_D": str(self.mount / "host.d"),
            "MIOS_USER_TOML": str(self.mount / "operator.toml"), "MIOS_USER_TOML_D": str(self.drop),
        }))
        self.enterContext(patch.object(os, "geteuid", return_value=10001))

    def test_default_tiers_and_explicit_snapshot(self):
        self.steam_fixture()
        self.simulate_projection()
        self.default_layers()
        with patch.dict(tool["main"].__globals__, {"installed_binary": lambda p: None}), \
                patch("os.access", return_value=True):
            self.assertEqual(self.cli(*self.args, success=True)["backend"], "romm-view")
            self.assertEqual(self.cli("--playlist", "psx", success=True)["items"][1]["path"],
                             str(self.view / self.rel))
            self.cli(*self.args, mounted=False)
            original = self.volumes.read_text()
            self.volumes.write_text(original.replace(":ro", ":rw"))
            self.cli(*self.args)
            self.volumes.write_text("[broken")
            self.cli("--playlist", "psx")
            self.use_layers = False
            self.assertEqual(self.cli(*self.args, success=True)["backend"], "romm-view")

    def test_default_client_and_steam_layer_guard(self):
        self.transaction_fixture()
        self.default_layers()
        token = self.cli(*self.plan, success=True)["transaction_sha256"]
        self.assertNotEqual(token, self.guard)
        override = self.drop / "92-override.toml"
        override.write_text('[gaming.catalogue.playlists.psx]\ndatabase = "Another.lpl"\n')
        self.cli(*self.plan, "--steam-apply", token)
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)
        self.assertFalse(list(self.owned.parent.glob("mios-steam-*.json")))
        self.volumes.unlink()
        item = self.cli("--playlist", "psx", success=True)["items"][1]
        self.assertEqual(item["path"], str(self.root / self.rel))
        self.assertEqual(item["db_name"], "Another.lpl")
        self.cli(*self.plan)

    def test_steam_rechecks_layers_before_writing(self):
        self.transaction_fixture()
        self.default_layers()
        token = self.cli(*self.plan, success=True)["transaction_sha256"]
        (self.drop / "93-unrelated.toml").write_text('[other]\nsetting = "unrelated"\n')
        self.assertEqual(token, self.cli(*self.plan, success=True)["transaction_sha256"])

        def change_view():
            self.volumes.write_text(self.volumes.read_text().replace(":ro", ":rw"))

        with patch.dict(tool["main"].__globals__, {"_steam_idle": change_view}):
            self.cli(*self.plan, "--steam-apply", token)
        self.assertIn(":rw", self.volumes.read_text())
        self.assertEqual(self.vdf.read_bytes(), self.raw)
        self.assertEqual(self.owned.read_bytes(), self.original_ledger)
        self.assertFalse(list(self.owned.parent.glob("mios-steam-*.json")))

    def test_authority_uses_same_disc_and_readonly_view_as_steam(self):
        self.steam_fixture()
        self.simulate_projection()
        binaries = []
        with patch.dict(tool["main"].__globals__, {"installed_binary": binaries.append}), \
                patch("os.access", return_value=True):
            result = self.cli(*self.args, success=True)
            self.assertEqual(result["backend"], "romm-view")
            self.assertEqual(result["argv"], ["/usr/bin/retroarch", "-L", self.core,
                                              str(self.view / self.rel)])
            self.assertEqual(binaries, [Path("/usr/bin/retroarch"), Path(self.core)])
            self.assertEqual(self.cli(*self.args, "--backend", result["backend"],
                                      success=True), result)
            self.cli(*self.args, "--mount-root", str(self.root))
            self.cli(*self.args, mounted=False)
        rows = self.cli("--playlist", "psx", success=True)["items"]
        self.assertEqual([r["path"] for r in rows], [str(self.view / r["rel_path"])
                                                    for r in reversed(self.records)])
        self.assertEqual(self.cli("--playlist", "psx", "--target", "windows",
                                  success=True)["items"][1]["path"],
                         r"V:\roms\psx\cue\A & B\Original (Disc 2).cue")
        self.cli("--playlist", "psx", "--target", "windows", "--backend", "romm-view")
        self.assertEqual(self.vdf.read_bytes(), self.raw)

    def test_local_view_cannot_bypass_core_or_track_validation(self):
        self.cli(*self.args, "--backend", "romm-view")
        self.steam_fixture()
        self.simulate_projection()
        checked = []

        def missing_core(path):
            checked.append(path)
            if path == Path(self.core):
                raise ValueError("absent system core")

        with patch.dict(tool["main"].__globals__, {"installed_binary": missing_core}), \
                patch("os.access", return_value=True):
            self.cli(*self.args)
        self.assertEqual(checked, [Path("/usr/bin/retroarch"), Path(self.core)])
        with patch.object(os, "statvfs", side_effect=lambda p: SimpleNamespace(
                f_flag=0 if p.suffix == ".bin" else os.ST_RDONLY)):
            self.cli("--playlist", "psx")
            with patch.dict(tool["main"].__globals__, {"installed_binary": lambda p: None}), \
                    patch("os.access", return_value=True):
                self.cli(*self.args)
        self.ssot.write_text(self.ssot.read_text().replace("roms:ro", "roms:rw"))
        self.cli("--playlist", "psx")

    def test_missing_or_changed_local_view_never_falls_back_to_network(self):
        self.steam_fixture()
        self.cli("--playlist", "psx")
        self.simulate_projection()
        roots = tool["_romm_roots"]
        for args in [self.args, ["--playlist", "psx"]]:
            calls = []

            def changing_root(doc, calls=calls):
                calls.append(True)
                if len(calls) > 1:
                    raise ValueError("projection gone")
                return roots(doc)

            with patch.dict(tool["main"].__globals__, {"_romm_roots": changing_root,
                                                       "installed_binary": lambda p: None}), \
                    patch("os.access", return_value=True):
                self.cli(*args)
            self.assertEqual(len(calls), 2)

    def test_cartridge_and_disc_headers(self):
        for platform, serial, suffix, data in (
                ("n64", "N7EE", ".z64", b"\x80\x37\x12\x40" + bytes(55) + b"N7EE\x01"),
                ("ngc", "ABCD01", ".nkit.iso", b"ABCD01" + bytes(22) + bytes.fromhex("c2339f3d"))):
            media = self.root / platform / suffix.split(".")[-1] / "Example" / ("Example" + suffix)
            media.parent.mkdir(parents=True)
            media.write_bytes(data)
            rel = str(media.relative_to(self.root))
            self.assertEqual(tool["media_path"](self.root, rel, platform, serial), media)
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, rel, platform, "X" + serial[1:])
            media.write_bytes(data[:-1])
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, rel, platform, serial)

    @staticmethod
    def _sample_3ds():
        # Header-only synthetic identifiers. No game data or key material.
        data = bytearray(0x5000)
        data[0x100:0x110] = b"NCSD" + (40).to_bytes(4, "little") + b"TEST-001"
        data[0x120:0x128] = (32).to_bytes(4, "little") + (8).to_bytes(4, "little")
        data[0x4100:0x4110] = b"NCCH" + (8).to_bytes(4, "little") + b"TEST-001"
        data[0x4150:0x415a] = b"CTR-P-TSTE"
        data[0x418f] = 4
        return data

    def test_3ds_media_identity_and_projection(self):
        for fmt in ("3ds", "cci"):
            rel = f"3ds/{fmt}/Example/Example.{fmt}"
            path = self.root / rel
            path.parent.mkdir(parents=True)
            path.write_bytes(self._sample_3ds())
            self.assertEqual(tool["media_path"](self.root, rel, "3ds", "TSTE"), path)
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, rel, "3ds", "TSTJ")
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, rel, "nds", "TSTE")
            alias = path.with_name("Extra." + fmt)
            alias.hardlink_to(path)
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, rel, "3ds", "TSTE")

    def test_3ds_rejects_bad_headers_encrypted_or_redirected_media(self):
        rel = "3ds/3ds/Game/Game.3ds"
        target = self.root / rel
        target.parent.mkdir(parents=True)
        for bit in (0x100, 0x104, 0x108, 0x120, 0x124, 0x18e, 0x4100, 0x4104, 0x4108, 0x4150, 0x418e, 0x418f):
            with self.subTest(header=hex(bit)):
                buf = self._sample_3ds()
                buf[bit] ^= 4
                target.write_bytes(buf)
                with self.assertRaises(ValueError):
                    tool["media_path"](self.root, rel, "3ds", "TSTE")
        target.write_bytes(self._sample_3ds()[:-1])
        with self.assertRaises(ValueError):
            tool["media_path"](self.root, rel, "3ds", "TSTE")
        target.write_bytes(self._sample_3ds())
        for ext in ("cci", "iso", "7z"):
            other = target.with_suffix("." + ext)
            other.write_bytes(self._sample_3ds())
            with self.assertRaises(ValueError):
                tool["media_path"](self.root, other.relative_to(self.root).as_posix(), "3ds", "TSTE")

    def test_explicit_handheld_supplements(self):
        parse = tool["_handheld_catalogue"]
        for system in ("nds", "3ds"):
            rows = [dict(platform=system, serial=serial) for serial in ("TSTE", "TSTJ")]
            self.assertEqual(parse(json.dumps(rows).encode()), rows)
        for bad in (None, {}, [], ["3ds"], [{"platform": "ps2"}],
                    [{"platform": "3ds"}, {"platform": "nds"}], [{"platform": "nds"}, None]):
            with self.assertRaises(ValueError):
                parse(json.dumps(bad).encode())
        with self.assertRaises(ValueError):
            parse(b'[{"platform":"nds","platform":"3ds"}]')

    def test_direct_appimage_pin_does_not_relax_archive_verification(self):
        digest = tool["_package_digest"]
        cfg = {"package": "release.appimage", "appimage_sha256": "a" * 64}
        self.assertEqual(digest(cfg), "a" * 64)
        self.assertEqual(digest(dict(cfg, package_sha256="a" * 64)), "a" * 64)
        with self.assertRaises(ValueError):
            digest(dict(cfg, package_sha256="b" * 64))
        cfg["package"] = "release.zip"
        with self.assertRaises(KeyError):
            digest(cfg)
        self.assertEqual(digest(dict(cfg, package_sha256="b" * 64)), "b" * 64)

    def test_private_core_digest_cannot_cross_platforms_or_change_pins(self):
        digest = tool["_private_core_digest"]
        cfg = {"private_core_sha256": {"n64": "a" * 64}}
        self.assertEqual(digest(cfg, {}, "n64"), "a" * 64)
        self.assertEqual(digest({}, {"private_core_sha256": "b" * 64}, "n64"), "b" * 64)
        with self.assertRaises(KeyError):
            digest(cfg, {}, "psx")
        with self.assertRaises(ValueError):
            digest(cfg, {"private_core_sha256": "b" * 64}, "n64")

    def test_shared_distro_projection_and_explicit_local_drive(self):
        source = self.ssot.read_text().replace("[gaming.catalogue]",
                                               '[gaming.catalogue]\nwsl_distribution = "Example-Distro"')
        self.ssot.write_text(source)
        args = ("--playlist", "psx", "--target", "windows")
        with patch("os.statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)):
            self.assertTrue(self.cli(*args, success=True)["items"][0]["path"].startswith("V:\\"))
            source = source.replace(r"windows_root = 'V:\roms\psx'", "")
            self.ssot.write_text(source)
            result = self.cli(*args, success=True)["items"][0]["path"]
            self.assertTrue(result.startswith("\\\\wsl.localhost\\Example-Distro\\"))
            self.ssot.write_text(source.replace("Example-Distro", "../invalid"))
            self.cli(*args)

    def test_native_metadata_cannot_select_a_program(self):
        for key in ("native_ports", "appimage", "package_path", "native_PATH"):
            source = copy.deepcopy(self.records)
            source[0]["extra"] = {key: "other"}
            with self.assertRaises(ValueError):
                tool["build_catalogue"](source, self.policy)

    def test_port_requires_verified_disc_and_readonly_mount(self):
        medium = self.game / "Original (Disc 1).cue"
        policy = copy.deepcopy(self.policy)
        policy["native_ports"] = {"psx:TEST-123": {
            "disc": 1, "rom_sha256": hashlib.sha256(medium.read_bytes()).hexdigest()}}
        entry, = tool["build_catalogue"](self.records, policy)
        plan = tool["_choice_plan"]
        with patch.object(Path, "is_mount", return_value=True), patch.dict(plan.__globals__, {
                "_port_launch": lambda *a: (["/native"], self.mount),
                "_chooser_core": lambda *a: (["/retroarch"], None)}):
            with patch("os.statvfs", return_value=SimpleNamespace(f_flag=0)), self.assertRaises(ValueError):
                plan(entry, policy, "smb", None, 1)
            with patch("os.statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)):
                self.assertEqual(set(plan(entry, policy, "smb", None, 1)), {"native", "retroarch"})
                with self.assertRaises(ValueError):
                    plan(entry, policy, "smb", None, 2)
                medium.write_text(medium.read_text() + "\n")
                with self.assertRaises(ValueError):
                    plan(entry, policy, "smb", None, 1)

    def test_fullscreen_seeds_only_private_new_config(self):
        profile = {"fullscreen": True, "config": "example.json"}
        tool["_seed_display"](profile, self.mount)
        config = self.mount / profile["config"]
        self.assertIs(json.loads(config.read_text())["Window"]["Fullscreen"]["Enabled"], True)
        old = '{"Window":{"Fullscreen":{"Enabled":false}},"audio":"custom"}'
        config.write_text(old)
        tool["_seed_display"](profile, self.mount)
        self.assertEqual(config.read_text(), old)
        profile["config"] = "../escape.json"
        with self.assertRaises(ValueError):
            tool["_seed_display"](profile, self.mount)
        link = self.mount / "extra.json"
        link.symlink_to(config)
        profile["config"] = link.name
        with self.assertRaises(ValueError):
            tool["_seed_display"](profile, self.mount)

    def test_native_choice_explicit_authority_uses_only_metadata(self):
        from unittest.mock import Mock

        choose = tool["_game_choice"]
        read = tool["_choice_manifest"]
        manifest = self.mount / "authority/assets/mios/catalogue.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_text(json.dumps(self.records))
        manifest.chmod(0o600)
        lower = self.mount / "authority"
        lower.chmod(0o700)
        policy = copy.deepcopy(self.policy)
        policy["native_choice_catalogue_source"] = "vault_writer"
        policy["native_ports"] = {"psx:TEST-123": {"disc": 1, "label": "Sample"}}
        doc = {"gaming": {"catalogue": policy}, "containers": {"mios-romm": {}}}
        view = self.mount / "view"
        stale = view / "assets/mios/catalogue.json"
        stale.parent.mkdir(parents=True)
        stale.write_bytes(b'[{"truncated":')
        self.assertEqual(read(policy, lower, view), manifest.read_bytes())
        with patch.dict(read.__globals__, {"_romm_media": Mock(side_effect=ValueError("stale"))}):
            with self.assertRaises(ValueError):
                read({}, lower, view)
        for configured, origin in (("unknown", lower), ("vault_writer", None)):
            with self.assertRaises(ValueError):
                read(dict(native_choice_catalogue_source=configured), origin, view)
        planned = {"native": (["/native"], self.mount), "retroarch": (["/retroarch"], None)}

        def inspect(entry, pol, storage, requested, disc, *, host):
            self.assertIs(host, doc)
            self.assertEqual((storage, requested, disc), ("romm-view", None, 1))
            self.assertEqual(entry["game_id"], "psx:TEST-123")
            return planned

        output = io.StringIO()
        with (patch.dict(choose.__globals__, {"_romm_roots": lambda d: (lower, view),
                    "_choice_plan": inspect, "_launch_settings": lambda path: (doc, b"")}),
              patch("os.execv") as execute, contextlib.redirect_stdout(output)):
            self.assertEqual(tool["main"](["--game-id", "psx:TEST-123", "--check"]), 0)
            self.assertEqual(json.loads(output.getvalue())["modes"], ["native", "retroarch"])
            execute.assert_not_called()
            reject = Mock(side_effect=ValueError("media identity mismatch"))
            with patch.dict(choose.__globals__, {"_choice_plan": reject}):
                with self.assertRaisesRegex(ValueError, "media identity"):
                    choose(doc, "psx:TEST-123", check=True)

            def replace(*args):
                tmp = manifest.with_suffix(".new")
                tmp.write_bytes(manifest.read_bytes() + b" ")
                tmp.replace(manifest)
                return "retroarch"

            with patch.dict(choose.__globals__, {"_pick_mode": replace}):
                with self.assertRaisesRegex(ValueError, "changed while selecting"):
                    choose(doc, "psx:TEST-123")
            execute.assert_not_called()
        self.assertEqual(stale.read_bytes(), b'[{"truncated":')

    def test_native_authority_rejects_unsafe_manifest_and_parents(self):
        read = tool["_choice_manifest"]
        policy = {"native_choice_catalogue_source": "vault_writer"}
        lower = self.mount / "writer"
        manifest = lower / "assets/mios/catalogue.json"
        manifest.parent.mkdir(parents=True)
        manifest.write_bytes(b"[]")
        for item in (lower, lower / "assets", manifest.parent, manifest):
            saved = item.stat().st_mode & 0o777
            item.chmod(saved | 0o020)
            with self.subTest(item=item), self.assertRaises(ValueError):
                read(policy, lower, self.root)
            item.chmod(saved)
        link = lower / "second"
        link.hardlink_to(manifest)
        with self.assertRaises(ValueError):
            read(policy, lower, self.root)
        link.unlink()
        manifest.rename(link)
        manifest.symlink_to(link)
        with self.assertRaises(ValueError):
            read(policy, lower, self.root)
        manifest.unlink()
        manifest.write_bytes(b"")
        with self.assertRaises(ValueError):
            read(policy, lower, self.root)
        with manifest.open("wb") as f:
            f.truncate(32 * 1024 * 1024 + 1)
        with self.assertRaises(ValueError):
            read(policy, lower, self.root)

    def test_selection_dialog_cancellation_and_revalidation(self):
        directory = self.root / "assets/mios"
        directory.mkdir(parents=True)
        records = directory / "catalogue.json"
        records.write_text(json.dumps(self.records))
        policy = copy.deepcopy(self.policy)
        policy["native_ports"] = {"psx:TEST-123": {"disc": 1, "label": "Sample"}}
        doc = {"gaming": {"catalogue": policy}}
        choose = tool["_game_choice"]
        first = {"retroarch": (["/retroarch"], None), "native": (["/game"], self.mount)}
        with patch.object(Path, "is_mount", return_value=True), \
                patch("os.statvfs", return_value=SimpleNamespace(f_flag=os.ST_RDONLY)), \
                patch("os.execv") as run, patch.dict(choose.__globals__, {
                    "_choice_plan": lambda *a, **kw: first, "_pick_mode": lambda *a: None}):
            self.assertEqual(choose(doc, "psx:TEST-123"), 0)
            run.assert_not_called()
            answers = iter([first, {"retroarch": first["retroarch"]}])
            with patch.dict(choose.__globals__, {"_choice_plan": lambda *a, **kw: next(answers),
                                                "_pick_mode": lambda *a: "native"}):
                with self.assertRaises(ValueError):
                    choose(doc, "psx:TEST-123")
            run.assert_not_called()

    def test_selection(self):
        with patch.dict(tool["main"].__globals__, {"installed_binary": lambda p: None}), \
                patch("os.access", return_value=True):
            result = self.cli(*self.args, success=True)
        self.assertEqual(result["argv"], ["/usr/bin/retroarch", "-L", self.policy["trusted_cores"]["psx"],
                                          str(self.game / "Original (Disc 2).cue")])
        self.cli("--launch-id", "psx:TEST-123", "--disc", "3")
        self.cli(*self.args, mounted=False)
        self.cli(*self.args, "--mount-root", "/tmp")

    def test_projections(self):
        self.records.append(self.records[0])
        for target in ("linux", "windows"):
            rows = self.cli("--playlist", "psx", "--target", target, success=True)["items"]
            self.assertEqual([r["label"] for r in rows], ["A & B (Disc 1)", "A & B (Disc 2)"])
            self.assertEqual(rows[0]["path"], str(self.game / "Original (Disc 1).cue") if target == "linux"
                             else r"V:\roms\psx\cue\A & B\Original (Disc 1).cue")
            self.assertEqual(rows[0]["core_path"], "DETECT")
            self.assertEqual(rows[0]["crc32"], "TEST-123|serial")

    def test_refuse_metadata(self):
        for key in ("core", "argv", "mount_root", "command"):
            self.records[0]["nested"] = {key: "override"}
            self.cli(*self.args)
        self.records[0].pop("nested")
        self.records[0]["verified"] = False
        self.cli(*self.args)

    def test_refuse_alias_escape_or_wrong_platform(self):
        cue = self.game / "Original (Disc 2).cue"
        cue.write_text('FILE "../outside.bin" BINARY\n')
        self.cli("--playlist", "psx")
        cue.unlink()
        cue.symlink_to(self.game / "Original (Disc 1).cue")
        self.cli("--playlist", "psx")
        for path in ("../outside.iso", "/outside.iso", "C:/outside.iso", "ps2/iso/title/file.iso",
                     "psx/iso/title/x.iso#other", "psx/iso/title/file.iso:stream"):
            self.records[0]["rel_path"] = path
            self.cli("--playlist", "psx")

    def test_refuse_ambiguous_or_untrusted_entry(self):
        entry = tool["build_catalogue"](self.records, self.policy)[0]
        for changed in (dict(core="/tmp/core.so"), dict(discs=entry["discs"] * 2),
                        dict(game_id="psx:OTHER")):
            with self.assertRaises(ValueError):
                tool["resolve_launch_argv"](entry | changed, self.policy, "smb", self.root, 2)

    def test_mixed_archive_set_is_not_partially_exported(self):
        self.records[0]["rel_path"] = "psx/7z/A & B/Disc 2.7z"
        self.assertEqual(self.cli("--playlist", "psx", success=True)["items"], [])

    def test_reject_windows_aliases(self):
        for name in ("nul.iso", "Disc?.iso"):
            (self.game / name).write_bytes(b"fixture")
            self.records[0]["rel_path"] = "psx/cue/A & B/" + name
            self.cli("--playlist", "psx", "--target", "windows")

    def test_cross_title_disc_collision(self):
        self.records.append(dict(self.records[0], serial="OTHER-123"))
        self.cli("--playlist", "psx")

    def test_mount_root_and_windows_local_unc(self):
        self.ssot.write_text(self.ssot.read_text().replace(str(self.mount), str(self.root))
                             .replace('roms = "roms"', 'root_is_library = true')
                             .replace(r"windows_root = 'V:\roms\psx'", 'wsl_distribution = "Example-Distro"'))
        with patch("os.statvfs") as fs:
            fs.return_value.f_flag = 0
            self.cli("--playlist", "psx")
            fs.return_value.f_flag = 1
            args = ("--playlist", "psx", "--target", "windows")
            rows = self.cli(*args, success=True)["items"]
            self.assertEqual(rows[0]["path"], r"\\wsl.localhost\Example-Distro" +
                             str(self.game / "Original (Disc 1).cue").replace("/", "\\"))
            self.cli(*args, mounted=False)
            self.ssot.write_text(self.ssot.read_text().replace("Example-Distro", "../other"))
            self.cli(*args)

    def test_arbitrary_unc_refused(self):
        self.ssot.write_text(self.ssot.read_text().replace(r"V:\roms\psx", r"\\untrusted\share\psx"))
        self.cli("--playlist", "psx", "--target", "windows")

    def test_iso_and_archive_are_one_disc(self):
        base = self.records[0]
        self.records = [dict(base, disc=1, rel_path=f"psx/{fmt}/Example/Title.{fmt}")
                        for fmt in ("7z", "iso")]
        path = self.root / self.records[1]["rel_path"]
        path.parent.mkdir(parents=True)
        path.write_bytes(b"synthetic")
        catalogue = self.cli("--media-variants", success=True)
        self.assertEqual(len(catalogue), 1)
        disc, = catalogue[0]["discs"]
        self.assertEqual([row["format"] for row in disc["media"]], ["7z", "iso"])
        self.assertEqual(disc["rel_path"], self.records[1]["rel_path"])
        self.records.reverse()
        self.assertEqual(self.cli("--media-variants", success=True), catalogue)
        self.assertNotIn("media", self.cli(success=True)[0]["discs"][0])
        item, = self.cli("--playlist", "psx", success=True)["items"]
        self.assertEqual(item["path"], str(path))
        self.records[1]["verified"] = False
        self.cli("--media-variants")

    def test_conflicting_variant_refused(self):
        for alt in ("psx/7z/Other/A.7z", "psx/iso/Game/B.iso", "psx/7z/Game/B.7z",
                    "psx/iso/Game/A.7z", "ps2/7z/Game/A.7z"):
            self.records = [dict(self.records[0], rel_path=name)
                            for name in ("psx/iso/Game/A.iso", alt)]
            self.cli("--media-variants")

    def test_archive_catalogue_only(self):
        self.records = [dict(self.records[0], rel_path="psx/7z/A & B/A & B.7z")]
        self.assertEqual(len(self.cli(success=True)), 1)
        self.assertEqual(self.cli("--playlist", "psx", success=True)["items"], [])
        self.cli(*self.args)


if __name__ == "__main__":
    unittest.main()
