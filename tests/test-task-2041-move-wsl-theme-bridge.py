#!/usr/bin/env python3
"""task 2041: wsl-theme-bridge reads [theme.wsl_bridge] and re-projects on a light/dark flip."""
import os, shutil, stat, subprocess, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
BRIDGE = os.path.join(ROOT, "usr/libexec/mios/wsl-theme-bridge.sh")
VENDOR = os.path.join(ROOT, "usr/share/mios/mios.toml")


def _exe(path, body):
    with open(path, "w") as f:
        f.write("#!/bin/bash\n" + body)
    os.chmod(path, os.stat(path).st_mode | stat.S_IXUSR)


class Bridge(unittest.TestCase):
    def run_bridge(self, toml, regval="0x1", wslg=True, env_extra=None):
        d = tempfile.mkdtemp(prefix="t2041-")
        self.addCleanup(shutil.rmtree, d, True)
        bindir = os.path.join(d, "bin"); os.mkdir(bindir)
        log = os.path.join(d, "log")
        _exe(os.path.join(bindir, "gsettings"), 'echo "gsettings $*" >> "%s"\n' % log)
        _exe(os.path.join(bindir, "reg.exe"),
             'printf "    AppsUseLightTheme    REG_DWORD    %s\\r\\n" "%s"\n' % ("%s", regval))
        _exe(os.path.join(d, "reproject"), 'echo "reproject $*" >> "%s"\n' % log)
        vendor = os.path.join(d, "vendor.toml")
        with open(vendor, "w") as f:
            f.write(toml.replace("@RP@", os.path.join(d, "reproject")))
        wslg_dir = os.path.join(d, "wslg")
        if wslg:
            os.mkdir(wslg_dir)
        env = {"PATH": bindir + ":/usr/bin:/bin", "HOME": d, "MIOS_THEME_ONCE": "1",
               "MIOS_THEME_WSLG_DIR": wslg_dir, "MIOS_VENDOR_TOML": vendor,
               "MIOS_HOST_TOML": os.path.join(d, "none"), "MIOS_USER_TOML": os.path.join(d, "none2")}
        env.update(env_extra or {})
        r = subprocess.run(["/bin/bash", BRIDGE], env=env, capture_output=True, text=True, timeout=30)
        out = open(log).read() if os.path.exists(log) else ""
        return r, out

    def test_ssot_documents_keys(self):
        t = open(VENDOR).read()
        self.assertIn("[theme.wsl_bridge]", t)
        for k in ("poll_interval_s", "dark_gtk_theme", "light_gtk_theme", "dark_color_scheme",
                  "light_color_scheme", "reproject_cmd"):
            self.assertIn(k, t.split("[theme.wsl_bridge]")[1].split("\n[")[0])

    def test_mapping_from_toml_and_reproject(self):
        toml = ('[theme.wsl_bridge]\nlight_color_scheme="prefer-light"\nlight_gtk_theme="my-light"\n'
                'reproject_cmd="@RP@ flip"\n')
        r, out = self.run_bridge(toml, "0x1")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("color-scheme prefer-light", out)
        self.assertIn("gtk-theme my-light", out)
        self.assertIn("reproject flip", out)

    def test_dark_mapping_from_toml(self):
        toml = '[theme.wsl_bridge]\ndark_gtk_theme="my-dark"\ndark_color_scheme="dk"\nreproject_cmd=""\n'
        r, out = self.run_bridge(toml, "0x0")
        self.assertIn("color-scheme dk", out)
        self.assertIn("gtk-theme my-dark", out)
        self.assertNotIn("reproject", out)  # empty disables

    def test_vendor_literals_without_keys(self):
        r, out = self.run_bridge("[theme]\nmode='dark'\n", "0x0", env_extra={"MIOS_THEME_WSL_BRIDGE_REPROJECT_CMD": ""})
        self.assertIn("color-scheme prefer-dark", out)
        self.assertIn("gtk-theme adw-gtk3-dark", out)

    def test_negative_wsl_guard_and_unknown_value(self):
        r, out = self.run_bridge("[theme.wsl_bridge]\nreproject_cmd='@RP@'\n", "0x1", wslg=False)
        self.assertEqual((r.returncode, out), (0, ""))
        r, out = self.run_bridge("[theme.wsl_bridge]\nreproject_cmd='@RP@'\n", "0x7")
        self.assertEqual((r.returncode, out), (0, ""))  # no flip detected, nothing projected

    def test_failing_reproject_degrades_open(self):
        r, out = self.run_bridge("[theme.wsl_bridge]\nreproject_cmd='/nonexistent/x'\n", "0x1")
        self.assertEqual(r.returncode, 0)
        self.assertIn("gtk-theme adw-gtk3", out)


if __name__ == "__main__":
    unittest.main()
