#!/usr/bin/env python3
# AI-hint: Task 1748 gate: agent-pipe pilot handlers take typed pydantic bodies; malformed body -> 422 naming the field.
"""Run as `python3 tests/test-task-1748-introduce-pydantic-wire-schema.py`."""
import ast
import pathlib
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SERVER = ROOT / "usr/lib/mios/agent-pipe/server.py"


def _tree():
    return ast.parse(SERVER.read_text(encoding="utf-8"))


def _fn(tree, name):
    return next(n for n in ast.walk(tree) if isinstance(n, ast.AsyncFunctionDef) and n.name == name)


class StaticShape(unittest.TestCase):
    def test_lora_load_is_typed_not_raw(self):
        fn = _fn(_tree(), "lora_load")
        args = {a.arg: ast.unparse(a.annotation) for a in fn.args.args}
        self.assertEqual(args.get("body"), "LoraLoadRequest")
        self.assertNotIn("request", args)
        self.assertNotIn("request.json", ast.unparse(fn))

    def test_models_allow_extra_and_directory_uses_models(self):
        src = SERVER.read_text(encoding="utf-8")
        self.assertIn("AgentDirectoryResponse(", src)
        # negative control: untyped routes stay raw alongside typed ones
        self.assertIn("await request.json()", src)


PKG = ROOT / "usr/lib/mios/agent-pipe"


def _schemas():
    import sys
    if str(PKG) not in sys.path:
        sys.path.insert(0, str(PKG))
    import importlib
    return importlib.import_module("mios_pipe.schemas")


class Package(unittest.TestCase):
    """Sibling test for the mios_pipe.schemas package."""

    @classmethod
    def setUpClass(cls):
        try:
            import pydantic  # noqa: F401
        except ImportError:
            raise unittest.SkipTest("pydantic not installed")
        cls.m = _schemas()

    def test_exports_core_contracts(self):
        for n in ("ChatCompletionRequest", "ChatCompletionResponse", "EmbeddingsRequest",
                  "EmbeddingsResponse", "DispatchEnvelope", "LoraLoadRequest",
                  "AgentDirectoryEntry", "AgentDirectoryResponse"):
            self.assertTrue(hasattr(self.m, n), n)

    def test_extra_passthrough(self):
        r = self.m.ChatCompletionRequest(messages=[{"role": "user", "content": "hi"}], top_p=0.5)
        self.assertEqual(r.model_dump()["top_p"], 0.5)
        self.assertEqual(self.m.LoraLoadRequest(lora_name="a", lora_path="/x", rank=8).model_dump()["rank"], 8)

    def test_malformed_names_field(self):
        from pydantic import ValidationError
        with self.assertRaises(ValidationError) as cm:
            self.m.LoraLoadRequest(lora_name=5, lora_path=None)
        self.assertEqual({e["loc"][0] for e in cm.exception.errors()}, {"lora_name", "lora_path"})
        with self.assertRaises(ValidationError):
            self.m.LoraLoadRequest()
        with self.assertRaises(ValidationError) as cm:
            self.m.ChatCompletionRequest(messages="nope")
        self.assertEqual(cm.exception.errors()[0]["loc"][0], "messages")
        with self.assertRaises(ValidationError):
            self.m.EmbeddingsRequest()

    def test_directory_entry_rejects_bad_type(self):
        from pydantic import ValidationError
        E = self.m.AgentDirectoryEntry
        ok = dict(author="a", name="n", version="1", card="c", a2a="u", capabilities=["x"])
        self.assertEqual(E(**ok).role, "general")
        with self.assertRaises(ValidationError):
            E(**{**ok, "capabilities": "notalist"})


class ServerUsesPackage(unittest.TestCase):
    def test_server_imports_from_package_no_inline_models(self):
        tree = _tree()
        self.assertFalse([n.name for n in tree.body if isinstance(n, ast.ClassDef)
                          and n.name in {"LoraLoadRequest", "AgentDirectoryEntry", "_Wire"}])
        imp = [n for n in tree.body if isinstance(n, ast.ImportFrom) and n.module == "mios_pipe.schemas"]
        self.assertTrue(imp)
        self.assertIn("LoraLoadRequest", {a.name for a in imp[0].names})
        self.assertTrue((PKG / "mios_pipe/schemas/__init__.py").is_file())


class FastapiRoundTrip(unittest.TestCase):
    def test_422_names_field(self):
        try:
            from fastapi import FastAPI
            from fastapi.testclient import TestClient
        except ImportError:
            self.skipTest("fastapi/testclient not installed")
        L = _schemas().LoraLoadRequest
        app = FastAPI()

        @app.post("/v1/inference/lora/load")
        async def h(body: L):
            return {"ok": body.lora_name}
        c = TestClient(app)
        r = c.post("/v1/inference/lora/load", json={"lora_name": "a"})
        self.assertEqual(r.status_code, 422)
        self.assertIn("lora_path", str(r.json()))
        self.assertEqual(c.post("/v1/inference/lora/load", json={"lora_name": "a", "lora_path": "p"}).status_code, 200)


if __name__ == "__main__":
    unittest.main()
