#!/usr/bin/env python3
"""task_276: fail on near-duplicate Markdown pairs between docs/design and usr/share/doc/mios.

Overlap = shared distinct non-blank lines / distinct non-blank lines of the smaller file,
after normalising the product name. THRESHOLD is the stated limit. ALLOWLIST may only
shrink: an entry that is no longer a near-duplicate must be removed (the test fails).
Hook for automation/98-drift-checks.sh:
    python3 "$ROOT/tests/test-task-276-doc-near-duplicates.py" \\
        || bad+="    near-duplicate docs (tests/test-task-276-doc-near-duplicates.py)"$'\\n'
"""
import re
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
THRESHOLD = 0.60
MIN_LINES = 8
# (docs/design file, shipped file) pairs known to be duplicated and not yet fixed.
ALLOWLIST = set()


def norm_lines(path):
    out = set()
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        s = re.sub(r"MiOS-(?:Metal|MINI)", "MiOS-X", raw.strip(), flags=re.I)
        s = re.sub(r"\s+", " ", s)
        if len(s) > 3:
            out.add(s)
    return out


def overlap(a, b):
    if min(len(a), len(b)) < MIN_LINES:
        return 0.0
    return len(a & b) / min(len(a), len(b))


def find_pairs(root=ROOT, threshold=THRESHOLD):
    design = sorted((root / "docs/design").glob("*.md"))
    shipped = sorted((root / "usr/share/doc/mios").rglob("*.md"))
    cache = {}
    get = lambda p: cache.setdefault(p, norm_lines(p))
    found = []
    for d in design:
        for s in shipped:
            r = overlap(get(d), get(s))
            if r >= threshold:
                found.append((str(d.relative_to(root)), str(s.relative_to(root)), r))
    return found


class NearDuplicates(unittest.TestCase):
    def test_no_unlisted_pairs(self):
        bad = [p for p in find_pairs() if p[:2] not in ALLOWLIST]
        self.assertEqual(bad, [], "near-duplicate doc pairs: %s" % bad)

    def test_allowlist_only_shrinks(self):
        live = {p[:2] for p in find_pairs()}
        self.assertEqual(sorted(ALLOWLIST - live), [], "stale allowlist entries; remove them")

    def test_metal_pair_is_pointer(self):
        d = ROOT / "docs/design/doc-mios-metal.md"
        self.assertLess(len(d.read_text().splitlines()), 20)
        self.assertIn("usr/share/doc/mios/concepts/mios-metal-architecture.md", d.read_text())

    def test_negative_detector_catches_copy(self):
        import tempfile
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            (t / "docs/design").mkdir(parents=True)
            (t / "usr/share/doc/mios").mkdir(parents=True)
            body = "\n".join("line number %d of the doc" % i for i in range(40))
            (t / "docs/design/a.md").write_text(body)
            (t / "usr/share/doc/mios/a.md").write_text(body.replace("line", "Line", 3))
            (t / "usr/share/doc/mios/b.md").write_text("\n".join("other %d text" % i for i in range(40)))
            got = find_pairs(t)
            self.assertEqual([(g[0], g[1]) for g in got], [("docs/design/a.md", "usr/share/doc/mios/a.md")])

    def test_negative_tiny_files_ignored(self):
        self.assertEqual(overlap({"a b c d"}, {"a b c d"}), 0.0)


if __name__ == "__main__":
    if "--list" in sys.argv:
        for a, b, r in find_pairs():
            print("%.2f %s %s" % (r, a, b))
        sys.exit(0)
    unittest.main()
