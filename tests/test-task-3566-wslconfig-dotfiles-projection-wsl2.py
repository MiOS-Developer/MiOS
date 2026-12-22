#!/usr/bin/env python3
"""Task 3566: .wslconfig is a dotfiles projection of [wsl2] (registry surface `wslconfig`)."""
import configparser, os, subprocess, tempfile, unittest, shutil

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = (os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-dotfiles-render")
TARGET = "usr/share/mios/wsl/wslconfig"


def run(root, *args):
    env = dict(os.environ, MIOS_THEME_ROOT=root, MIOS_TOML_ROOT=root,
               MIOS_HOST_TOML="/nonexistent.toml", MIOS_USER_TOML="/nonexistent.toml",
               MIOS_VENDOR_TOML=os.path.join(root, "usr/share/mios/mios.toml"),
               MIOS_VENDOR_TOML_D=os.path.join(root, "usr/lib/mios/mios.d"))
    r = subprocess.run([*TOOL, *args], env=env, capture_output=True, text=True)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())  # no miosd build; the message names the build command
    return r


def parse(text):
    cp = configparser.ConfigParser(interpolation=None, delimiters=("=",), comment_prefixes=("#",))
    cp.optionxform = str
    cp.read_string(text)
    return cp


class WslConfigProjection(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.mkdtemp(prefix="mios-t3566-")
        cls.root = os.path.join(cls.tmp, "tree")
        os.makedirs(cls.root)
        for rel in ("usr/share/mios", "usr/lib/mios", "usr/libexec/mios"):
            shutil.copytree(os.path.join(ROOT, rel), os.path.join(cls.root, rel),
                            symlinks=True, dirs_exist_ok=True)

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def test_surface_registered_and_committed_target_is_current(self):
        r = run(ROOT, "check", "wslconfig")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_sections_and_keys(self):
        cp = parse(open(os.path.join(ROOT, TARGET)).read())
        self.assertEqual(cp.sections(), ["wsl2", "general", "experimental"])
        self.assertEqual(cp["general"]["instanceIdleTimeout"], "-1")
        self.assertTrue(cp["general"]["distributionInstallPath"])
        self.assertEqual(cp["wsl2"]["networkingMode"], "NAT")
        self.assertEqual(cp["wsl2"]["firewall"], "true")  # lowercase literal, not True
        self.assertIn("hostAddressLoopback", cp["experimental"])
        self.assertNotIn("networkingMode", cp["experimental"])

    def test_render_follows_ssot(self):
        p = os.path.join(self.root, "usr/share/mios/mios.toml")
        s = open(p).read()
        self.assertIn('networking_mode      = "NAT"', s)
        open(p, "w").write(s.replace('networking_mode      = "NAT"', 'networking_mode      = "mirrored"', 1))
        try:
            self.assertEqual(run(self.root, "render", "wslconfig").returncode, 0)
            out = open(os.path.join(self.root, TARGET)).read()
            self.assertEqual(parse(out)["wsl2"]["networkingMode"], "mirrored")
        finally:
            open(p, "w").write(s)
            run(self.root, "render", "wslconfig")

    def test_negative_misplaced_key_is_drift(self):
        t = os.path.join(self.root, TARGET)
        good = open(t).read()
        bad = good.replace("networkingMode=NAT\n", "").replace("[experimental]\n", "[experimental]\nnetworkingMode=NAT\n")
        open(t, "w").write(bad)
        try:
            r = run(self.root, "check", "wslconfig")
            self.assertNotEqual(r.returncode, 0)
            self.assertRegex(r.stdout + r.stderr, r"wslconfig")
        finally:
            open(t, "w").write(good)

    def test_negative_orphan_template_without_surface(self):
        p = os.path.join(self.root, "usr/share/mios/mios.toml")
        s = open(p).read()
        open(p, "w").write(s.replace("[dotfiles.registry.wslconfig]", "[dotfiles.registry.wslconfig-off]", 1))
        try:
            r = run(self.root, "check")
            self.assertNotEqual(r.returncode, 0)
        finally:
            open(p, "w").write(s)

    def test_apply_target_is_user_wslconfig(self):
        r = run(ROOT, "diff", "wslconfig")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("%USERPROFILE%/.wslconfig", open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read())


if __name__ == "__main__":
    unittest.main()
