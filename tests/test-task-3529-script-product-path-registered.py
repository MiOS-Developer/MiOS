#!/usr/bin/env python3
# AI-hint: Task 3529 -- every script on a product path is in the shrink-only [scripts] register in mios.toml.
# AI-related: usr/share/mios/mios.toml
# AI-doc: AGENTS.md
"""Gate logic for the [scripts] register, plus negative cases. Stdlib only."""
import os
import re
import subprocess
import tomllib
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def load():
    with open(TOML, "rb") as f:
        return tomllib.load(f).get("scripts")


def registered(cfg):
    return [p for r in cfg["register"] for p in r["files"]]


def on_disk(cfg, extra=()):
    excl = re.compile(r"(^|/)(%s)(/|$)" % "|".join(map(re.escape, cfg["exclude_dirs"])))
    out = subprocess.run(["git", "-C", ROOT, "ls-files"], capture_output=True, text=True).stdout.split("\n")
    found = []
    for p in list(out) + list(extra):
        if not p or excl.search(p):
            continue
        root = next((r for r in cfg["product_roots"] if p.startswith(r + "/")), None)
        if not root:
            continue
        full = os.path.join(ROOT, p)
        if not os.path.isfile(full):
            continue
        ok = p.endswith(tuple(cfg["extensions"]))
        if not ok and root in cfg["shebang_roots"]:
            with open(full, "rb") as f:
                ok = bool(re.match(rb"#!.*(sh|python|pwsh)", f.readline(120)))
        if ok:
            found.append(p)
    return found


def check(cfg, files, ceiling=None, base_ceiling=None):
    """Return violation strings; empty list = gate passes."""
    reg = registered(cfg)
    ceiling = cfg["register_ceiling"] if ceiling is None else ceiling
    v = ["unregistered script on a product path: " + p for p in sorted(set(files) - set(reg))]
    v += ["registered script no longer exists (delete its line): " + p for p in sorted(set(reg) - set(files))]
    v += ["duplicate register entry: " + p for p in sorted({p for p in reg if reg.count(p) > 1})]
    bad = [r["module"] for r in cfg["register"] if r["class"] not in cfg["classes"]]
    v += ["unknown class in module " + m for m in bad]
    if ceiling != len(reg):
        v.append("register_ceiling %d != register count %d" % (ceiling, len(reg)))
    if base_ceiling is not None and ceiling > base_ceiling:
        v.append("register_ceiling %d > %d: the register may only shrink" % (ceiling, base_ceiling))
    return v


class ScriptRegister(unittest.TestCase):
    def setUp(self):
        self.cfg = load()
        self.assertIsNotNone(self.cfg, "[scripts] register missing from mios.toml")

    def test_tree_is_fully_registered(self):
        self.assertEqual(check(self.cfg, on_disk(self.cfg)), [])

    def test_every_entry_has_class_and_module(self):
        for r in self.cfg["register"]:
            self.assertTrue(r["module"])
            self.assertIn(r["class"], ("thin-shim", "ai-plane-binding"))

    def test_unregistered_probe_fails_naming_it(self):
        v = check(self.cfg, on_disk(self.cfg) + ["usr/libexec/mios/probe.sh"])
        self.assertTrue(any(re.search(r"unregistered.*probe\.sh", x) for x in v), v)

    def test_raised_ceiling_fails(self):
        files = on_disk(self.cfg)
        n = self.cfg["register_ceiling"]
        v = check(self.cfg, files, ceiling=n + 5, base_ceiling=n)
        self.assertTrue(any("may only shrink" in x for x in v), v)

    def test_stale_entry_fails(self):
        files = on_disk(self.cfg)[1:]
        self.assertTrue(any("no longer exists" in x for x in check(self.cfg, files)))


if __name__ == "__main__":
    unittest.main()
