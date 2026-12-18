#!/usr/bin/env python3
# AI-hint: task 1769 - the A2A AgentCard builder lives in federation/agentcard.py as a pydantic model, byte-identical to the pre-split card.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py, usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard.py
"""Task 1769: extracted AgentCard builder, byte parity with the pre-split card."""

import importlib.util
import json
import os
import sys
import unittest

_ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
_FED = os.path.join(_ROOT, "usr/lib/mios/agent-pipe/mios_pipe/federation")
_CARD = os.path.join(_FED, "agentcard.py")
_A2A = os.path.join(_FED, "a2a.py")

REGISTRY = {
    "alpha": {"role": "coder", "default": True, "strengths": ["python", "rust"]},
    "beta": {"role": "general"},
}
SCHEMES = {"bearer": {"httpAuthSecurityScheme": {"scheme": "bearer", "description": "k"}}}


def _lane(cfg):
    return "light"


def _tags(cfg):
    return [str(s) for s in cfg.get("strengths", [])] or ["general"]


def _reference(base, auth):
    """The pre-split inline builder (a2a.py _build_agent_card), verbatim logic."""
    skills = []
    for name, cfg in REGISTRY.items():
        role = str(cfg.get("role", "general"))
        bits = [f"{role} agent on the {_lane(cfg)} inference lane"]
        if cfg.get("default"):
            bits.append("primary/default orchestrator")
        if cfg.get("strengths"):
            bits.append("strengths: " + ", ".join(str(s) for s in cfg["strengths"]))
        skills.append({"id": name, "name": f"{name} ({role})", "description": "; ".join(bits),
                       "tags": _tags(cfg), "inputModes": ["text/plain", "application/json"],
                       "outputModes": ["text/plain"]})
    card = {
        "name": "MiOS AI", "description": "d", "version": "9.9",
        "supportedInterfaces": [
            {"url": f"{base}/a2a", "protocolBinding": "JSONRPC", "protocolVersion": "1.0"},
            {"url": f"{base}/v1", "protocolBinding": "OpenAI", "protocolVersion": "1.0"}],
        "provider": {"organization": "MiOS", "url": "https://example.invalid/r.git"},
        "capabilities": {"streaming": True, "pushNotifications": True},
        "defaultInputModes": ["text/plain", "application/json", "image/png"],
        "defaultOutputModes": ["text/plain"], "skills": skills,
        "x-mios": {
            "openai_chat_completions": f"{base}/v1/chat/completions",
            "mcp_server": "mios-mcp-server (stdio JSON-RPC 2.0, spec 2025-06-18; "
                          "tool catalog via this server's /v1/verbs)",
            "verb_catalog_size": 3, "stateTransitionHistory": True, "contextSharing": True,
            "discovery": {
                "tools": f"{base}/v1/verbs", "tool_search": f"{base}/v1/tool-search",
                "a2a_skill_directory": f"{base}/a2a/skills",
                "capabilities": f"{base}/v1/capabilities",
                "capability_dag": f"{base}/v1/capabilities/dag",
                "context": f"{base}/a2a/contexts/{{contextId}}", "health": f"{base}/health"}},
        "securitySchemes": SCHEMES}
    if auth:
        card["security"] = [{k: []} for k in SCHEMES]
    return card


def _load():
    spec = importlib.util.spec_from_file_location("agentcard_under_test", _CARD)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


def _build(mod, auth, base="http://localhost:8080"):
    return mod.build_agent_card(
        base=base, protocol_version="1.0", name="MiOS AI", description="d", version="9.9",
        provider_url="https://example.invalid/r.git", registry=REGISTRY, agent_lane=_lane,
        agent_skill_tags=_tags, verb_catalog_size=3, security_schemes=SCHEMES, require_auth=auth)


class AgentCardExtract(unittest.TestCase):
    def test_module_exists(self):
        self.assertTrue(os.path.isfile(_CARD), "federation/agentcard.py missing")

    def test_byte_parity(self):
        mod = _load()
        for auth in (False, True):
            ref = json.dumps(_reference("http://localhost:8080", auth), separators=(",", ":"))
            self.assertEqual(json.dumps(_build(mod, auth), separators=(",", ":")), ref)

    def test_schema_matches_card(self):
        mod = _load()
        schema = mod.AgentCard.model_json_schema(by_alias=True)
        self.assertEqual(list(schema["properties"])[:3], ["name", "description", "version"])
        self.assertIn("x-mios", schema["properties"])
        self.assertEqual(set(schema["required"]) & {"security", "signatures"}, set())

    def test_negative_invalid_card_rejected(self):
        mod = _load()
        card = _build(mod, False)
        del card["name"]
        with self.assertRaises(Exception):
            mod.AgentCard(**card)
        card = _build(mod, False)
        card["rogue"] = 1
        with self.assertRaises(Exception):
            mod.AgentCard(**card)

    def test_a2a_uses_extracted_builder_and_delegates(self):
        src = open(_A2A, encoding="utf-8").read()
        self.assertIn("agentcard import", src)
        self.assertNotIn('"supportedInterfaces"', src)


_PIPE = os.path.join(_ROOT, "usr/lib/mios/agent-pipe")
_TOML = os.path.join(_ROOT, "usr/share/mios/mios.toml")


def _import(name):
    if _PIPE not in sys.path:
        sys.path.insert(0, _PIPE)
    return importlib.import_module("mios_pipe.federation." + name)


class A2aSplit(unittest.TestCase):
    def test_a2a_under_ceiling_and_off_allowlist(self):
        n = len(open(_A2A, encoding="utf-8").read().splitlines())
        self.assertLess(n, 800, f"a2a.py has {n} lines")
        toml = open(_TOML, encoding="utf-8").read()
        self.assertNotIn('path = "mios_pipe/federation/a2a.py"', toml)

    def test_extracted_modules_under_ceiling(self):
        for f in ("agentcard.py", "a2a_msg.py", "a2a_crl.py", "a2a_rpc.py", "passport.py"):
            p = os.path.join(_FED, f)
            self.assertTrue(os.path.isfile(p), f)
            self.assertLess(len(open(p, encoding="utf-8").read().splitlines()), 800, f)

    def test_msg_helpers(self):
        m = _import("a2a_msg")
        t = m._a2a_make_task("ctx1", {"role": "user", "parts": [{"text": "hi"}]})
        self.assertEqual(t["contextId"], "ctx1")
        self.assertEqual(t["status"]["state"], "TASK_STATE_SUBMITTED")
        self.assertEqual(m._a2a_text_from_message(t["history"][0]), "hi")
        self.assertEqual(m._a2a_rpc_err(1, -32001, "x", reason="R")["error"]["data"][0]["reason"], "R")
        self.assertEqual(m._a2a_text_from_message({"parts": [{"kind": "file", "text": "no"}]}), "")

    def test_crl_roundtrip_and_inert_default(self):
        import tempfile
        c = _import("a2a_crl")
        cache = {"mtime": -1.0, "crl": None}
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "crl.json")
            self.assertFalse(c.caller_key_revoked(path, cache, "tok"))   # missing file: inert
            ids = c.revoke_ids_from_body({"token": "tok", "id": "a"})
            self.assertEqual(c.crl_persist_revoke(path, cache, ids), 2)
            self.assertEqual(c.crl_persist_revoke(path, cache, ids), 0)  # idempotent
            self.assertTrue(c.caller_key_revoked(path, cache, "tok"))
            self.assertFalse(c.caller_key_revoked(path, cache, "other"))
            self.assertEqual(c.revoke_ids_from_body("junk"), [])

    def test_passport_manifest_builders(self):
        p = _import("passport")
        doc = p.build_agent_passport(lambda d: json.dumps(d, sort_keys=True).encode())
        self.assertEqual(doc["version"], p.AGENT_PASSPORT_VERSION)
        card = {"name": "n", "skills": [{"id": "s", "name": "s", "tags": ["t"]}]}
        man = p.build_agntcy_manifest(card, protocol_version="1.0",
                                      verb_catalog={"v": {"tier": "rare"}}, agent_registry={})
        self.assertEqual(man["features"][0]["category"], "t")
        self.assertEqual(man["resources"], [])
        self.assertEqual(man["protocols"][0]["version"], "1.0")

    def test_a2a_delegates(self):
        src = open(_A2A, encoding="utf-8").read()
        for needle in ("a2a_msg import", "a2a_crl as _crl", "passport as _passport_doc",
                       "a2a_rpc import jsonrpc_dispatch"):
            self.assertIn(needle, src)
        self.assertNotIn("async def _a2a_dispatch_task", src)


if __name__ == "__main__":
    unittest.main()
