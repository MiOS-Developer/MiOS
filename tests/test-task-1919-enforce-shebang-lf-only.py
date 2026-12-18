#!/usr/bin/env python3
# AI-hint: Task 1919 test: python-tool scaffold must carry a self-pointing AI-related, a shebang and LF-only endings.
# AI-related: usr/share/mios/templates/python-tool, usr/libexec/mios/mios-new, usr/libexec/mios/check-template-conformance
# AI-functions: TestScaffoldSelfReference
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
TEMPLATE = os.path.join(ROOT, "usr/share/mios/templates/python-tool")
MIOS_NEW = os.path.join(ROOT, "usr/libexec/mios/mios-new")


def related_line(text):
    for ln in text.splitlines():
        if ln.startswith("# AI-related:"):
            return ln.split(":", 1)[1].strip()
    return ""


def scaffold(name):
    scratch = tempfile.mkdtemp(prefix="mios-t1919-")
    os.makedirs(os.path.join(scratch, "usr/share/mios"))
    with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as s, \
         open(os.path.join(scratch, "usr/share/mios/mios.toml"), "wb") as d:
        d.write(s.read())
    env = dict(os.environ, MIOS_DRIFT_CHECK_ROOT=scratch,
               MIOS_TEMPLATES_DIR=os.path.dirname(TEMPLATE))
    r = subprocess.run([sys.executable, MIOS_NEW, "python-tool", name],
                       env=env, capture_output=True, text=True)
    return scratch, r


class TestScaffoldSelfReference(unittest.TestCase):
    def test_template_shape(self):
        data = open(TEMPLATE, "rb").read()
        self.assertTrue(data.startswith(b"#!/usr/bin/env python3\n"))
        self.assertNotIn(b"\r", data)

    def test_template_does_not_point_at_itself(self):
        rel = related_line(open(TEMPLATE, encoding="utf-8").read())
        self.assertTrue(rel, "AI-related missing")
        self.assertNotIn("usr/share/mios/templates", rel)
        self.assertEqual(rel, "{{path}}")
        for t in ("bash", "bash-verb", "bash-tool", "automation-step"):
            other = open(os.path.join(os.path.dirname(TEMPLATE), t), encoding="utf-8").read()
            self.assertEqual(related_line(other).split(",")[0], "{{path}}", t)

    def test_scaffold_points_at_produced_file(self):
        scratch, r = scaffold("demo")
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        out = os.path.join(scratch, "usr/libexec/mios/mios-demo.py")
        text = open(out, "rb").read().decode()
        self.assertNotIn("\r", text)
        self.assertTrue(text.startswith("#!"))
        rel = related_line(text)
        self.assertTrue(rel.lstrip("/").endswith("usr/libexec/mios/mios-demo.py"), rel)
        self.assertNotIn("{{", text)
        self.assertTrue(os.access(out, os.X_OK), "python-tool scaffold must be executable")

    def test_negative_wrong_pointer_is_detected(self):
        bad = "# AI-related: /usr/share/mios/templates/python-tool\n"
        self.assertIn("usr/share/mios/templates", related_line(bad))


GOOD = b"#!/usr/bin/env python3\n# AI-hint: demo tool.\n# AI-related: /usr/libexec/mios/mios-%s.py\nprint(1)\n"


def conform(files):
    """Run the python conformance twin over a scratch root holding `files` {rel: (bytes, mode)}."""
    scratch = tempfile.mkdtemp(prefix="mios-t1919-conform-")
    assert os.path.realpath(scratch) != "/"
    os.makedirs(os.path.join(scratch, "usr/libexec/mios"))
    for rel in ("usr/lib/mios/mios_tools/ai_tag.py", "usr/share/mios/mios.toml"):
        os.makedirs(os.path.dirname(os.path.join(scratch, rel)), exist_ok=True)
        shutil.copy(os.path.join(ROOT, rel), os.path.join(scratch, rel))
    for rel, (data, mode) in files.items():
        path = os.path.join(scratch, rel)
        with open(path, "wb") as fh:
            fh.write(data)
        os.chmod(path, mode)
    nothing = os.path.join(scratch, "absent.toml")  # no host/user layer: only the vendor SSOT counts
    env = dict(os.environ, MIOS_CONFORM_BIN="/nonexistent",  # force the python twin
               MIOS_RESOLVER_NATIVE="0", MIOS_THEME_ROOT=ROOT,
               MIOS_VENDOR_TOML=os.path.join(ROOT, "usr/share/mios/mios.toml"),
               MIOS_HOST_TOML=nothing, MIOS_USER_TOML=nothing)
    r = subprocess.run([sys.executable, os.path.join(ROOT, "usr/libexec/mios/check-template-conformance"),
                        "--root", scratch, "--max-unconforming", "0"],
                       env=env, capture_output=True, text=True)
    return r.returncode, r.stdout + r.stderr


class TestConformanceScriptRules(unittest.TestCase):
    def run_one(self, data, mode=0o755):
        return conform({"usr/libexec/mios/mios-demo.py": (data, mode)})

    def test_conforming_script_is_green(self):
        rc, out = self.run_one(GOOD % b"demo")
        self.assertEqual(rc, 0, out)

    def test_crlf_is_red(self):
        rc, out = self.run_one((GOOD % b"demo").replace(b"\n", b"\r\n"))
        self.assertNotEqual(rc, 0)
        self.assertIn("LF-only", out)

    def test_missing_shebang_is_red(self):
        rc, out = self.run_one((GOOD % b"demo").split(b"\n", 1)[1])
        self.assertNotEqual(rc, 0)
        self.assertIn("shebang", out)

    def test_non_executable_is_red(self):
        rc, out = self.run_one(GOOD % b"demo", 0o644)
        self.assertNotEqual(rc, 0)
        self.assertIn("executable bit", out)

    def test_rules_registered_in_ssot(self):
        toml = open(os.path.join(ROOT, "usr/share/mios/mios.toml"), encoding="utf-8").read()
        self.assertIn("[template_script_rules]", toml)


if __name__ == "__main__":
    unittest.main()
