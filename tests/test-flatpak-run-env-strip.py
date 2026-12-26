#!/usr/bin/env python3
# AI-hint: Exercise the real native login/app environment boundary with 7,000 generated configuration exports, custom runtime values and negative controls.
# AI-related: tools/native/mios-resolver/src/emit.rs, tools/native/mios-gen/src/main.rs, usr/libexec/mios/mios-flatpak-run, usr/lib/mios/userenv.sh
# AI-doc: usr/share/doc/mios/manual/tests.md
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
RESOLVER = os.environ.get("MIOS_RESOLVER_BIN", "/usr/bin/mios-resolver")
GEN = os.environ.get("MIOS_GEN_BIN", "/usr/bin/mios-gen")


class RuntimeEnvironment(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-app-env-")
        self.root = Path(self.tmp.name)
        vendor = self.root / "usr/share/mios"
        vendor.mkdir(parents=True)
        text = "[build_data]\n" + "".join(f'key{i} = "value{i}"\n' for i in range(7000))
        text += ('[ai]\nendpoint = "http://configured.invalid/v1"\nmodel = "configured-model"\n'
                 '[env]\nMIOS_EXPLICIT_APP = "operator value"\n'
                 '[desktop.hyprland]\nsession_env_keep = ["MIOS_AI_ENDPOINT", "MIOS_AI_MODEL"]\n')
        (vendor / "mios.toml").write_text(text)
        (vendor / "referenced_names.txt").write_text("MIOS_BUILD_DATA_KEY0\ninvalid-name\n7INVALID\n")
        self.env = {
            "PATH": os.defpath, "HOME": str(self.root), "LANG": "C.UTF-8",
            "MIOS_VENDOR_TOML": str(vendor / "mios.toml"),
            "MIOS_HOST_TOML": str(self.root / "absent-host"),
            "MIOS_USER_TOML": str(self.root / "absent-user"),
            "DISPLAY": ":fixture", "WAYLAND_DISPLAY": "wayland-fixture",
            "DBUS_SESSION_BUS_ADDRESS": "unix:path=/fixture/bus",
            "XDG_RUNTIME_DIR": "/fixture/runtime",
            "OPENAI_API_KEY": "synthetic-auth", "CUSTOM_APP": "custom value",
            "MIOS_CUSTOM_AGENT": "custom agent value",
        }
        for mode in ("shell", "login-shell"):
            result = subprocess.run([RESOLVER, "--root", str(self.root), "--emit="+mode],
                                    env=self.env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            (self.root / (mode+".sh")).write_text(result.stdout)

    def tearDown(self):
        self.tmp.cleanup()

    def child_environment(self, login):
        commands = 'set -e\n. "$1/shell.sh"\n'
        if login:
            commands += '. "$1/login-shell.sh"\n'
        # Full configuration is still available in the shell after projection.
        commands += ('test "$MIOS_BUILD_DATA_KEY6999" = value6999 || exit 90\n'
                     'exec /usr/bin/python3 -c "import json,os;print(json.dumps(dict(os.environ)))"\n')
        result = subprocess.run(["bash", "--noprofile", "--norc", "-c", commands, "_", str(self.root)],
                                env=self.env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return json.loads(result.stdout)

    def test_login_keeps_full_shell_values_but_bounds_child_exports(self):
        before = self.child_environment(False)
        after = self.child_environment(True)
        self.assertGreater(len(before), 7000, "negative control must exceed the sandbox argument budget")
        self.assertLess(len(after), 100)
        self.assertNotIn("MIOS_BUILD_DATA_KEY6999", after)
        self.assertEqual(after["MIOS_BUILD_DATA_KEY0"], "value0")
        for key in ("DISPLAY", "WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS", "XDG_RUNTIME_DIR",
                    "OPENAI_API_KEY", "CUSTOM_APP", "MIOS_CUSTOM_AGENT"):
            self.assertEqual(after[key], self.env[key])
        self.assertEqual(after["MIOS_AI_ENDPOINT"], "http://configured.invalid/v1")
        self.assertEqual(after["MIOS_EXPLICIT_APP"], "operator value")

    def test_application_handoff_keeps_explicit_overrides(self):
        inherited = self.child_environment(False)
        inherited["MIOS_BUILD_DATA_KEY2"] = "caller override"
        command = [GEN, "application-exec", "--root", str(self.root), "--",
                   "/usr/bin/python3", "-c", "import json,os;print(json.dumps(dict(os.environ)))"]
        result = subprocess.run(command, env=inherited, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        after = json.loads(result.stdout)
        self.assertLess(len(after), 100)
        self.assertEqual(after["MIOS_BUILD_DATA_KEY2"], "caller override")
        self.assertEqual(after["MIOS_CUSTOM_AGENT"], "custom agent value")
        self.assertEqual(after["MIOS_EXPLICIT_APP"], "operator value")
        self.assertEqual(after["OPENAI_API_KEY"], "synthetic-auth")
        self.assertNotIn("MIOS_BUILD_DATA_KEY6999", after)

    def test_userenv_login_scope_bounds_children_and_default_stays_complete(self):
        bindir = self.root / "resolver-bin"
        bindir.mkdir()
        shim = bindir / "mios-resolver"
        shim.write_text("#!/bin/sh\nexec "+shlex.join([RESOLVER, "--root", str(self.root)])+' "$@"\n')
        shim.chmod(0o700)
        env = dict(self.env, PATH=str(bindir)+os.pathsep+os.defpath)
        script = ('. "$1"\n'
                  'test "$MIOS_BUILD_DATA_KEY6999" = value6999 || exit 90\n'
                  'exec /usr/bin/python3 -c "import json,os;print(json.dumps(dict(os.environ)))"\n')
        for scope, bounded in (("login", True), ("full", False)):
            result = subprocess.run(["bash", "--noprofile", "--norc", "-c", script, "_",
                                     str(ROOT / "usr/lib/mios/userenv.sh")],
                                    env=dict(env, MIOS_USERENV_SCOPE=scope),
                                    capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            inherited = json.loads(result.stdout)
            self.assertEqual("MIOS_BUILD_DATA_KEY6999" in inherited, not bounded)
            self.assertEqual(inherited["MIOS_CUSTOM_AGENT"], "custom agent value")

    @unittest.skipUnless(shutil.which("zsh"), "zsh is not installed")
    def test_zsh_login_reads_the_login_block_without_errors(self):
        """zsh has no `export -n`; a login printed one error line per unexported name."""
        script = ('emulate ksh\nmios-resolver() { cat -- "$MIOS_FIXTURE_BLOCK"; }\n'
                  'export MIOS_BUILD_DATA_KEY5=inherited\n. "$1"\n'
                  'test "$MIOS_BUILD_DATA_KEY6999" = value6999 || exit 90\n'
                  'exec /usr/bin/python3 -c "import json,os;print(json.dumps(dict(os.environ)))"\n')
        result = subprocess.run(["zsh", "-f", "-c", script, "_", str(ROOT / "usr/lib/mios/userenv.sh")],
                                env=dict(self.env, MIOS_USERENV_SCOPE="login",
                                         MIOS_FIXTURE_BLOCK=str(self.root / "login-shell.sh")),
                                capture_output=True, text=True, timeout=60)
        self.assertEqual((result.returncode, result.stderr), (0, ""))
        inherited = json.loads(result.stdout)
        self.assertLess(len(inherited), 100)
        self.assertNotIn("MIOS_BUILD_DATA_KEY5", inherited)
        self.assertEqual(inherited["MIOS_BUILD_DATA_KEY0"], "value0")

    def test_missing_runtime_catalog_fails_before_application_exec(self):
        (self.root / "usr/share/mios/referenced_names.txt").unlink()
        for args in ([RESOLVER, "--root", str(self.root), "--emit=login-shell"],
                     [GEN, "application-exec", "--root", str(self.root), "--", "/usr/bin/true"]):
            result = subprocess.run(args, env=self.env, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("runtime environment catalog", result.stderr)

    def test_flatpak_adapter_calls_native_boundary_with_large_inherited_environment(self):
        inherited = self.child_environment(False)
        bindir = self.root / "bin"
        bindir.mkdir()
        (bindir / "mios-gen").symlink_to(Path(GEN).resolve())
        inherited["PATH"] = str(bindir) + os.pathsep + os.defpath
        inherited["MIOS_TOML_ROOT"] = str(self.root)
        result = subprocess.run([str(ROOT / "usr/libexec/mios/mios-flatpak-run"), "--help"],
                                env=inherited, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("flatpak run", result.stdout)

    def test_zen_start_themes_only_a_zen_profile_without_the_current_theme(self):
        gecko = {}
        for name, home in (("zen", ".var/app/app.zen_browser.zen/.zen"), ("firefox", ".mozilla/firefox")):
            gecko[name] = self.root / home / "fixture.default"
            gecko[name].mkdir(parents=True)
            gecko[name].with_name("profiles.ini").write_text(
                "[Profile0]\nPath=fixture.default\nIsRelative=1\n[Profile1]\nPath=deleted\nIsRelative=1\n")
        css, user_js = gecko["zen"] / "chrome/userChrome.css", gecko["zen"] / "user.js"

        def start(app):
            # `flatpak run --help APP` prints its help instead of starting the app.
            subprocess.run([str(ROOT / "usr/libexec/mios/mios-flatpak-run"), "--help", app], timeout=60,
                           env={"HOME": str(self.root), "PATH": os.defpath, "LANG": "C.UTF-8",
                                "MIOS_TOML_ROOT": str(ROOT), "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
                                "MIOS_AI_ENDPOINT": "https://elsewhere.invalid/v1"}, capture_output=True, text=True)

        start("org.gnome.Epiphany")
        self.assertFalse(css.exists())
        start("app.zen_browser.zen")
        self.assertIn("BEGIN MiOS managed theme", css.read_text())
        self.assertIn("zen.view.compact.enable-at-startup", user_js.read_text())
        self.assertNotIn("elsewhere.invalid", user_js.read_text())
        # A themed profile keeps what the user changed; an outdated theme is replaced.
        user_js.write_text("// mine\n")
        start("app.zen_browser.zen")
        self.assertEqual(user_js.read_text(), "// mine\n")
        css.write_text(css.read_text().replace("{", "{ /* old */", 1))
        start("app.zen_browser.zen")
        self.assertNotIn("/* old */", css.read_text())
        self.assertEqual(sorted(p.name for p in gecko["firefox"].iterdir()), [])

    def test_every_compatibility_launch_uses_shared_boundary(self):
        for relative in ("flatpak-launch", "mios-flatpak-preflight", "mios-hermes-browser", "mios-launch"):
            text = (ROOT / "usr/libexec/mios" / relative).read_text()
            self.assertIn("/usr/libexec/mios/mios-flatpak-run", text, relative)
        profile = (ROOT / "etc/profile.d/50-mios.sh").read_text()
        self.assertEqual(profile.count('MIOS_USERENV_SCOPE=login . "$_ue"'), 2)
        self.assertNotIn('setsid flatpak run', (ROOT / "usr/libexec/mios/flatpak-launch").read_text())


class WslDrawing(unittest.TestCase):
    """GTK4 apps crash on a WSL guest's software Vulkan; an app started without a login shell must not reach it."""

    def launched(self, guest, **extra):
        with tempfile.TemporaryDirectory(prefix="mios-flatpak-run-") as name:
            tmp = Path(name)
            stub = tmp / "mios-gen"
            stub.write_text('#!/bin/sh\nexec env\n')
            stub.chmod(0o755)
            (tmp / "version").write_text("Linux version 6.18-" + ("microsoft-standard-WSL2" if guest else "300.fc45"))
            env = {"PATH": f"{tmp}:{os.defpath}", "HOME": name, "MIOS_PROC_VERSION": str(tmp / "version"),
                   "MIOS_KEEP_STDIO": "1", **extra}
            result = subprocess.run(["sh", str(ROOT / "usr/libexec/mios/mios-flatpak-run"), "org.example.App"],
                                    env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            return dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)

    def test_a_guest_draws_in_software(self):
        seen = self.launched(True)
        self.assertEqual((seen["GSK_RENDERER"], seen["LIBGL_ALWAYS_SOFTWARE"]), ("cairo", "1"))

    def test_other_machines_and_explicit_choices_are_left_alone(self):
        self.assertNotIn("GSK_RENDERER", self.launched(False))
        self.assertNotIn("GSK_RENDERER", self.launched(True, MIOS_GPU_HARDWARE="1"))
        self.assertEqual(self.launched(True, GSK_RENDERER="gl")["GSK_RENDERER"], "gl")


if __name__ == "__main__":
    unittest.main()
