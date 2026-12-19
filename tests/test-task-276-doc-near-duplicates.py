#!/usr/bin/env python3
"""task_276: fail on near-duplicate Markdown pairs between design and shipped documents.

Every limit and path comes from [docs.near_duplicates] in usr/share/mios/mios.toml.
Overlap = shared distinct non-blank lines / distinct non-blank lines of the smaller file,
after normalising the product name. `allow` may only shrink: an entry that is no longer a
near-duplicate must be removed (the test fails).
Run by check_doc_near_duplicates in automation/98-drift-checks.sh as
    python3 tests/test-task-276-doc-near-duplicates.py --check --root "$ROOT"
which prints one line per unlisted pair and exits 1 if there is any.
"""
import re
import sys
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SSOT = "usr/share/mios/mios.toml"


def load_cfg(root=ROOT):
    """[docs.near_duplicates], complete or an error: a missing key is never a default."""
    with open(root / SSOT, "rb") as f:
        cfg = tomllib.load(f).get("docs", {}).get("near_duplicates")
    if not isinstance(cfg, dict):
        raise SystemExit("[docs.near_duplicates] is missing from %s" % SSOT)
    for key, kind in (("threshold_percent", int), ("min_lines", int),
                      ("sources", list), ("canonical", list), ("allow", list)):
        if not isinstance(cfg.get(key), kind) or (kind is list and key != "allow" and not cfg[key]):
            raise SystemExit("[docs.near_duplicates].%s is missing or not a %s" % (key, kind.__name__))
    if not 0 < cfg["threshold_percent"] <= 100:
        raise SystemExit("[docs.near_duplicates].threshold_percent must be 1..100")
    return cfg


def allowed(cfg):
    return {tuple(e.split("|", 1)) for e in cfg["allow"]}


def norm_lines(path):
    out = set()
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        s = re.sub(r"MiOS-(?:Metal|MINI)", "MiOS-X", raw.strip(), flags=re.I)
        s = re.sub(r"\s+", " ", s)
        if len(s) > 3:
            out.add(s)
    return out


def overlap(a, b, min_lines):
    if min(len(a), len(b)) < min_lines:
        return 0.0
    return len(a & b) / min(len(a), len(b))


def _files(root, globs):
    return sorted({p for g in globs for p in root.glob(g) if p.is_file()})


def instance(glob, name):
    """A concrete relative path the glob matches: `**` becomes one directory, `*` becomes name."""
    return "/".join("sub" if part == "**" else part.replace("*", name) for part in glob.split("/"))


def plant_plan(root, cfg, name):
    """(path to plant under sources, canonical file to copy there), both taken from the SSOT globs."""
    for s in _files(root, cfg["canonical"]):
        if len(norm_lines(s)) >= cfg["min_lines"]:
            return instance(cfg["sources"][0], name), str(s.relative_to(root))
    raise SystemExit("[docs.near_duplicates].canonical matches no file with min_lines distinct lines")


def find_pairs(root, cfg):
    sources, canonical = _files(root, cfg["sources"]), _files(root, cfg["canonical"])
    cache = {}

    def get(p):
        # Read each file once: setdefault(p, norm_lines(p)) re-read it for every pair.
        if p not in cache:
            cache[p] = norm_lines(p)
        return cache[p]

    found = []
    for d in sources:
        for s in canonical:
            if d == s:
                continue
            r = overlap(get(d), get(s), cfg["min_lines"])
            if r * 100 >= cfg["threshold_percent"]:
                found.append((str(d.relative_to(root)), str(s.relative_to(root)), r))
    return found


class NearDuplicates(unittest.TestCase):
    def setUp(self):
        self.cfg = load_cfg()

    def test_no_unlisted_pairs(self):
        bad = [p for p in find_pairs(ROOT, self.cfg) if p[:2] not in allowed(self.cfg)]
        self.assertEqual(bad, [], "near-duplicate doc pairs: %s" % bad)

    def test_allowlist_only_shrinks(self):
        live = {p[:2] for p in find_pairs(ROOT, self.cfg)}
        self.assertEqual(sorted(allowed(self.cfg) - live), [], "stale allow entries; remove them")

    def test_globs_match_files(self):
        # An empty side compares nothing and would pass for ever.
        self.assertTrue(_files(ROOT, self.cfg["sources"]), "sources matches no file")
        self.assertTrue(_files(ROOT, self.cfg["canonical"]), "canonical matches no file")

    def test_metal_pair_is_pointer(self):
        d = ROOT / "docs/design/doc-mios-metal.md"
        self.assertLess(len(d.read_text().splitlines()), 20)
        self.assertIn("usr/share/doc/mios/concepts/mios-metal-architecture.md", d.read_text())

    def test_negative_detector_catches_copy(self):
        import tempfile
        cfg = self.cfg
        src = instance(cfg["sources"][0], "a")
        twin, other = instance(cfg["canonical"][0], "a"), instance(cfg["canonical"][0], "b")
        self.assertEqual(len({src, twin, other}), 3, "sources and canonical globs name the same file")
        n = cfg["min_lines"] + 32
        body = "\n".join("line number %d of the doc" % i for i in range(n))
        with tempfile.TemporaryDirectory() as t:
            t = Path(t)
            for rel, text in ((src, body), (twin, body.replace("line", "Line", 3)),
                              (other, "\n".join("other %d text" % i for i in range(n)))):
                (t / rel).parent.mkdir(parents=True, exist_ok=True)
                (t / rel).write_text(text)
            got = find_pairs(t, cfg)
            self.assertEqual([(g[0], g[1]) for g in got], [(src, twin)])

    def test_negative_tiny_files_ignored(self):
        self.assertEqual(overlap({"a b c d"}, {"a b c d"}, self.cfg["min_lines"]), 0.0)


if __name__ == "__main__":
    if "--plant-plan" in sys.argv:
        # For tests/drift-gate-negatives.sh: where to plant a copy, and what to copy.
        root = Path(sys.argv[sys.argv.index("--root") + 1]).resolve() if "--root" in sys.argv else ROOT
        print("\n".join(plant_plan(root, load_cfg(root), sys.argv[sys.argv.index("--plant-plan") + 1])))
        sys.exit(0)
    if "--check" in sys.argv or "--list" in sys.argv:
        root = Path(sys.argv[sys.argv.index("--root") + 1]).resolve() if "--root" in sys.argv else ROOT
        cfg = load_cfg(root)
        pairs = find_pairs(root, cfg)
        if "--list" in sys.argv:
            for a, b, r in pairs:
                print("%.2f %s %s" % (r, a, b))
            sys.exit(0)
        for key in ("sources", "canonical"):
            if not _files(root, cfg[key]):
                print("[docs.near_duplicates].%s matches no file under %s; nothing was compared" % (key, root))
                sys.exit(2)
        bad = [p for p in pairs if p[:2] not in allowed(cfg)]
        for a, b, r in bad:
            print("near-duplicate docs (%.0f%% of the smaller file's lines are shared, limit %d%%): %s and %s"
                  " -- keep one canonical copy and reduce the other to a pointer"
                  % (r * 100, cfg["threshold_percent"], a, b))
        stale = sorted(allowed(cfg) - {p[:2] for p in pairs})
        for e in stale:
            print("[docs.near_duplicates].allow entry %s is no longer a near-duplicate; remove it" % "|".join(e))
        sys.exit(1 if bad or stale else 0)
    unittest.main()
