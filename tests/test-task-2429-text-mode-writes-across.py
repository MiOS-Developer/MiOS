#!/usr/bin/env python3
"""Task 2429: every text-mode write in the shipped generators pins newline."""
import ast
import glob
import os
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TEXT_MODES = {"w", "a", "x", "wt", "at", "w+", "a+"}


def unpinned(src):
    """Line numbers of text-mode open()/write_text() calls lacking newline=."""
    hits = []
    for n in ast.walk(ast.parse(src)):
        if not isinstance(n, ast.Call):
            continue
        kws = {k.arg for k in n.keywords}
        if kws & {"newline", None}:
            continue
        f = n.func
        if isinstance(f, ast.Attribute) and f.attr == "write_text":
            hits.append(n.lineno)
            continue
        is_open = (isinstance(f, ast.Name) and f.id == "open") or (
            isinstance(f, ast.Attribute) and f.attr == "open"
            and not (isinstance(f.value, ast.Name) and f.value.id in ("tarfile", "gzip", "zipfile", "webbrowser", "os")))
        if not is_open:
            continue
        mode = None
        if len(n.args) > 1 and isinstance(n.args[1], ast.Constant):
            mode = n.args[1].value
        for k in n.keywords:
            if k.arg == "mode" and isinstance(k.value, ast.Constant):
                mode = k.value.value
        if mode in TEXT_MODES:
            hits.append(n.lineno)
    return hits


def generator_files():
    out = glob.glob(os.path.join(ROOT, "tools", "*.py")) + glob.glob(os.path.join(ROOT, "usr", "lib", "mios", "*.py"))
    for p in glob.glob(os.path.join(ROOT, "usr", "libexec", "mios", "*")):
        if os.path.isfile(p):
            with open(p, "rb") as fh:
                head = fh.read(120)
            if p.endswith(".py") or (head.startswith(b"#!") and b"python" in head.split(b"\n")[0]):
                out.append(p)
    return [p for p in sorted(set(out)) if not os.path.basename(p).startswith(("test_", "test-"))]


class TextModeWrites(unittest.TestCase):
    def test_detector_flags_unpinned(self):
        self.assertEqual(unpinned('open("a", "w").write("x")'), [1])
        self.assertEqual(unpinned('open("a", mode="a", encoding="utf-8")'), [1])
        self.assertEqual(unpinned('p.write_text("x")'), [1])

    def test_detector_accepts_pinned_and_binary(self):
        self.assertEqual(unpinned('open("a", "w", newline="\\n")'), [])
        self.assertEqual(unpinned('open("a", "wb")'), [])
        self.assertEqual(unpinned('open("a")'), [])
        self.assertEqual(unpinned('tarfile.open(f, "w")'), [])
        self.assertEqual(unpinned('p.write_text("x", newline="\\n")'), [])

    def test_generators_pin_newline(self):
        bad = []
        for p in generator_files():
            try:
                with open(p, encoding="utf-8") as fh:
                    src = fh.read()
                lines = unpinned(src)
            except (SyntaxError, UnicodeDecodeError):
                continue
            bad += [f"{os.path.relpath(p, ROOT)}:{ln}" for ln in lines]
        self.assertEqual(bad, [], "text-mode writes without newline=")


if __name__ == "__main__":
    unittest.main()
