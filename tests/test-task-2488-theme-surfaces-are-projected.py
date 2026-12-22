# AI-hint: A colour literal in a theme surface outside the registry fails mios-theme-render --check-surfaces (task_2488).
# AI-related: usr/libexec/mios/mios-theme-render, usr/share/mios/mios.toml ([theme.surface_gate])
import os, shutil, subprocess, tempfile, unittest

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
MIOSD = os.path.join(ROOT, "tools", "lib", "miosd.sh")
SSOT = os.path.join("usr", "share", "mios", "mios.toml")


def scratch():
    d = tempfile.mkdtemp(prefix="mios-surface-gate-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    shutil.copy(os.path.join(ROOT, SSOT), os.path.join(d, SSOT))
    return d


def put(d, rel, text):
    p = os.path.join(d, rel)
    os.makedirs(os.path.dirname(p), exist_ok=True)
    with open(p, "w") as f:
        f.write(text)


def render(root):
    r = subprocess.run([MIOSD, "mios-theme-render", "--check-surfaces", "--root", root], capture_output=True, text=True)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())
    return r


def check(d):
    subprocess.run(["git", "init", "-q", d], check=True)
    subprocess.run(["git", "-C", d, "add", "-A"], check=True, capture_output=True)
    return render(d)


class SurfaceGate(unittest.TestCase):
    def setUp(self):
        self.d = scratch()
        self.addCleanup(shutil.rmtree, self.d, True)

    def test_repo_is_clean(self):
        r = render(ROOT)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)

    def test_unregistered_hex_fails(self):
        put(self.d, "etc/newapp/theme.conf", "background = #1a2b3c\n")
        r = check(self.d)
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("etc/newapp/theme.conf", r.stdout)

    def test_unregistered_rgba_fails(self):
        put(self.d, "usr/share/mios/newapp/style.css", "a { color: rgba(1, 2, 3, .5); }\n")
        self.assertEqual(check(self.d).returncode, 1)

    def test_colourless_file_passes(self):
        put(self.d, "etc/newapp/app.conf", "font = mono\nissue = #12\n")
        self.assertEqual(check(self.d).returncode, 0)

    def test_palette_definition_exempt(self):
        put(self.d, "usr/share/mios/theme/extra.css", "a { color: #abcdef; }\n")
        self.assertEqual(check(self.d).returncode, 0)

    def test_registered_target_passes(self):
        # etc/btop/themes/mios.theme is a [dotfiles.registry.btop] target
        put(self.d, "etc/btop/themes/mios.theme", "x = #abcdef\n")
        self.assertEqual(check(self.d).returncode, 0)


if __name__ == "__main__":
    unittest.main()
