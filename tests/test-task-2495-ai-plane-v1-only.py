#!/usr/bin/env python3
"""task_2495: no unclassified retired-backend token in live paths (usr/lib/mios, usr/libexec/mios)."""
import re, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIVE = ("usr/lib/mios", "usr/libexec/mios")
CLASSES = {"enforcement", "cleanup", "upstream-compat", "history"}


def load():
    docs = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())["docs"]
    return docs["retired_backend_tokens"], docs["retired_backend_sites"]


def hits(tokens, sites_dir=LIVE, root=ROOT):
    rx = re.compile("|".join(map(re.escape, tokens)), re.I)
    found = set()
    for d in sites_dir:
        for f in (root / d).rglob("*"):
            if f.is_file() and not f.is_symlink():
                try:
                    if rx.search(f.read_text(errors="strict")):
                        found.add(f.relative_to(root).as_posix())
                except (UnicodeDecodeError, OSError):
                    pass
    return found


def audit(tokens, sites, found):
    errs = [f"unclassified live reference: {p}" for p in sorted(found - set(sites))]
    errs += [f"stale register entry (no token): {p}" for p in sorted(set(sites) - found)]
    errs += [f"bad class {c!r}: {p}" for p, c in sites.items() if c not in CLASSES]
    return errs


class RetiredBackends(unittest.TestCase):
    def test_ssot_declares_register(self):
        tokens, sites = load()
        self.assertIn("ollama", tokens)
        self.assertTrue(sites)

    def test_live_paths_clean(self):
        tokens, sites = load()
        self.assertEqual(audit(tokens, sites, hits(tokens)), [])

    def test_new_live_reference_flagged(self):
        tokens, sites = load()
        found = hits(tokens) | {"usr/libexec/mios/mios-new-thing"}
        self.assertEqual(audit(tokens, sites, found),
                         ["unclassified live reference: usr/libexec/mios/mios-new-thing"])

    def test_stale_and_bad_class_flagged(self):
        tokens, sites = load()
        e = audit(tokens, {**sites, "usr/libexec/mios/gone": "history", "x": "bogus"}, hits(tokens))
        self.assertTrue(any("stale" in m and "gone" in m for m in e))
        self.assertTrue(any("bad class" in m for m in e))


if __name__ == "__main__":
    unittest.main()
