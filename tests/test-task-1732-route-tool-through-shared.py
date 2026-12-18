#!/usr/bin/env python3
"""Task 1732: no local `import tomli` fallback outside the shared mios.toml resolver."""
import os, re, sys, tempfile, unittest, tomllib

ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
PAT = re.compile(rb"^\s*import tomli\b", re.M)


def cfg(root=ROOT):
    with open(os.path.join(root, "usr/share/mios/mios.toml"), "rb") as fh:
        return tomllib.load(fh)["drift"]["tomli_fallback"]


def offenders(root, c):
    out = set()
    for r in c["scan_roots"]:
        for d, dn, fn in os.walk(os.path.join(root, r)):
            dn[:] = [x for x in dn if x not in ("__pycache__", "native", ".git")]
            for f in fn:
                if f.endswith((".pyc", ".json")):
                    continue
                p = os.path.join(d, f)
                try:
                    if PAT.search(open(p, "rb").read()):
                        out.add(os.path.relpath(p, root))
                except OSError:
                    pass
    return out - set(c["shared"])


class T(unittest.TestCase):
    def test_ssot_declares_gate(self):
        c = cfg()
        self.assertEqual(c["shared"], ["usr/lib/mios/mios_toml.py"])

    def test_no_new_fallback(self):
        c = cfg()
        self.assertEqual(sorted(offenders(ROOT, c) - set(c["grandfathered"])), [])

    def test_backlog_only_shrinks(self):
        c = cfg()
        self.assertEqual(sorted(set(c["grandfathered"]) - offenders(ROOT, c)), [],
                         "fixed file still listed: drop it from grandfathered")

    def test_seed_db_config_routed(self):
        src = open(os.path.join(ROOT, "usr/libexec/mios/seed-db-config.py")).read()
        self.assertNotIn("import tomli", src)
        self.assertIn("mios_toml.load_strict", src)

    def test_negative_reintroduced_fallback_detected(self):
        c = cfg()
        with tempfile.TemporaryDirectory() as t:
            os.makedirs(os.path.join(t, "tools"))
            open(os.path.join(t, "tools/new.py"), "w").write("try:\n    import tomllib\nexcept ImportError:\n    import tomli as tomllib\n")
            open(os.path.join(t, "tools/ok.py"), "w").write("import mios_toml\n")
            self.assertEqual(offenders(t, c) - set(c["grandfathered"]), {"tools/new.py"})


if __name__ == "__main__":
    unittest.main()
