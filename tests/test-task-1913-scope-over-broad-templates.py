#!/usr/bin/env python3
# AI-hint: Task 1913 -- the unscoped [templates.*] matches are anchored to MiOS-owned dirs and a shared [template_exclude] drops vendored/generated paths.
# AI-related: usr/share/mios/mios.toml, tools/lib/miosd.sh, src/mios-rs/mios-runtime/src/port/check_template_conformance.rs
import os
import re
import subprocess
import tempfile
import tomllib
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
CFG = tomllib.load(open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb"))
T = CFG["templates"]


def conform(exclude, files):
    """Run check-template-conformance over a scratch tree whose one template claims every .toml in src/."""
    with tempfile.TemporaryDirectory(prefix="mios-scope-") as root:
        config = "[templates.any]\nmatch = '^src/.*[.]toml$'\n[template_exclude]\n" + exclude + "\n"
        for rel, text in {"usr/share/mios/mios.toml": config, **files}.items():
            path = os.path.join(root, rel)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w", encoding="utf-8") as f:
                f.write(text)
        absent = os.path.join(root, "absent.toml")
        env = dict(os.environ, MIOS_THEME_ROOT=root, MIOS_TOML_ROOT=root, MIOS_CONFORM_BIN=absent,
                   MIOS_VENDOR_TOML=os.path.join(root, "usr/share/mios/mios.toml"),
                   MIOS_HOST_TOML=absent, MIOS_USER_TOML=absent, GIT_CEILING_DIRECTORIES=os.path.dirname(root))
        r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), "check-template-conformance", "--root", root],
                           env=env, capture_output=True, text=True)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())
    return r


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
    def test_declared_list(self):
        for g in ("target/", "dist/", "node_modules/", "web_dist/", "__pycache__/", ".git/", "vendor/"):
            self.assertIn(g, CFG["template_exclude"]["globs"])

    def test_excluded_directory_is_not_checked_but_a_longer_name_is(self):
        r = conform("globs = %r" % CFG["template_exclude"]["globs"],
                    {"src/vendor/lib/x.toml": "a = 1\n", "src/vendorish/lib/x.toml": "a = 1\n"})
        self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
        self.assertIn("unconforming=1 ", r.stdout)
        self.assertIn("src/vendorish/lib/x.toml: Missing AI-hint header", r.stderr)

    def test_malformed_exclude_rejected(self):
        good = {"src/a.toml": "# AI-hint: sample\na = 1\n"}
        for bad in ('globs = "target/"', 'globs = [""]', "globs = [3]"):
            r = conform(bad, good)
            self.assertEqual(r.returncode, 1, bad + r.stdout + r.stderr)
            self.assertIn("[template_exclude].globs must be a list of non-empty strings", r.stderr)
        r = conform("", good)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
