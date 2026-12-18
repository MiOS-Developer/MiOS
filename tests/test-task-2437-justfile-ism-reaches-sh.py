#!/usr/bin/env python3
"""task_2437: a Make-ism `$$` in the Justfile reaches sh as a PID.

`just` does not treat `$` specially, so `$$x` is handed to sh as `<pid>x`.
Checks: no `$$` in any recipe; the Justfile parses with every dependency known;
embed-log and usb-installer really run (and fail loudly) in a scratch tree
with a stub `podman`.  Stdlib only: python3 tests/test-task-2437-justfile-ism-reaches-sh.py
"""
import os
import re
import shutil
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
JUSTFILE = os.path.join(ROOT, "Justfile")
JUST = shutil.which("just")


def make_dollar_lines(text):
    return [i + 1 for i, l in enumerate(text.splitlines()) if "$$" in l]


def split_line_vars(text):
    """Variables assigned on one recipe line and read on a later one.  Each line of a
    non-shebang recipe is its own sh, so the later read silently sees an empty value."""
    bad, body, shebang, cont = [], [], False, False
    def flush():
        for i, (n, l) in enumerate(body):
            m = re.match(r"\s+@?([A-Za-z_]\w*)=", l)
            if m and not l.rstrip().endswith("\\") and not shebang:
                if any(re.search(r"\$\{?%s\b" % m.group(1), x) for _, x in body[i + 1:]):
                    bad.append(n)
    in_str = False
    for n, l in enumerate(text.splitlines(), 1):
        if in_str:  # body of a ''' string value, not a recipe
            in_str = l.count("'''") % 2 == 0
            continue
        if l.count("'''") % 2 == 1:
            flush(); body, shebang, in_str = [], False, True
        elif l[:1] in (" ", "\t"):
            if not body and l.strip().startswith("#!"):
                shebang = True
            body.append((n, l))
        elif l.strip():
            flush(); body, shebang = [], False
    flush()
    return bad


class Static(unittest.TestCase):
    def test_no_variable_lost_between_recipe_lines(self):
        with open(JUSTFILE) as f:
            self.assertEqual(split_line_vars(f.read()), [])

    def test_split_line_detector_negative_control(self):
        self.assertEqual(split_line_vars("r:\n    @A=1\n    @echo $A\n"), [2])
        self.assertEqual(split_line_vars("r:\n    #!/bin/sh\n    A=1\n    echo $A\n"), [])
        self.assertEqual(split_line_vars("r:\n    @A=1; \\\n    echo $A\n"), [])

    def test_no_make_dollar_in_any_recipe(self):
        bad = make_dollar_lines(open(JUSTFILE).read())
        self.assertEqual(bad, [], "Make-style `$$` reaches sh as a PID on lines %s" % bad)

    def test_detector_flags_make_dollar(self):  # negative control
        self.assertEqual(make_dollar_lines("a\nLOG=$$(ls)\n"), [2])
        self.assertEqual(make_dollar_lines('LOG="$(ls)"; echo "${LOG}"\n'), [])

    @unittest.skipUnless(JUST, "just not installed")
    def test_justfile_parses_with_all_dependencies(self):
        r = subprocess.run([JUST, "--justfile", JUSTFILE, "--dump"],
                           capture_output=True, text=True, cwd=ROOT)
        self.assertEqual(r.returncode, 0, r.stderr)


@unittest.skipUnless(JUST, "just not installed")
class Run(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="mios-t2437-")
        self.addCleanup(shutil.rmtree, self.tmp, True)
        for n in ("usr", "tools", "VERSION"):
            os.symlink(os.path.join(ROOT, n), os.path.join(self.tmp, n))
        self.bin = os.path.join(self.tmp, "stubbin")
        os.mkdir(self.bin)
        self.calls = os.path.join(self.tmp, "podman.calls")
        stub = os.path.join(self.bin, "podman")
        with open(stub, "w") as f:
            f.write('#!/bin/sh\necho "$@" >> "%s"\n'
                    'while [ $# -gt 0 ]; do [ "$1" = -f ] && cp "$2" "%s.cf"; shift; done\n'
                    'exit 0\n' % (self.calls, self.calls))
        os.chmod(stub, 0o755)

    def just(self, *args):
        env = dict(os.environ, PATH=self.bin + os.pathsep + os.environ["PATH"], TMPDIR=self.tmp)
        return subprocess.run([JUST, "--justfile", JUSTFILE, "--working-directory", self.tmp, *args],
                              capture_output=True, text=True, env=env)

    def test_embed_log_fails_loudly_without_logs(self):
        r = self.just("embed-log")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("No build logs found", r.stdout + r.stderr)
        self.assertFalse(os.path.exists(self.calls))

    def test_embed_log_builds_with_real_log_path(self):
        os.mkdir(os.path.join(self.tmp, "logs"))
        open(os.path.join(self.tmp, "logs", "build-1.log"), "w").close()
        r = self.just("embed-log")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("Found: logs/build-1.log", r.stdout)
        cf = open(self.calls + ".cf").read()
        self.assertIn("COPY logs/build-1.log /usr/share/mios/build-logs/latest-build.log", cf)

    def test_usb_installer_copies_iso(self):
        os.makedirs(os.path.join(self.tmp, "build", "iso"))
        open(os.path.join(self.tmp, "build", "iso", "x.iso"), "w").write("iso")
        r = self.just("--no-deps", "usb-installer")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(os.path.isfile(os.path.join(self.tmp, "build", "usb-installer", "x-usb.iso")))

    def test_usb_installer_fails_loudly_without_iso(self):
        r = self.just("--no-deps", "usb-installer")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("no .iso", r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
