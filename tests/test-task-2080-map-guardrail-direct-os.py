#!/usr/bin/env python3
"""Task 2080: direct os.environ reads of retire-candidate MIOS_* aliases are mapped and guarded."""
import os, re, sys, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
READ = re.compile(r"""os\.environ(?:\.get\(|\[)\s*['"](MIOS_\w+)['"]|os\.getenv\(\s*['"](MIOS_\w+)['"]""")


def derive_aliases(path):
    out = {}
    for line in open(path, encoding="utf-8"):
        if line.startswith("#") or not line.strip():
            continue
        p = line.rstrip("\n").split("\t")
        if len(p) >= 3 and p[2] == "derive":
            out[p[1]] = p[0]
    return out


def consumer_map(root, roots, aliases):
    """alias -> sorted files that read it raw from Python."""
    hits = {}
    for r in roots:
        for dp, _, fs in os.walk(os.path.join(root, r)):
            for f in fs:
                p = os.path.join(dp, f)
                try:
                    t = open(p, encoding="utf-8", errors="ignore").read()
                except OSError:
                    continue
                if not (f.endswith(".py") or ("python" in t.split("\n", 1)[0] and t.startswith("#!"))):
                    continue
                for m in READ.finditer(t):
                    n = m.group(1) or m.group(2)
                    if n in aliases:
                        hits.setdefault(n, set()).add(os.path.relpath(p, root))
    return {k: sorted(v) for k, v in hits.items()}


def guard_problems(found, blocked, aliases):
    probs = [f"unguarded raw read of alias {a} (canonical {aliases[a]})" for a in sorted(found) if a not in blocked]
    probs += [f"blocked alias {a} no longer read raw or not a derive alias: drop it" for a in sorted(blocked) if a not in found]
    return probs


class AliasGuard(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as fh:
            cls.cfg = tomllib.load(fh).get("env_alias_guard")
        cls.aliases = derive_aliases(os.path.join(ROOT, "usr/share/mios/reference/value-aliases.tsv"))

    def test_section_declared(self):
        self.assertIsNotNone(self.cfg, "[env_alias_guard] missing from mios.toml")
        self.assertTrue(self.cfg["scan_roots"])

    def test_tree_matches_blocked_list(self):
        self.assertIsNotNone(self.cfg)
        found = consumer_map(ROOT, self.cfg["scan_roots"], self.aliases)
        self.assertEqual(guard_problems(found, set(self.cfg["blocked_aliases"]), self.aliases), [])

    def test_blocked_have_canonical(self):
        self.assertIsNotNone(self.cfg)
        for a in self.cfg["blocked_aliases"]:
            self.assertIn(a, self.aliases)

    def test_negative_new_raw_read_flagged(self):
        import tempfile
        with tempfile.TemporaryDirectory() as d:
            os.makedirs(os.path.join(d, "usr/lib/mios"))
            with open(os.path.join(d, "usr/lib/mios/x.py"), "w") as fh:
                fh.write("import os\nv = os.environ['MIOS_PG_USER']\nw = os.environ.get('MIOS_PGVECTOR_USER')\n")
            found = consumer_map(d, ["usr/lib/mios"], self.aliases)
        self.assertEqual(list(found), ["MIOS_PG_USER"])  # canonical name is not an alias
        self.assertEqual(len(guard_problems(found, set(), self.aliases)), 1)

    def test_negative_stale_block_flagged(self):
        self.assertEqual(len(guard_problems({}, {"MIOS_PG_USER"}, self.aliases)), 1)


if __name__ == "__main__":
    unittest.main()
