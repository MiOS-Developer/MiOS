#!/usr/bin/env python3
# AI-hint: Checks that a compiled port with a sidecar [aihints] entry stays AI-hint tagged and template-conformant
# AI-related: tools/lib/miosd.sh, usr/libexec/mios/mios-ai-hint-coverage, usr/libexec/mios/check-template-conformance
# AI-functions: make_root, run, cov, test_registered_binary_is_tagged, test_unregistered_binary_not_counted
import json, os, shutil, subprocess, tempfile, unittest

REPO = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
BIN = "usr/libexec/mios/mios-ported"


def make_root(registry):
    d = tempfile.mkdtemp(prefix="mios-t1693-")
    unittest.addModuleCleanup(shutil.rmtree, d, True)
    os.makedirs(os.path.join(d, "usr/share/mios"))
    os.makedirs(os.path.join(d, "usr/libexec/mios"))
    with open(os.path.join(d, "usr/share/mios/mios.toml"), "w") as f:
        f.write('# AI-hint: fixture ssot\n[ai_tag]\nmax_untagged = 0\nmax_unconforming = 0\n\n'
                '[templates.bash-tool]\nmatch = "^usr/libexec/mios/mios-[\\\\w-]+$"\n'
                'required_header = true\nrequired_markers = ["set -e"]\n' + registry)
    with open(os.path.join(d, "usr/libexec/mios/mios-script"), "w") as f:
        f.write("#!/bin/bash\n# AI-hint: fixture tool\nset -e\n")
    with open(os.path.join(d, BIN), "wb") as f:
        f.write(b"\x7fELF\x00\x00\x00 compiled")
    os.chmod(os.path.join(d, BIN), 0o755)
    return d


def run(tool, root, *args):
    env = dict(os.environ, MIOS_CONFORM_BIN="/nonexistent", MIOS_THEME_ROOT=root, MIOS_TOML_ROOT=root)
    r = subprocess.run([os.path.join(REPO, "tools/lib/miosd.sh"), tool, "--root", root, *args],
                       capture_output=True, text=True, env=env)
    if r.returncode == 127:
        raise unittest.SkipTest("no miosd build: cd src/mios-rs && cargo build -p miosd")
    return r


REG = ('\n[aihints.mios-ported]\npath = "%s"\nhint = "Ported tool"\n'
       'related = "a"\nfunctions = "main"\n' % BIN)


def cov(root):
    r = run("mios-ai-hint-coverage", root, "--json")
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
