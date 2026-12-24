#!/usr/bin/env python3
"""task_3656: tmpfiles.d fold keeps one rendered file; greeter directive lives in it; ceilings lowered."""
import os, re, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TMP = os.path.join(ROOT, "usr/lib/tmpfiles.d")
GREETER = "d /var/cache/mios-greeter 0750 greetd greetd -"


def directives(text):
    return [l.strip() for l in text.splitlines() if l.strip() and not l.lstrip().startswith("#")]


def toml_int(key):
    s = open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read()
    m = re.search(r"^%s\s*=\s*(\d+)" % re.escape(key), s, re.M)
    return int(m.group(1))


def projections_max():
    s = open(os.path.join(ROOT, "usr/share/mios/mios.toml")).read()
    m = re.search(r"\[legibility\.file_budget\.domains\.projections\][^\n]*\n(?:(?!\[)[^\n]*\n)*?max_files = (\d+)", s)
    return int(m.group(1))


class FoldTmpfiles(unittest.TestCase):
    def test_one_tmpfiles_file(self):
        self.assertEqual(sorted(os.listdir(TMP)), ["50-mios.conf"])

    def test_greeter_directive_present_once(self):
        d = directives(open(os.path.join(TMP, "50-mios.conf")).read())
        self.assertEqual(d.count(GREETER), 1)

    def test_not_ignored_by_git(self):
        r = subprocess.run(["git", "-C", ROOT, "check-ignore", "-q", "--no-index", "usr/lib/tmpfiles.d/50-mios.conf"])
        self.assertEqual(r.returncode, 1)
        r = subprocess.run(["git", "-C", ROOT, "check-ignore", "-q", "--no-index", "usr/lib/tmpfiles.d/mios-greeter.conf"])
        self.assertEqual(r.returncode, 0, "the folded file must not be re-trackable")

    def test_ceilings_lowered(self):
        self.assertLessEqual(toml_int("max_tracked_files"), 4587)
        self.assertLessEqual(projections_max(), 457)

    def test_negative_detector_sees_missing_directive(self):
        self.assertEqual(directives("# c\nd /x 0755 root root -\n").count(GREETER), 0)


if __name__ == "__main__":
    unittest.main()
