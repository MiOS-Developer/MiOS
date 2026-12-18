#!/usr/bin/env python3
# AI-hint: Task 1761 -- agent/node registry rows are typed pydantic specs; the dumped registry stays byte-identical.
# AI-doc: usr/lib/mios/agent-pipe/mios_pipe/routing/agentreg.py
"""Run as `python3 tests/test-task-1761-type-agent-node-registry.py`."""
import json
import logging
import os
import pathlib
import sys
import unittest

_AP = pathlib.Path(__file__).resolve().parents[1] / "usr" / "lib" / "mios" / "agent-pipe"
sys.path.insert(0, str(_AP))
os.environ["MIOS_T1761_TOK"] = "tok9"

from mios_pipe.routing import agentreg as reg  # noqa: E402

AGENTS = {
 "_defaults": {"role": "general", "strengths": ["x"]},
 "hermes": {"endpoint": "http://localhost:8643/v1/", "model": "lm", "default": True, "lane": "GPU ",
            "denied_verbs": ["rm"], "max_permission": " Read ", "cpu_endpoint": "http://localhost:8510/v1/", "cpu_model": "cm",
            "engines": {"IGPU ": {"endpoint": "http://localhost:8500/v1/", "model": "im"}}, "timeout_s": "30"},
 "remote": {"endpoint": "http://10.1.2.3:9000/v1", "kind": "Remote-HTTP", "failover_agents": ["hermes", " "],
            "auth": {"header_template": "Authorization: Bearer ${MIOS_T1761_TOK}"}, "trust": {"tier": "low"}},
 "cli1": {"kind": "cli", "endpoint": "", "enabled": False, "fanout": False, "research_only": True},
}
NODES = {
 "potato": {"endpoint": "http://10.0.0.9:11435/v1/", "lane": "CPU", "model": "mios-agent-cpu", "vram_mb": "0", "blade": " potato ",
            "kind": " GPU ", "model_kind": "embed", "chat_template_kwargs": {"enable_thinking": False, "x": 1},
            "nodes": {"Alt": {"endpoint": "http://10.0.0.8:1/v1/"}}},
 "inert": {"endpoint": "", "lane": "gpu"},
 "loc": {"endpoint": "http://127.0.0.1:9/v1", "api": " OpenAI ", "tool_capable": False, "ram_mb": 512, "strengths": ["a"], "kind": "  "},
}

# Registry produced by the pre-change (untyped dict) builders from the sample above.
GOLDEN = json.loads(r'''{"registry":{"hermes":{"endpoint":"http://localhost:8643/v1","model":"lm","role":"general","default":true,"strengths":["x"],"lane":"gpu","denied_verbs":["rm"],"allowed_verbs":[],"max_permission":"read","fanout":true,"cpu_endpoint":"http://localhost:8510/v1","cpu_model":"cm","health_gate":false,"failover_agents":[],"research_only":false,"kind":"local-http","enabled":true,"transport":"http","timeout_s":30,"auth":{},"trust":{},"engines":{"gpu":{"endpoint":"http://localhost:8643/v1","model":"lm"},"cpu":{"endpoint":"http://localhost:8510/v1","model":"cm"},"igpu":{"endpoint":"http://localhost:8500/v1","model":"im"}}},"remote":{"endpoint":"http://10.1.2.3:9000/v1","model":"remote","role":"general","default":false,"strengths":["x"],"lane":"","denied_verbs":[],"allowed_verbs":[],"max_permission":"","fanout":true,"cpu_endpoint":"","cpu_model":"","health_gate":true,"failover_agents":["hermes"],"research_only":false,"kind":"remote-http","enabled":true,"transport":"http","timeout_s":0,"auth":{"header_template":"Authorization: Bearer ${MIOS_T1761_TOK}"},"trust":{"tier":"low"},"engines":{"gpu":{"endpoint":"http://10.1.2.3:9000/v1","model":"remote"}}},"cli1":{"endpoint":"","model":"cli1","role":"general","default":false,"strengths":["x"],"lane":"","denied_verbs":[],"allowed_verbs":[],"max_permission":"","fanout":false,"cpu_endpoint":"","cpu_model":"","health_gate":true,"failover_agents":[],"research_only":true,"kind":"cli","enabled":false,"transport":"cli","timeout_s":0,"auth":{},"trust":{},"engines":{}},"node:potato":{"endpoint":"http://10.0.0.9:11435/v1","model":"mios-agent-cpu","role":"research","job":"Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.","default":false,"strengths":["research","web_search","summarize"],"lane":"cpu","blade":"potato","sub_lane":"","vram_mb":0,"ram_mb":null,"tool_capable":true,"fanout":true,"cpu_endpoint":"","cpu_model":"","api":"","health_gate":true,"failover_agents":[],"research_only":false,"kind":"gpu","model_kind":"embed","chat_template_kwargs":{"enable_thinking":false},"engines":{"cpu":{"endpoint":"http://10.0.0.9:11435/v1","model":"mios-agent-cpu"},"alt":{"endpoint":"http://10.0.0.8:1/v1","model":"mios-agent-cpu"}}},"node:loc":{"endpoint":"http://127.0.0.1:9/v1","model":"mios-agent","role":"research","job":"Concurrent research worker -- one MiOS-Agent brain dispatched on this node to research a facet in parallel with the rest of the pool.","default":false,"strengths":["a"],"lane":"gpu","blade":"","sub_lane":"","vram_mb":null,"ram_mb":512,"tool_capable":false,"fanout":true,"cpu_endpoint":"","cpu_model":"","api":"openai","health_gate":false,"failover_agents":[],"research_only":false,"engines":{"gpu":{"endpoint":"http://127.0.0.1:9/v1","model":"mios-agent"}}}},"n":2,"auth":{"10.1.2.3:9000":"Authorization: Bearer tok9"}}''')


def _build(agents, nodes, fail_mode="warn"):
    reg.configure(is_remote_endpoint=lambda e: "10." in e,
                  opt_int_mb=lambda v: (int(v) if v not in (None, "") else None),
                  logger=logging.getLogger("t1761"), catalog_fail_mode=fail_mode,
                  nodes_research_only=False)
    reg._toml_section = lambda s: agents if s == "agents" else nodes if s == "nodes" else {}
    r = reg._load_agent_registry()
    n = reg._load_node_pool(r)
    return {"registry": r, "n": n, "auth": dict(reg._AGENT_AUTH_BY_HOSTPORT)}


class TypedRegistry(unittest.TestCase):
    def test_dump_identical_to_pre_change(self):
        got = _build(AGENTS, NODES)
        self.assertEqual(json.dumps(got), json.dumps(GOLDEN))  # values AND key order
        self.assertEqual(got["auth"], {"10.1.2.3:9000": "Authorization: Bearer tok9"})

    def test_specs_are_models_with_plain_dump(self):
        self.assertTrue(hasattr(reg, "AgentSpec") and hasattr(reg, "NodeSpec")
                        and hasattr(reg, "EngineBinding"))
        r = _build(AGENTS, NODES)["registry"]
        self.assertIs(type(r["hermes"]), dict)
        self.assertIs(type(r["hermes"]["engines"]["gpu"]), dict)
        self.assertNotIn("model_kind", r["node:loc"])   # optional fields stay absent

    def test_negative_extra_key_rejected(self):
        with self.assertRaises(ValueError):
            reg.EngineBinding.model_validate({"endpoint": "x", "model": "m", "modle": "typo"})
        with self.assertRaises(ValueError):
            reg.AgentSpec.model_validate({**GOLDEN["registry"]["hermes"], "rol": "x"})

    def test_negative_bad_agent_degrades_open(self):
        bad = {"a": {"endpoint": "http://localhost:1/v1", "timeout_s": -5}}
        r = _build(bad, {})["registry"]
        self.assertEqual(list(r), ["hermes"])             # fallback, not a mis-route
        with self.assertRaises(ValueError):               # fail-loud opt-in preserved
            _build(bad, {}, fail_mode="fail")

    def test_negative_bad_lane_token(self):
        bad = {"a": {"endpoint": "http://localhost:1/v1", "lane": "gp u"}}
        self.assertEqual(list(_build(bad, {})["registry"]), ["hermes"])

    def test_negative_bad_node_skipped_pool_survives(self):
        nodes = {"bad": {"endpoint": "http://h:1/v1", "lane": "g p"},
                 "ok": {"endpoint": "http://h:2/v1", "lane": "gpu"}}
        r = _build({}, nodes)
        self.assertEqual(r["n"], 1)
        self.assertIn("node:ok", r["registry"])
        self.assertNotIn("node:bad", r["registry"])


if __name__ == "__main__":
    unittest.main()
