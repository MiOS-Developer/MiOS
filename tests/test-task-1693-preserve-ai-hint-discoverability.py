#!/usr/bin/env python3
# AI-hint: Task 1693 test: a compiled port with a sidecar [aihints] entry stays AI-hint tagged and template-conformant
# AI-related: usr/libexec/mios/mios-ai-tag, usr/libexec/mios/mios-ai-hint-coverage, usr/libexec/mios/check-template-conformance
# AI-functions: Fixture, test_registered_binary_is_tagged, test_unregistered_binary_not_counted
import os, shutil, subprocess, sys, tempfile, unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIBEXEC = os.path.join(REPO, "usr/libexec/mios")
BIN = "usr/libexec/mios/mios-ported"


def make_root(registry):
    d = tempfile.mkdtemp(prefix="mios-t1693-")
    os.makedirs(os.path.join(d, "usr/share/mios"))
    os.makedirs(os.path.join(d, "usr/libexec/mios"))
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as f:
        f.write('# AI-hint: fixture ssot\n[ai_tag]\nmax_untagged = 0\nmax_unconforming = 0\n\n'
                '[templates.bash-tool]\nmatch = "^usr/libexec/mios/mios-[\\\\w-]+$"\n'
                'required_header = true\nrequired_markers = ["set -e"]\n' + registry)
    os.makedirs(os.path.join(d, "usr/lib/mios"))
    shutil.copy(os.path.join(REPO, "usr/lib/mios/mios_toml.py"), os.path.join(d, "usr/lib/mios"))
    shutil.copytree(os.path.join(REPO, "usr/libexec/mios"), os.path.join(d, "usr/libexec/mios"), dirs_exist_ok=True,
                    ignore=lambda _d, names: [n for n in names if n not in ("mios-ai-tag",)])
    shutil.copytree(os.path.join(REPO, "usr/lib/mios/mios_tools"), os.path.join(d, "usr/lib/mios/mios_tools"),
                    dirs_exist_ok=True, ignore=shutil.ignore_patterns("__pycache__"))
    with open(os.path.join(d, BIN), "wb") as f:
        f.write(b"\x7fELF\x00\x00\x00 compiled")
    os.chmod(os.path.join(d, BIN), 0o755)
    return d


def run(tool, root, *args):
    env = dict(os.environ, MIOS_CONFORM_BIN="/nonexistent", MIOS_THEME_ROOT=root,
               MIOS_TOML_ROOT=root, MIOS_NATIVE_BIN_DIR="/nonexistent")
    return subprocess.run([sys.executable, "-I", os.path.join(LIBEXEC, tool), "--root", root, *args],
                          capture_output=True, text=True, env=env)


REG = ('\n[aihints.mios-ported]\npath = "%s"\nhint = "Ported tool"\n'
       'related = "a"\nfunctions = "main"\n' % BIN)


def cov(root):
    r = run("mios-ai-hint-coverage", root, "--json")
    import json
    return json.loads(r.stdout), r


class T(unittest.TestCase):
    def test_registered_binary_is_tagged(self):
        base, _ = cov(make_root(""))
        root = make_root(REG)
        d, r = cov(root)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(d["total"], base["total"] + 1)      # binary now walked
        self.assertEqual(d["untagged"], 0)
        r = run("check-template-conformance", root)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertIn("unconforming=0", r.stdout)

    def test_unregistered_binary_not_counted(self):
        d, _ = cov(make_root(""))
        self.assertFalse([m for m in d["missing"] if m.endswith("mios-ported")])
        self.assertEqual(d["untagged"], 0)

    def test_empty_hint_is_not_a_tag(self):
        base, _ = cov(make_root(""))
        d, _ = cov(make_root('\n[aihints.mios-ported]\npath = "%s"\nhint = ""\n' % BIN))
        self.assertEqual(d["total"], base["total"])


if __name__ == "__main__":
    unittest.main()
