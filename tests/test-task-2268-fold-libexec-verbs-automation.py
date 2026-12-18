#!/usr/bin/env python3
# AI-hint: Task 2268 -- two pure-wrapper libexec verbs folded into their real hosts; no dangling reference, no capability lost.
# AI-related: usr/libexec/mios/virt/mios_microvm.py, tools/native/mios-wallpaperd, usr/share/mios/mios.toml [legibility]
import os, re, subprocess, tempfile, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
FOLDED = ("usr/libexec/mios/mios-living-wallpaper", "usr/libexec/mios/mios-microvm")
HOST = "usr/libexec/mios/virt/mios_microvm.py"
PROJECTIONS = ("usr/share/doc/mios/reference/tool-index.md", "usr/share/mios/reference/manual-corpus.tsv",
               "usr/share/mios/templates/conformance-grandfathered.list", "tests/test-microvm-squashfs-nbd.py",
               HOST)


def tracked(prefix):
    out = subprocess.run(["git", "-C", ROOT, "ls-files", prefix], capture_output=True, text=True, check=True).stdout
    return [p for p in out.split("\n") if p and os.path.exists(os.path.join(ROOT, p))]


class FoldTests(unittest.TestCase):
    def test_wrappers_are_gone(self):
        for f in FOLDED:
            self.assertFalse(os.path.exists(os.path.join(ROOT, f)), f)

    def test_no_projection_names_a_folded_path(self):
        for p in PROJECTIONS:
            text = open(os.path.join(ROOT, p), encoding="utf-8").read()
            for f in FOLDED:
                self.assertIsNone(re.search(re.escape(f) + r"(?![\w.-])", text), f"{p} still names {f}")

    def test_microvm_host_still_serves_the_verb(self):
        host = os.path.join(ROOT, HOST)
        self.assertTrue(os.access(host, os.X_OK))
        with tempfile.TemporaryDirectory() as td:  # scratch only; never the real root
            r = subprocess.run([host, "--help"], capture_output=True, text=True, cwd=td, timeout=60)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("export-nbd", r.stdout)

    def test_wallpaper_host_source_remains(self):
        self.assertTrue(os.path.isdir(os.path.join(ROOT, "tools/native/mios-wallpaperd")))

    def test_verb_count_within_ceiling(self):
        verbs = [p for p in tracked("usr/libexec/mios") if p.count("/") == 3
                 and not os.path.basename(p).startswith("test") and "/test_" not in p]
        toml = open(os.path.join(ROOT, "usr/share/mios/mios.toml"), encoding="utf-8").read()
        cap = int(re.search(r"^max_libexec_verbs\s*=\s*(\d+)", toml, re.M).group(1))
        head = int(re.search(r"^ratchet_headroom_files\s*=\s*(\d+)", toml, re.M).group(1))
        self.assertLessEqual(len(verbs), cap + head)

    def test_negative_dangling_detector_works(self):
        # the reference check must actually fire on a planted dangling name
        self.assertIsNotNone(re.search(re.escape(FOLDED[1]) + r"(?![\w.-])", "see usr/libexec/mios/mios-microvm now"))
        self.assertIsNone(re.search(re.escape(FOLDED[1]) + r"(?![\w.-])", "see usr/libexec/mios/mios-microvm-snap"))


if __name__ == "__main__":
    unittest.main()
