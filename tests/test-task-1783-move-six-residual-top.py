#!/usr/bin/env python3
# AI-hint: Task 1783: five residual agent-pipe modules live under mios_pipe.*, top-level files are shims, and gateway_queue takes a typed context instead of globals.
"""Task 1783: five residual agent-pipe modules live under mios_pipe.*, top-level
files are shims, and gateway_queue takes a typed context instead of globals."""
import ast
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
AP = ROOT / "usr/lib/mios/agent-pipe"
MOVES = {
    "mios_gateway_queue": "mios_pipe/routing/gateway_queue.py",
    "mios_endpoints": "mios_pipe/routing/endpoints.py",
    "mios_template": "mios_pipe/context/template.py",
    "mios_cold_evict": "mios_pipe/scheduler/cold_evict.py",
    "mios_scratchpad": "mios_pipe/context/scratchpad.py",
}
sys.path.insert(0, str(AP))


class Moves(unittest.TestCase):
    def test_real_module_lives_in_package_and_top_level_is_shim(self):
        for top, dest in MOVES.items():
            self.assertTrue((AP / dest).is_file(), dest)
            shim = (AP / (top + ".py")).read_text()
            self.assertIn("_ShimModule", shim, top)
            self.assertLess(len(shim.splitlines()), 40, top)
            self.assertIn("mios_pipe." + dest[len("mios_pipe/"):-3].replace("/", "."), shim)

    def test_scratchpad_deduplicated(self):
        src = (AP / MOVES["mios_scratchpad"]).read_text()
        for name in ("_scratchpad_note", "create_scratchpad", "has_tainted", "vec_search"):
            self.assertIn("def " + name, src)
        self.assertEqual(src.count("def create_scratchpad"), 2)  # enabled/disabled branches only

    def test_shim_resolves_attrs(self):
        import mios_scratchpad
        import mios_pipe.context.scratchpad as real
        self.assertIs(mios_scratchpad.create_scratchpad, real.create_scratchpad)
        self.assertTrue(callable(mios_scratchpad.has_tainted))
        self.assertTrue(callable(mios_scratchpad._scratchpad_note))


class GatewayContext(unittest.TestCase):
    def test_no_server_injected_globals(self):
        tree = ast.parse((AP / MOVES["mios_gateway_queue"]).read_text())
        names = {t.id for n in tree.body if isinstance(n, ast.Assign)
                 for t in n.targets if isinstance(t, ast.Name)}
        names |= {n.target.id for n in tree.body if isinstance(n, ast.AnnAssign)
                  and isinstance(n.target, ast.Name)}
        for old in ("_VERB_CATALOG", "_recipes", "_skills", "_trace_span"):
            self.assertNotIn(old, names)
        self.assertIn("_CTX", names)

    def test_context_model(self):
        from mios_pipe.routing.gateway_context import (
            GatewayContext as Ctx, LiteLLMConfig, ToolManifestEntry)
        c = Ctx(verb_catalog={"a": {"sig": "x"}})
        self.assertEqual(c.recipes, {})
        with self.assertRaises(Exception):
            Ctx(bogus=1)  # extra forbidden
        with self.assertRaises(Exception):
            Ctx(verb_catalog=["not", "a", "dict"])
        k = LiteLLMConfig(model_name="m", api_base="http://h/v1").model_kwargs()
        self.assertEqual(k, {"model_id": "openai/m", "api_base": "http://h/v1", "api_key": "none"})
        with self.assertRaises(Exception):
            LiteLLMConfig(model_name="m")  # api_base required
        with self.assertRaises(Exception):
            ToolManifestEntry(name="x")  # kind required

    def test_server_passes_typed_context(self):
        s = (AP / "server.py").read_text()
        self.assertIn("mios_gateway_queue.configure(GatewayContext(", s)
        self.assertNotIn("configure(\n            verb_catalog", s)


if __name__ == "__main__":
    unittest.main()
