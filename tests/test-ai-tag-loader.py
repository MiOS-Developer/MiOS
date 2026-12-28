#!/usr/bin/env python3
# AI-hint: Asserts mios_comments.load_ai_tag loads usr/libexec/mios/mios-ai-tag on an interpreter without the removed importlib load_module() API (Python 3.15+), which the image build's docs index stage depends on.
# AI-related: usr/lib/mios/mios_comments.py, usr/libexec/mios/mios-ai-tag, usr/libexec/mios/mios-manual
# AI-doc: usr/share/doc/mios/manual/tests.md
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Runs in a child so stripping the API cannot leak into this process.
PROBE = r"""
import importlib.machinery, sys
for cls in importlib.machinery.SourceFileLoader.__mro__:
    if "load_module" in vars(cls):
        try:
            delattr(cls, "load_module")
        except (AttributeError, TypeError):
            pass
assert not hasattr(importlib.machinery.SourceFileLoader, "load_module"), "could not simulate 3.15"
sys.path.insert(0, sys.argv[1] + "/usr/lib/mios")
import mios_comments
mod = mios_comments.load_ai_tag(sys.argv[1])
print("loaded" if mod is not None and hasattr(mod, "main") else "none")
"""


class AiTagLoader(unittest.TestCase):
    def test_loads_without_load_module(self):
        out = subprocess.run([sys.executable, "-c", PROBE, str(ROOT)],
                             capture_output=True, text=True, check=True)
        self.assertEqual(out.stdout.strip(), "loaded", out.stderr)

    def test_loads_on_this_interpreter(self):
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        import mios_comments
        self.assertIsNotNone(mios_comments.load_ai_tag(str(ROOT)))




class SidecarRegistryCache(unittest.TestCase):
    def test_sidecar_registry_caches_and_invalidates(self):
        import tempfile, tomllib
        from unittest import mock
        sys.path.insert(0, str(ROOT / "usr/lib/mios"))
        from mios_tools import ai_tag
        with tempfile.TemporaryDirectory() as td:
            toml = Path(td) / "usr/share/mios/mios.toml"
            toml.parent.mkdir(parents=True)
            toml.write_text('[aihints.a]\npath = "bin/a"\nhint = "first"\n', encoding="utf-8")
            ai_tag._ssot()
            ai_tag._SIDECAR_CACHE.clear()
            with mock.patch.object(tomllib, "load", wraps=tomllib.load) as spy:
                r1 = ai_tag.sidecar_registry(td)
                r2 = ai_tag.sidecar_registry(td)
                self.assertEqual(r1["bin/a"]["hint"], "first")
                self.assertIs(r1, r2)
                self.assertEqual(spy.call_count, 1)
                toml.write_text('[aihints.a]\npath = "bin/a"\nhint = "updated hint"\n', encoding="utf-8")
                r3 = ai_tag.sidecar_registry(td)
                self.assertEqual(r3["bin/a"]["hint"], "updated hint")
                self.assertEqual(spy.call_count, 2)


if __name__ == "__main__":
    sys.exit(0 if unittest.main(exit=False, verbosity=2).result.wasSuccessful() else 1)
