#!/usr/bin/env python3
# AI-hint: Two-sided control for the usr/libexec/mios fold (task_1008): the verbs listed in MOVED live in a subdirectory, nothing still names their old path, the grandfathered-conformance list follows them, and the max_libexec_verbs ceiling matches what is on disk.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/templates/conformance-grandfathered.list, src/mios-rs/mios-gate/src/port/legibility.rs
"""Run as: python3 tests/test-task-1008-fold-usr-libexec-mios.py"""
import os
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIBEXEC = "usr/libexec/mios"
TEST_BASENAME = re.compile(r"^test[-_]")

MOVED = {
    "mios-lsfs": "storage",
    "mios-mdev-define-gen": "virt",
    "mios-shutdown": "boot",
    "mios-rechunk": "build",
    "mios-enroll-secure-boot": "sec",
    "mios-flatpak-beta-migrate": "app",
    "mios-mcp-enable-tier0.sh": "mcp",
}
# Generated projections are regenerated from the tree, never hand-edited.
GENERATED = ("usr/share/mios/ai/v1/", "usr/share/mios/names.generated.txt",
             "usr/share/mios/reference/manual-corpus.tsv", "tasks.jsonl", "ROADMAP.md")


def is_verb(path):
    """A file, or a link into miosd: that link has no program behind it in a source checkout."""
    return os.path.isfile(path) or (os.path.islink(path) and os.path.basename(os.readlink(path)) == "miosd")


def top_level_verbs(root):
    """Same rule as max_libexec_verbs in mios-gate legibility-ratchet, read from the working tree."""
    d = os.path.join(root, LIBEXEC)
    return sorted(n for n in os.listdir(d)
                  if is_verb(os.path.join(d, n)) and not TEST_BASENAME.match(n)
                  and not n.endswith((".pyc",)))


def built_miosds():
    """The binaries tools/lib/miosd.sh looks through that exist."""
    target = os.path.join(ROOT, "src/mios-rs/target")
    native = os.environ.get("MIOS_NATIVE_BIN_DIR")
    paths = [os.environ.get("MIOS_MIOSD_BIN"), native and os.path.join(native, "miosd"), "/usr/bin/miosd"]
    paths += [os.path.join(target, d, "miosd") for d in (
        "release", "x86_64-unknown-linux-musl/release", "aarch64-unknown-linux-musl/release", "debug")]
    return [p for p in paths if p and os.path.isfile(p) and os.access(p, os.X_OK)]


def ceiling(root):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), encoding="utf-8") as f:
        m = re.search(r"^max_libexec_verbs\s*=\s*(\d+)", f.read(), re.M)
    return int(m.group(1)) if m else None


def ratchet_ok(count, limit):
    return limit is not None and count <= limit


class FoldTest(unittest.TestCase):
    def test_moved_verbs_are_in_subdirs(self):
        for name, sub in MOVED.items():
            new = os.path.join(ROOT, LIBEXEC, sub, name)
            self.assertTrue(is_verb(new), new)
            self.assertFalse(os.path.lexists(os.path.join(ROOT, LIBEXEC, name)), name)
            if os.path.islink(new):
                target = os.path.normpath(os.path.join(os.path.dirname(new), os.readlink(new)))
                self.assertEqual(target, os.path.join(ROOT, "usr/bin/miosd"), name)
            else:
                self.assertTrue(os.access(new, os.X_OK), "exec bit lost: " + name)

    def test_moved_links_start_a_tool_miosd_has(self):
        linked = [n for n, sub in MOVED.items() if os.path.islink(os.path.join(ROOT, LIBEXEC, sub, n))]
        for name in linked:
            r = subprocess.run(["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), name, "--help"],
                               capture_output=True, text=True, stdin=subprocess.DEVNULL, timeout=30)
            # 127 also means that a built miosd does not list the tool, which is the fault looked for here.
            if r.returncode == 127 and not built_miosds():
                self.skipTest(r.stderr.strip())
            self.assertEqual(r.returncode, 0, name + ": " + r.stderr)

    def test_rechunk_sibling_test_moved_with_it(self):
        self.assertTrue(os.path.isfile(os.path.join(ROOT, LIBEXEC, "build", "test_mios_rechunk.py")))
        self.assertFalse(os.path.exists(os.path.join(ROOT, LIBEXEC, "test_mios_rechunk.py")))

    def test_ratchet_matches_disk(self):
        n, lim = len(top_level_verbs(ROOT)), ceiling(ROOT)
        self.assertTrue(ratchet_ok(n, lim), "%d top-level verbs vs ceiling %s" % (n, lim))
        self.assertLessEqual(lim, n + 5, "ceiling not lowered with the move")
        self.assertLessEqual(lim, 338)

    def test_no_reference_to_old_paths(self):
        out = subprocess.run(["git", "grep", "-n", "-E",
                              r"libexec/mios/(%s)\b" % "|".join(re.escape(n) for n in MOVED)],
                             cwd=ROOT, capture_output=True, text=True).stdout
        bad = [l for l in out.splitlines()
               if not l.startswith(GENERATED) and "/doc/" not in l and ".devloop" not in l
               and not l.startswith("tests/test-task-1008")]
        self.assertEqual(bad, [], "stale references:\n" + "\n".join(bad))

    def test_grandfathered_list_points_at_existing_files(self):
        with open(os.path.join(ROOT, "usr/share/mios/templates/conformance-grandfathered.list"), encoding="utf-8") as f:
            paths = [l.strip() for l in f if l.strip().startswith(LIBEXEC)]
        ours = [p for p in paths if os.path.basename(p) in MOVED]
        self.assertEqual(len(ours), 3)  # the moved verbs that were grandfathered (mios-living-wallpaper was then folded away, task_2268)
        missing = [p for p in ours if not os.path.exists(os.path.join(ROOT, p))]
        self.assertEqual(missing, [])

    # ---- negative cases --------------------------------------------------
    def test_negative_ceiling_below_count_fails(self):
        self.assertFalse(ratchet_ok(339, 338))
        self.assertFalse(ratchet_ok(1, None))

    def test_negative_counter_sees_a_new_top_level_verb(self):
        with tempfile.TemporaryDirectory(prefix="mios-1008-") as t:
            d = os.path.join(t, LIBEXEC)
            os.makedirs(os.path.join(d, "sec"))
            for n in ("mios-a", "test_mios_a.py"):
                open(os.path.join(d, n), "w").close()
            open(os.path.join(d, "sec", "mios-b"), "w").close()
            self.assertEqual(top_level_verbs(t), ["mios-a"])
            open(os.path.join(d, "mios-new"), "w").close()
            self.assertEqual(len(top_level_verbs(t)), 2)
            os.symlink("../../bin/miosd", os.path.join(d, "mios-ported"))
            os.symlink("../../bin/absent", os.path.join(d, "mios-dangling"))
            self.assertEqual(top_level_verbs(t), ["mios-a", "mios-new", "mios-ported"])


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0]])
