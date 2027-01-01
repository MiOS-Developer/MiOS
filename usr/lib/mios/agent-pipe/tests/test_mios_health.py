# AI-hint: Unit tests for the real mios_pipe.kernel.clusterhealth.health_logic seam (task_1164).
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/clusterhealth.py
"""Tests binding directly to mios_pipe.kernel.clusterhealth.health_logic."""
from __future__ import annotations

import asyncio
import os
import sys
import types
import unittest
from unittest.mock import patch

_PIPE_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
if _PIPE_DIR not in sys.path:
    sys.path.insert(0, _PIPE_DIR)

from mios_pipe.kernel import clusterhealth as ch  # noqa: E402


def _patch_health_globals(**overrides):
    defaults = {
        "app": types.SimpleNamespace(version="9.8.7"),
        "PORT": 18700,
        "BACKEND": "http://127.0.0.1:18642",
        "BACKEND_MODEL": "test-model",
        "ROUTER_ENABLED": True,
        "ROUTER_MODEL": "router-m",
        "ROUTER_ENDPOINT": "http://127.0.0.1:18643",
        "PLANNER_ENABLED": True,
        "PLANNER_MODEL": "planner-m",
        "PLANNER_ENDPOINT": "http://127.0.0.1:18644",
        "PLANNER_MAX_NODES": 6,
        "PLANNER_REFLEXION_CAP": 2,
        "DCI_ENABLED": False,
        "DCI_MODEL": "dci-m",
        "DCI_ENDPOINT": "http://127.0.0.1:18645",
        "_DCI_ACTS": ("propose", "critique"),
        "DCI_FLOW_ENABLED": False,
        "DCI_FLOW_R_MAX": 1,
        "_DCI_PERSONAS": [("critic", "crit")],
        "DCI_FLOW_TRIGGER_CONF": 0.7,
        "_ALLOWLIST_HOSTS": {"localhost"},
        "_HIGH_PRIVILEGE_VERBS": {"service_restart"},
        "_HIGH_PRIVILEGE_CURATED": frozenset({"service_restart"}),
        "_toml_section": lambda _name: {"firewall_high_privilege_verbs": ["service_restart"]},
        "_TAINT_VERBS": {"web_fetch"},
        "SKILLS_ENABLED": True,
        "SKILLS_MIN_LENGTH": 2,
        "SKILLS_MAX_LENGTH": 8,
        "SKILLS_MIN_SUPPORT": 3,
        "SKILLS_WINDOW_HOURS": 24,
        "SKILLS_AUTO_PROMOTE_THRESHOLD": 0.9,
        "PASSPORT_ENABLE": False,
        "PASSPORT_ALGO": "ed25519",
        "PASSPORT_AGENT_NAME": "mios-test",
        "PASSPORT_KEY_DIR": "/nonexistent/keys",
        "_passport_load_priv": lambda: None,
        "_passport_kid": lambda: "kid-1",
        "PASSPORT_VERIFY_ON_READ": True,
        "REFINE_ENABLED": False,
        "REFINE_MODEL": "refine-m",
        "REFINE_ENDPOINT": "http://127.0.0.1:18646",
        "REFINE_BYPASS_CHARS": 120,
        "POLISH_ENABLED": False,
        "POLISH_MODEL": "polish-m",
        "POLISH_ENDPOINT": "http://127.0.0.1:18647",
        "_AGENT_REGISTRY": {"alpha": {"endpoint": "http://127.0.0.1:18648", "model": "m1", "role": "worker", "default": True, "strengths": ["code"]}},
        "LAUNCHER_SOCK": "/nonexistent/launcher.sock",
        "DB_URL": "postgresql://local/test",
    }
    defaults.update(overrides)
    return patch.multiple(ch, **defaults)


class TestClusterHealthLogic(unittest.TestCase):
    def test_health_logic_reflects_live_runtime_globals(self):
        fake_db_cfg = types.SimpleNamespace(get_divergences=lambda: 3)
        with _patch_health_globals(), patch.dict(sys.modules, {"mios_db_config": fake_db_cfg}):
            res = asyncio.run(ch.health_logic())
        self.assertEqual(res["status"], "ok")
        self.assertEqual(res["version"], "9.8.7")
        self.assertEqual(res["backend"], "http://127.0.0.1:18642")
        self.assertEqual(res["backend_model"], "test-model")
        self.assertEqual(res["port"], 18700)
        self.assertEqual(res["config_divergences"], 3)
        self.assertEqual(res["security"]["taint_verbs"], ["web_fetch"])
        self.assertEqual(res["security"]["high_privilege_verbs"], ["service_restart"])
        self.assertFalse(res["broker_present"])
        self.assertIn("alpha", res["agents"])
        self.assertIsNone(res["passport"]["kid"])

    def test_health_logic_tracks_mutations_and_degrades_on_db_cfg_error(self):
        def _boom():
            raise RuntimeError("db unavailable")

        broken_db_cfg = types.SimpleNamespace(get_divergences=_boom)
        with _patch_health_globals(
            app=types.SimpleNamespace(version="2.4.6"),
            PORT=19999,
            BACKEND="http://127.0.0.1:19998",
            PASSPORT_ENABLE=True,
        ), patch.dict(sys.modules, {"mios_db_config": broken_db_cfg}):
            res = asyncio.run(ch.health_logic())
        self.assertEqual(res["version"], "2.4.6")
        self.assertEqual(res["port"], 19999)
        self.assertEqual(res["backend"], "http://127.0.0.1:19998")
        self.assertEqual(res["config_divergences"], 0)
        self.assertEqual(res["passport"]["kid"], "kid-1")


if __name__ == "__main__":
    unittest.main()
