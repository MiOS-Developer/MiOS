#!/usr/bin/env python3
# AI-hint: Task 1913 -- the unscoped [templates.*] matches are anchored to MiOS-owned dirs and a shared [template_exclude] drops vendored/generated paths.
# AI-related: usr/share/mios/mios.toml, usr/libexec/mios/check-template-conformance
import importlib.machinery
import importlib.util
import os
import re
import sys
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
os.environ["MIOS_THEME_ROOT"] = ROOT
CFG = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
T = CFG["templates"]


def load_checker():
    path = os.path.join(ROOT, "usr/libexec/mios/check-template-conformance")
    loader = importlib.machinery.SourceFileLoader("check_template_conformance", path)
    spec = importlib.util.spec_from_loader("check_template_conformance", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def claimed(path):
    return sorted(n for n, c in T.items() if isinstance(c, dict) and c.get("match")
                  and n != "placeholders" and re.search(c["match"], path))


class ScopedMatches(unittest.TestCase):
    def test_owned_paths_still_claimed(self):
        for p, t in [("usr/share/mios/schema/x.json", "json-schema"), ("tools/a/b.ts", "typescript"),
                     ("tools/Install.ps1", "powershell"), ("Get-Thing.ps1", "powershell"),
                     ("usr/share/mios/mios.toml", "toml-config"), ("mios.toml", "toml-config")]:
            self.assertIn(t, claimed(p), p)

    def test_foreign_paths_not_claimed(self):
        for p, t in [("package.json", "json-schema"), (".devloop/config.json", "json-schema"),
                     (".devcontainer/devcontainer.json", "json-schema"),
                     (".agents/plugins/x/plugin.json", "json-schema"),
                     ("docs/web/tsconfig.json", "json-schema"), ("web/app/main.ts", "typescript"),
                     (".codex/agents/x.toml", "toml-config"), ("docs/x/a.ps1", "powershell")]:
            self.assertNotIn(t, claimed(p), p)


class SharedExclude(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = load_checker()
        cls.globs = cls.mod.exclude_globs(CFG)

    def test_declared_list(self):
        for g in ("target/", "dist/", "node_modules/", "web_dist/", "__pycache__/", ".git/", "vendor/"):
            self.assertIn(g, self.globs)

    def test_vendored_and_generated_excluded(self):
        for p in ("usr/share/mios/x/node_modules/a/package.json", "tools/native/target/debug/a.json",
                  "tools/web/dist/app.ts", "src/vendor/lib/x.toml", "usr/lib/__pycache__/a.json"):
            self.assertTrue(self.mod.is_excluded(p, self.globs), p)

    def test_owned_not_excluded(self):
        for p in ("usr/share/mios/x.json", "tools/native/mios-gen/src/a.toml",
                  "tools/targets/a.json", "tools/vendorish/a.json", "dist"):
            self.assertFalse(self.mod.is_excluded(p, self.globs), p)

    def test_malformed_exclude_rejected(self):
        for bad in ({"template_exclude": {"globs": "target/"}}, {"template_exclude": {"globs": [""]}},
                    {"template_exclude": {"globs": [3]}}):
            with self.assertRaises(ValueError):
                self.mod.exclude_globs(bad)
        self.assertEqual(self.mod.exclude_globs({}), [])


if __name__ == "__main__":
    unittest.main()
