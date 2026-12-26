#!/usr/bin/env python3
"""Exercise the shipped XDG default and Portal's URL dispatch without a live desktop."""
import fcntl
import os
import runpy
import pathlib
import shutil
import subprocess
import tempfile
import time
import tomllib
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
PORTAL = ROOT / "usr/bin/mios-portal"
KINDS = ("text/html", "application/xhtml+xml", "x-scheme-handler/http", "x-scheme-handler/https")
URL = "https://example.invalid/login?next=%2Fpath&state=red%20blue#return"

FAKE_TOML = """#!/bin/sh
case "$1" in
 --dump)
  section=$2; shift 2
  for key do
   case "$section:$key" in
    desktop.portal:launcher|desktop.portal.gecko:binary) val=mios-portal ;;
    desktop.portal:runner|desktop.portal:host_qml) val=/nonexistent/mios-fixture ;;
    desktop.portal.gecko:home_url) val=https://portal.example.invalid/ ;;
    desktop.portal.gecko:install_dir) val=/usr/lib/mios/portal ;;
    desktop.portal.gecko:profile_root) val="$HOME/profile" ;;
    *:scheme) val=https ;;
    *:path) val=/ ;;
    *) val=8700 ;;
   esac
   printf '%s=%s\\n' "$key" "$val"
  done ;;
 *) printf '8700\\n' ;;
esac
"""


class TestPortalDefaultBrowser(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = pathlib.Path(tmp.name)
        for d in ("home", "bin", "config", "data", "system/applications", "system-config", "runtime"):
            (self.tmp / d).mkdir(parents=True)
        self.log = self.tmp / "argv"
        self.fake("mios-toml-get", FAKE_TOML)
        self.fake("gecko", '#!/bin/sh\nprintf "%s\\0" "$MOZ_APP_LAUNCHER" "$@" > "$MIOS_TEST_LOG"\n')
        self.fake("hyprctl", "#!/bin/sh\nexit 0\n")
        self.env = {
            "HOME": str(self.tmp / "home"),
            "PATH": str(self.tmp / "bin") + ":/usr/bin:/bin",
            "LANG": "C.UTF-8",
            "WAYLAND_DISPLAY": "mios-fixture",
            "XDG_RUNTIME_DIR": str(self.tmp / "runtime"),
            "XDG_CONFIG_HOME": str(self.tmp / "config"),
            "XDG_CONFIG_DIRS": str(self.tmp / "system-config"),
            "XDG_DATA_HOME": str(self.tmp / "data"),
            "XDG_DATA_DIRS": str(self.tmp / "system"),
            "MIOS_PORTAL_BIN": str(self.tmp / "bin/gecko"),
            "MIOS_PORTAL_PREFIX": str(self.tmp),
            "MIOS_TEST_LOG": str(self.log),
            "MIOS_TEST_PORTAL": str(PORTAL),
        }

    def fake(self, name, text):
        out = self.tmp / "bin" / name
        out.write_text(text)
        out.chmod(0o755)

    def launch(self, *argv):
        return subprocess.run(["sh", str(PORTAL), *argv], env=self.env,
                              capture_output=True, text=True, timeout=5)

    def test_gecko_receives_callback_url_as_one_argument(self):
        result = self.launch(URL)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_bytes().split(b"\0")[0], b"/usr/bin/mios-portal")
        self.assertEqual(self.log.read_bytes().split(b"\0")[-2], URL.encode())

    @unittest.skipUnless(shutil.which("gio"), "requires gio")
    def test_gio_open_routes_the_external_url_through_the_portal_launcher(self):
        shutil.copyfile(ROOT / "etc/xdg/mimeapps.list", self.tmp / "system-config/mimeapps.list")
        self.fake("mios-portal", '#!/bin/sh\nexec sh "$MIOS_TEST_PORTAL" "$@"\n')
        entry = self.tmp / "system/applications/mios-portal.desktop"
        entry.write_text("[Desktop Entry]\nType=Application\nName=MiOS Portal\n"
                         f"Exec={self.tmp / 'bin/mios-portal'} %u\n"
                         f"MimeType={';'.join(KINDS)};\n")
        subprocess.run(["gio", "open", URL], env=self.env, check=True, capture_output=True, timeout=5)
        deadline = time.monotonic() + 2
        while not self.log.exists() and time.monotonic() < deadline:
            time.sleep(0.02)
        args = self.log.read_bytes().split(b"\0")
        self.assertEqual(args[0], b"/usr/bin/mios-portal")
        self.assertEqual(args[-2], URL.encode())

    def test_explicit_home_url_is_forwarded_to_existing_gecko(self):
        run_dir = self.tmp / "runtime/mios-portal"
        run_dir.mkdir()
        with (run_dir / "lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            result = self.launch("https://portal.example.invalid/")
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(self.log.exists(), "explicit URL was dropped rather than forwarded")
        self.assertEqual(self.log.read_bytes().split(b"\0")[-2], b"https://portal.example.invalid/")

    def test_desktops_opens_that_machines_page(self):
        result = self.launch("--desktops", "mios-ps5")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_bytes().split(b"\0")[-2],
                         b"https://portal.example.invalid/#/@mios-ps5/desktops")

    def test_desktops_refuses_anything_but_a_machine_name(self):
        for bad in ((), ("",), ("-x",), ("a/b",), ("a b",), ("a#b",)):
            with self.subTest(bad=bad):
                self.assertEqual(self.launch("--desktops", *bad).returncode, 2)
                self.assertFalse(self.log.exists())

    def test_no_runtime_never_redispatches_to_itself(self):
        self.env["MIOS_PORTAL_BIN"] += ".missing"
        self.fake("xdg-mime", "#!/bin/sh\nprintf 'mios-portal.desktop\\n'\n")
        self.fake("xdg-open", '#!/bin/sh\nprintf "%s\\n" "$*" > "$MIOS_TEST_LOG"\nexit 0\n')
        result = self.launch(URL)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("No viable browser runtime", result.stderr)
        self.assertFalse(self.log.exists(), "the OS default would send the URL back to Portal")

    def test_fallback_preserves_other_browser_and_exact_url(self):
        self.env["MIOS_PORTAL_BIN"] += ".missing"
        self.fake("xdg-mime", "#!/bin/sh\nprintf 'other.desktop\\n'\n")
        self.fake("xdg-open", '#!/bin/sh\nprintf "%s\\0" "$@" > "$MIOS_TEST_LOG"\n')
        result = self.launch(URL)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.log.read_bytes(), URL.encode() + b"\0")

    def test_unknown_handler_cycle_stops_after_one_dispatch(self):
        self.env["MIOS_PORTAL_BIN"] += ".missing"
        self.fake("xdg-mime", "#!/bin/sh\nexit 1\n")
        self.fake("xdg-open", """#!/bin/sh
printf 'attempt\\n' >> "$MIOS_TEST_LOG"
[ "$(wc -l < "$MIOS_TEST_LOG")" -le 1 ] || exit 93
exec sh "$MIOS_TEST_PORTAL" "$@"
""")
        result = self.launch(URL)
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("No viable browser runtime", result.stderr)
        self.assertEqual(self.log.read_text(), "attempt\n")

    @unittest.skipUnless(shutil.which("gio") and shutil.which("xdg-mime"), "requires gio and xdg-mime")
    def test_shipped_default_yields_to_existing_user_preference(self):
        config = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        desktop = config["desktop"]
        self.assertEqual(desktop["default_applications"]["launchers"][0], "mios-portal")
        launcher = desktop["launchers"]["mios-portal"]
        self.assertIn("%u", launcher["exec_cmd"].split())
        self.assertEqual(set(launcher["mime_type"].strip(";").split(";")), set(KINDS))
        mimeapps = ROOT / "etc/xdg/mimeapps.list"
        shutil.copyfile(mimeapps, self.tmp / "system-config/mimeapps.list")
        for app in ("mios-portal", "other"):
            (self.tmp / f"system/applications/{app}.desktop").write_text(
                f"[Desktop Entry]\nType=Application\nName={app}\nExec=/bin/true %u\n"
                f"MimeType={launcher['mime_type']}\n"
            )
        local = self.tmp / "config/mimeapps.list"
        preference = "[Default Applications]\n" + "".join(f"{kind}=other.desktop;\n" for kind in KINDS)
        for expected in ("mios-portal.desktop", "other.desktop"):
            if expected == "other.desktop":
                local.write_text(preference)
            for tool in ("gio", "xdg-mime"):
                for kind in KINDS:
                    cmd = [tool, "mime", kind] if tool == "gio" else [tool, "query", "default", kind]
                    out = subprocess.check_output(cmd, env=self.env, text=True, timeout=5).splitlines()[0]
                    self.assertEqual(out.rsplit(": ", 1)[-1], expected, (tool, kind))
            if local.exists():
                self.assertEqual(local.read_text(), preference)


class TestLegacyRepair(unittest.TestCase):
    alias = "userapp-MiOS Portal-H23XZ3.desktop"
    binary = "/usr/lib/mios/portal/firefox-bin"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = pathlib.Path(tmp.name)
        self.config = self.path / "config"
        self.data = self.path / "data"
        self.config.mkdir()
        (self.data / "applications").mkdir(parents=True)
        self.mime = self.config / "mimeapps.list"
        self.generated = self.data / "applications" / self.alias
        self.generated.write_text("[Desktop Entry]\nType=Application\nNoDisplay=true\n"
                                  f"Exec={self.binary} %u\nName=MiOS Portal\n")
        self.shipped = self.path / "mios-portal.desktop"
        self.shipped.write_text("[Desktop Entry]\nType=Application\nExec=/usr/bin/mios-portal %u\n")
        methods = runpy.run_path(str(ROOT / "usr/libexec/mios/mios-portal-repair-xdg"))
        self.repair = methods["repair"]
        self.globals = self.repair.__globals__
        desktop = self.globals["desktop"]
        # The disposable copy can be owned by a nonroot test runner; the
        # installed helper still requires a root-owned packaged entry.
        def fixture_desktop(path, owner=None):
            return desktop(path, os.getuid() if path == self.shipped else owner)
        patcher = mock.patch.dict(self.globals, {"desktop": fixture_desktop})
        patcher.start()
        self.addCleanup(patcher.stop)

    def run_repair(self, effective):
        with mock.patch.dict(self.globals, {"browser_for": lambda kind: effective.get(kind, "")}):
            return self.repair(self.config, self.data, self.shipped, self.binary, "MiOS Portal")

    def test_replaces_only_an_active_exact_generated_default(self):
        before = ("# keep comments\n[Default Applications]\n"
                  f"x-scheme-handler/https={self.alias};other.desktop;\n"
                  f"x-scheme-handler/http=other.desktop;{self.alias};\n"
                  f"text/html={self.alias};\n"
                  f"x-scheme-handler/chrome={self.alias};\n"
                  f"[Added Associations]\nx-scheme-handler/https={self.alias};\n")
        self.mime.write_text(before)
        self.mime.chmod(0o640)
        effective = {"x-scheme-handler/https": self.alias,
                     "x-scheme-handler/http": "other.desktop", "text/html": "other.desktop"}
        self.assertTrue(self.run_repair(effective))
        self.assertEqual(self.mime.read_text(), before.replace(
            f"x-scheme-handler/https={self.alias};other.desktop;",
            "x-scheme-handler/https=mios-portal.desktop;other.desktop;",
        ))
        self.assertEqual(self.mime.stat().st_mode & 0o777, 0o640)
        self.assertFalse(self.run_repair(effective))

    def test_never_migrates_a_custom_lookalike(self):
        self.generated.write_text(self.generated.read_text().replace(
            self.binary, "/usr/bin/custom-browser"
        ))
        before = f"[Default Applications]\nx-scheme-handler/https={self.alias};\n"
        self.mime.write_text(before)
        self.assertFalse(self.run_repair({"x-scheme-handler/https": self.alias}))
        self.assertEqual(self.mime.read_text(), before)

    def test_respects_explicit_removed_portal_association(self):
        before = (f"[Default Applications]\nx-scheme-handler/https={self.alias};\n"
                  "[Removed Associations]\nx-scheme-handler/https=mios-portal.desktop;\n")
        self.mime.write_text(before)
        self.assertFalse(self.run_repair({"x-scheme-handler/https": self.alias}))
        self.assertEqual(self.mime.read_text(), before)

    def test_never_follows_a_preferences_symlink(self):
        other = self.path / "other-config"
        other.write_text("[Default Applications]\n")
        self.mime.symlink_to(other)
        with self.assertRaises(OSError):
            self.run_repair({})
        self.assertTrue(self.mime.is_symlink())
        self.assertEqual(other.read_text(), "[Default Applications]\n")


if __name__ == "__main__":
    unittest.main()
