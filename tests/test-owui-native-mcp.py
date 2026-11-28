#!/usr/bin/env python3
# AI-hint: Offline tests for preserving Open WebUI tool connections, approval settings and canonical model attachment.
# AI-related: usr/libexec/mios/mios-owui-install-tools, usr/share/mios/mios.toml [owui.native_mcp]
import copy
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import unittest
from types import SimpleNamespace
from unittest import mock

ROOT = Path(__file__).resolve().parents[1]
loader = importlib.machinery.SourceFileLoader("mios_native_mcp_installer", os.environ.get("MIOS_TEST_MCP_INSTALLER", str(ROOT / "usr/libexec/mios/mios-owui-install-tools")))
spec = importlib.util.spec_from_loader(loader.name, loader)
MODULE = importlib.util.module_from_spec(spec)
loader.exec_module(MODULE)
SETTINGS = {"id": "mios_native", "name": "MiOS Native Systems", "description": "Native tools",
            "url": "http://127.0.0.1:8770/mcp", "model_id": "mios-ai"}


def model():
    return {"id": "mios-ai", "name": "MiOS AI", "base_model_id": "mios-agent",
            "meta": {"toolIds": ["mios_verbs", "mios_computer_use"], "knowledge": [{"id": "private-doc"}],
                     "capabilities": {"vision": True}, "custom": {"retain": True}},
            "params": {"function_calling": "native", "tool_approval_mode": "auto", "system": "operator prompt"},
            "is_active": True, "access_grants": [{"principal_id": "owner", "permission": "write"}],
            "updated_at": 123}


class NativeMCPTests(unittest.TestCase):
    def test_native_config_requires_loopback_endpoint_and_safe_id(self):
        raw = {**SETTINGS, "enabled": True}
        for endpoint in ("https://127.0.0.1:8770/mcp", "http://example.com:8770/mcp",
                         "http://u:p@127.0.0.1:8770/mcp", "http://127.0.0.1:8770/other",
                         "http://127.0.0.1/mcp", "http://127.0.0.1:8770/mcp?key=secret"):
            resolver = SimpleNamespace(resolved_export=lambda key: endpoint if key.endswith("_URL") else "mios-ai")
            with self.subTest(endpoint=endpoint), mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(raw))), mock.patch.dict("sys.modules", {"mios_toml": resolver}):
                with self.assertRaises(ValueError):
                    MODULE.native_mcp_settings()
        for change in ({"id": "bad:name"}, {"enabled": "true"}, {"name": ""}, {"url": None}):
            with self.subTest(change=change), mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps({**raw, **change}))):
                with self.assertRaises(ValueError):
                    MODULE.native_mcp_settings()

    def test_missing_or_disabled_native_configuration_is_unmanaged(self):
        for raw in ({}, {"enabled": False}):
            with mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(raw))):
                self.assertIsNone(MODULE.native_mcp_settings())

    def test_new_connection_is_operator_scoped_and_keeps_existing_tools_and_policy(self):
        original = model()
        plan = MODULE.plan_native_mcp([], original, "operator-id", SETTINGS)
        self.assertEqual(original, model())
        self.assertEqual(plan["model_after"]["meta"]["toolIds"],
                         ["mios_verbs", "mios_computer_use", "server:mcp:mios_native"])
        self.assertEqual(plan["model_after"]["params"], original["params"])
        self.assertEqual(plan["model_after"]["meta"]["knowledge"], original["meta"]["knowledge"])
        self.assertEqual(plan["connection_after"][0]["config"]["access_grants"],
                         [{"principal_type": "user", "principal_id": "operator-id", "permission": "read"}])

    def test_peer_connections_are_unchanged_and_not_mutated(self):
        peer = {"type": "mcp", "url": "https://existing.example/mcp", "key": "fixture-private",
                "info": {"id": "peer"}, "config": {"enable": True, "access_grants": []}}
        before = copy.deepcopy(peer)
        plan = MODULE.plan_native_mcp([peer], model(), "owner", SETTINGS)
        self.assertEqual(plan["connection_after"][0], before)
        self.assertEqual(peer, before)

    def test_existing_native_access_filter_and_custom_fields_survive(self):
        existing = {"type": "mcp", "info": {"id": "mios_native", "custom": 42},
                    "config": {"enable": False, "function_name_filter_list": "mios_tmux_*",
                               "access_grants": [{"principal_type": "group", "principal_id": "team", "permission": "read"}]},
                    "headers": {"X-Existing": "retained"}}
        plan = MODULE.plan_native_mcp([existing], model(), "owner", SETTINGS)
        actual = plan["connection_after"][0]
        self.assertEqual(actual["config"]["access_grants"], existing["config"]["access_grants"])
        self.assertEqual(actual["config"]["function_name_filter_list"], "mios_tmux_*")
        self.assertEqual(actual["info"]["custom"], 42)
        self.assertEqual(actual["headers"], existing["headers"])
        self.assertTrue(actual["config"]["enable"])

    def test_canonical_attachment_is_idempotent_and_hidden_state_survives(self):
        first = MODULE.plan_native_mcp([], model(), "owner", SETTINGS)
        first["model_after"]["is_active"] = False
        second = MODULE.plan_native_mcp(first["connection_after"], first["model_after"], "owner", SETTINGS)
        self.assertEqual(first["connection_after"], second["connection_after"])
        self.assertEqual(first["model_after"], second["model_after"])

    def test_legacy_tool_ids_remain_and_are_carried_forward(self):
        current = model()
        current["meta"]["tool_ids"] = current["meta"].pop("toolIds")
        plan = MODULE.plan_native_mcp([], current, "owner", SETTINGS)
        self.assertEqual(plan["model_after"]["meta"]["tool_ids"], current["meta"]["tool_ids"])
        self.assertIn("mios_verbs", plan["model_after"]["meta"]["toolIds"])

    def test_conflicting_or_duplicate_connection_identity_refuses(self):
        for connections in ([{"type": "openapi", "info": {"id": "mios_native"}}],
                            [{"type": "mcp", "info": {"id": "mios_native"}}] * 2):
            with self.subTest(connections=connections), self.assertRaises(ValueError):
                MODULE.plan_native_mcp(connections, model(), "owner", SETTINGS)

    def test_invalid_model_identity_or_tools_refuses(self):
        for changes in ({"id": "legacy"}, {"name": None}, {"meta": None}, {"params": None},
                        {"meta": {"toolIds": "mios_verbs"}}, {"meta": {"toolIds": [42]}}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                MODULE.plan_native_mcp([], {**model(), **changes}, "owner", SETTINGS)

    def test_plan_mode_performs_no_api_writes(self):
        with mock.patch.object(MODULE, "api_request", side_effect=[{"TOOL_SERVER_CONNECTIONS": []}, model()]) as api:
            result = MODULE.reconcile_native_mcp("http://local", "private-token", "owner", SETTINGS, apply=False)
        self.assertEqual(api.call_count, 2)
        self.assertTrue(all(len(call.args) == 3 for call in api.call_args_list))
        self.assertEqual(result["tool_id"], "server:mcp:mios_native")

    def test_supported_api_apply_verifies_and_second_apply_is_noop(self):
        state = {"connections": [], "model": model()}
        writes = []
        def api(base, path, token="", payload=None):
            if path == "/api/v1/configs/tool_servers":
                if payload is not None:
                    writes.append(path)
                    state["connections"] = copy.deepcopy(payload["TOOL_SERVER_CONNECTIONS"])
                    for row in state["connections"]:
                        row.setdefault("headers", None)  # Server-side optional default.
                return {"TOOL_SERVER_CONNECTIONS": copy.deepcopy(state["connections"])}
            if path.startswith("/api/v1/models/model?id="):
                return copy.deepcopy(state["model"])
            if path.startswith("/api/v1/tools/id/"):
                return {"specs": [{"name": "mios_tmux_session_open"}]}
            if path == "/api/v1/models/model/update":
                writes.append(path)
                state["model"].update(copy.deepcopy(payload))
                return copy.deepcopy(state["model"])
            self.fail(path)
        with mock.patch.object(MODULE, "api_request", side_effect=api):
            result = MODULE.reconcile_native_mcp("http://local", "token", "owner", SETTINGS, apply=True)
            MODULE.reconcile_native_mcp("http://local", "token", "owner", SETTINGS, apply=True)
        self.assertTrue(result["verified"])
        self.assertEqual(writes, ["/api/v1/configs/tool_servers", "/api/v1/models/model/update"])
        self.assertEqual(state["model"]["params"], model()["params"])
        self.assertEqual(state["model"]["access_grants"], model()["access_grants"])

    def test_concurrent_connection_edit_is_not_overwritten(self):
        with mock.patch.object(MODULE, "api_request", side_effect=[
            {"TOOL_SERVER_CONNECTIONS": []}, model(),
            {"TOOL_SERVER_CONNECTIONS": [{"info": {"id": "new-peer"}}]}]) as api:
            with self.assertRaisesRegex(ValueError, "concurrently"):
                MODULE.reconcile_native_mcp("http://local", "token", "owner", SETTINGS, apply=True)
        self.assertTrue(all(len(call.args) == 3 for call in api.call_args_list))

    def test_concurrent_model_edit_is_not_overwritten(self):
        desired = MODULE.plan_native_mcp([], model(), "owner", SETTINGS)
        changed = model()
        changed["params"]["tool_approval_mode"] = "ask"
        with mock.patch.object(MODULE, "api_request", side_effect=[
            {"TOOL_SERVER_CONNECTIONS": desired["connection_after"]}, model(),
            {"specs": [{"name": "mios_tmux_session_open"}]}, changed]) as api:
            with self.assertRaisesRegex(ValueError, "concurrently"):
                MODULE.reconcile_native_mcp("http://local", "token", "owner", SETTINGS, apply=True)
        self.assertTrue(all(len(call.args) == 3 for call in api.call_args_list))

    def test_empty_front_door_discovery_does_not_attach_model(self):
        desired = MODULE.plan_native_mcp([], model(), "owner", SETTINGS)
        with mock.patch.object(MODULE, "api_request", side_effect=[
            {"TOOL_SERVER_CONNECTIONS": desired["connection_after"]}, model(), {"specs": []}]) as api:
            with self.assertRaisesRegex(ValueError, "discover"):
                MODULE.reconcile_native_mcp("http://local", "token", "owner", SETTINGS, apply=True)
        self.assertTrue(all(len(call.args) == 3 for call in api.call_args_list))

    def test_disabled_opt_in_does_not_authenticate(self):
        with mock.patch.object(MODULE, "native_mcp_settings", return_value=None), mock.patch.object(MODULE, "api_request") as api:
            self.assertEqual(MODULE.configure_native_mcp(), 0)
        api.assert_not_called()


if __name__ == "__main__":
    unittest.main()
