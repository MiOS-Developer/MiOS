#!/usr/bin/env python3
"""task_2267: [legibility].max_ps_lines must be a tight ratchet (no slack over measured PowerShell)."""
import os, re, subprocess, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SLACK = 20  # lines of headroom a ceiling may keep over the measured count


def ceiling(text):
    sec = text.split("\n[legibility]\n", 1)[1].split("\n[", 1)[0]
    m = re.search(r"^max_ps_lines\s*=\s*(\d+)", sec, re.M)
    return int(m.group(1)) if m else None


def measured(root):
    files = subprocess.check_output(["git", "-C", root, "ls-files"], text=True).split("\n")
    n = 0
    for r in files:
        if not r.endswith((".ps1", ".psm1")) or not os.path.isfile(os.path.join(root, r)):
            continue
        data = open(os.path.join(root, r), "rb").read()
        head = data[:600].decode("utf-8", "replace").upper()
        if "GENERATED" in head and "DO NOT EDIT" in head:
            continue
        n += data.count(b"\n")
    return n


class PsCeiling(unittest.TestCase):
    def test_ceiling_is_tight(self):
        text = open(os.path.join(ROOT, "usr/share/mios/mios.toml"), encoding="utf-8").read()
        c, m = ceiling(text), measured(ROOT)
        self.assertIsNotNone(c)
        self.assertGreaterEqual(c, m, "ceiling below measured: gate would fail")
        self.assertLessEqual(c - m, SLACK, f"ceiling {c} has {c - m} lines of slack over measured {m}")

    def test_negative_parser(self):
        self.assertIsNone(ceiling("\n[legibility]\nmax_x = 1\n"))
        self.assertEqual(ceiling("\n[legibility]\nmax_ps_lines = 5 # c\n[other]\nmax_ps_lines = 9\n"), 5)


if __name__ == "__main__":
    unittest.main()
