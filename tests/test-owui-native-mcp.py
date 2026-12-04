#!/usr/bin/env python3
# AI-hint: Offline tests for preserving Open WebUI providers, credentials, tool connections, approval settings and canonical model attachment.
# AI-related: usr/libexec/mios/mios-owui-install-tools, usr/share/mios/mios.toml [owui], [owui.native_mcp]
import copy
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import runpy
import subprocess
import tomllib
import unittest
import urllib.error
from html.parser import HTMLParser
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

    def test_every_machine_connects_its_tools_by_default(self):
        with open(ROOT / "usr/share/mios/mios.toml", "rb") as handle:
            self.assertIs(tomllib.load(handle)["owui"]["native_mcp"]["enabled"], True)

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


PROVIDER_SETTINGS = {"api_type": "responses", "url": "http://localhost:8700/v1"}


def providers():
    return {"ENABLE_OPENAI_API": True,
            "OPENAI_API_BASE_URLS": ["https://peer.example/v1", "http://host.containers.internal:8700/v1/"],
            "OPENAI_API_KEYS": ["fixture-peer-private", "fixture-native-private"],
            "OPENAI_API_CONFIGS": {
                "0": {"api_type": "chat_completions", "prefix_id": "peer", "custom": {"keep": True}},
                "1": {"enable": True, "tags": ["local"], "model_ids": ["mios-ai"],
                      "headers": {"X-Operator": "retained"}}}}


class ProviderTests(unittest.TestCase):
    def test_configurator_enum_field_and_real_form_serializer_roundtrip(self):
        class Field(HTMLParser):
            def __init__(self):
                super().__init__()
                self.selected, self.count, self.values = False, 0, []
            def handle_starttag(self, tag, attrs):
                values = dict(attrs)
                if tag == "select" and values.get("data-key") == "owui.api_type":
                    self.selected = True
                    self.count += 1
                elif self.selected and tag == "option":
                    self.values.append(values.get("value"))
            def handle_endtag(self, tag):
                if tag == "select":
                    self.selected = False
        html = ROOT / "usr/share/mios/configurator/mios.html"
        field = Field()
        field.feed(html.read_text())
        self.assertEqual(field.count, 1)
        self.assertEqual(field.values, ["responses", "chat_completions"])
        # Reuse the existing browser-form fixture against the real HTML functions.
        script = runpy.run_path(str(ROOT / "tools/test_configurator_security.py"))["MON_FORM_NODE"]
        for value in field.values:
            initial = {"owui": {"api_type": "responses", "model_id": "operator-model", "display_name": "Operator name"},
                       "operator": {"custom": "preserved"}}
            payload = {"path": str(html), "initial": initial, "controls": [
                {"dataset": {"key": "owui.api_type"}, "tagName": "SELECT", "value": value}]}
            run = subprocess.run(["node", "-e", script], input=json.dumps(payload),
                                 capture_output=True, text=True, check=True, timeout=15)
            actual = json.loads(run.stdout)
            expected = copy.deepcopy(initial)
            expected["owui"]["api_type"] = value
            self.assertEqual(actual["data"], expected)
            self.assertEqual(tomllib.loads(actual["toml"])["owui"], expected["owui"])

    def test_typed_setting_is_optional_and_rejects_invalid_values(self):
        for raw in ({}, {"model_id": "mios-ai"}):
            with mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps(raw))):
                self.assertIsNone(MODULE.provider_settings())
        for value in (True, None, "streaming", [], {}):
            with self.subTest(value=value), mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout=json.dumps({"api_type": value}))):
                with self.assertRaises(ValueError):
                    MODULE.provider_settings()
        resolver = SimpleNamespace(resolved_export=lambda key: PROVIDER_SETTINGS["url"])
        with mock.patch.object(MODULE.subprocess, "run", return_value=SimpleNamespace(stdout='{"api_type":"responses"}')), mock.patch.dict("sys.modules", {"mios_toml": resolver}):
            self.assertEqual(MODULE.provider_settings(), PROVIDER_SETTINGS)

    def test_identity_merges_second_provider_without_changing_credentials_or_metadata(self):
        original = providers()
        plan = MODULE.plan_provider(original, PROVIDER_SETTINGS)
        expected = providers()
        expected["OPENAI_API_CONFIGS"]["1"]["api_type"] = "responses"
        self.assertEqual(plan["provider_index"], 1)
        self.assertEqual(plan["after"], expected)
        self.assertEqual(original, providers())
        self.assertEqual(plan["before"], original)

    def test_reordered_and_empty_index_maps_are_matched_by_identity(self):
        config = providers()
        for name in ("OPENAI_API_BASE_URLS", "OPENAI_API_KEYS"):
            config[name].reverse()
        config["OPENAI_API_CONFIGS"] = {}
        plan = MODULE.plan_provider(config, PROVIDER_SETTINGS)
        self.assertEqual(plan["provider_index"], 0)
        self.assertEqual(plan["after"]["OPENAI_API_CONFIGS"], {"0": {"api_type": "responses"}})
        self.assertEqual(plan["after"]["OPENAI_API_KEYS"], config["OPENAI_API_KEYS"])

    def test_missing_duplicate_or_wrong_port_provider_is_rejected(self):
        for urls in (["https://peer.example/v1"], [PROVIDER_SETTINGS["url"]] * 2,
                     ["http://localhost:9999/v1"], ["https://localhost:8700/v1"],
                     ["http://u:p@localhost:8700/v1"]):
            config = {**providers(), "OPENAI_API_BASE_URLS": urls, "OPENAI_API_KEYS": ["fixture"] * len(urls),
                      "OPENAI_API_CONFIGS": {}}
            with self.subTest(urls=urls), self.assertRaisesRegex(ValueError, "missing or duplicated"):
                MODULE.plan_provider(config, PROVIDER_SETTINGS)

    def test_malformed_provider_maps_are_not_repaired_by_overwrite(self):
        for changes in ({"OPENAI_API_KEYS": []}, {"OPENAI_API_KEYS": [None, "fixture"]},
                        {"OPENAI_API_CONFIGS": {"2": {}}}, {"OPENAI_API_CONFIGS": {"1": None}},
                        {"OPENAI_API_CONFIGS": []}, {"OPENAI_API_BASE_URLS": None},
                        {"ENABLE_OPENAI_API": 1}):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                MODULE.plan_provider({**providers(), **changes}, PROVIDER_SETTINGS)
        for key in providers():
            config = providers()
            del config[key]
            with self.subTest(missing=key), self.assertRaises(ValueError):
                MODULE.plan_provider(config, PROVIDER_SETTINGS)

    def test_plan_does_not_write_or_probe_and_receipt_contains_no_credentials(self):
        with mock.patch.object(MODULE, "api_request", return_value=providers()) as api, mock.patch.object(MODULE, "verify_responses_backend") as probe:
            result = MODULE.reconcile_provider("http://ui", "private-token", PROVIDER_SETTINGS, apply=False)
        api.assert_called_once_with("http://ui", "/openai/config", "private-token")
        probe.assert_not_called()
        self.assertEqual(result, {"provider_index": 1, "api_type": "responses", "changed": True, "verified": False})
        self.assertNotIn("private", json.dumps(result))

    def test_apply_verifies_preservation_and_second_apply_is_noop(self):
        state = providers()
        writes = []
        def api(base, path, token="", payload=None):
            if path == "/openai/config/update":
                writes.append(copy.deepcopy(payload))
                state.update(copy.deepcopy(payload))
            else:
                self.assertEqual(path, "/openai/config")
            return copy.deepcopy(state)
        with mock.patch.object(MODULE, "api_request", side_effect=api), mock.patch.object(MODULE, "verify_responses_backend") as probe:
            result = MODULE.reconcile_provider("http://ui", "token", PROVIDER_SETTINGS, apply=True)
            second = MODULE.reconcile_provider("http://ui", "token", PROVIDER_SETTINGS, apply=True)
        self.assertTrue(result["verified"])
        self.assertFalse(second["changed"])
        self.assertEqual(len(writes), 1)
        self.assertEqual(writes[0]["OPENAI_API_KEYS"], providers()["OPENAI_API_KEYS"])
        self.assertEqual(writes[0]["OPENAI_API_CONFIGS"]["0"], providers()["OPENAI_API_CONFIGS"]["0"])
        probe.assert_called_with(PROVIDER_SETTINGS["url"], "fixture-native-private")

    def test_concurrent_provider_change_is_not_overwritten(self):
        changed = providers()
        changed["OPENAI_API_KEYS"][0] = "fixture-new-key"
        with mock.patch.object(MODULE, "api_request", side_effect=[providers(), changed]) as api, mock.patch.object(MODULE, "verify_responses_backend"):
            with self.assertRaisesRegex(ValueError, "concurrently"):
                MODULE.reconcile_provider("http://ui", "token", PROVIDER_SETTINGS, apply=True)
        self.assertTrue(all(len(call.args) == 3 for call in api.call_args_list))

    def test_backend_failure_prevents_any_provider_write(self):
        with mock.patch.object(MODULE, "api_request", return_value=providers()) as api, mock.patch.object(MODULE, "verify_responses_backend", side_effect=ValueError("unsupported")):
            with self.assertRaises(ValueError):
                MODULE.reconcile_provider("http://ui", "token", PROVIDER_SETTINGS, apply=True)
        self.assertEqual(api.call_count, 1)

    def test_no_responses_route_is_rejected_without_inference(self):
        for code, body in ((404, b'{}'), (405, b'{}'), (400, b'{"error":{"type":"invalid_request_error","param":"other"}}')):
            error = urllib.error.HTTPError("http://local", code, "fixture", {}, io.BytesIO(body))
            with self.subTest(code=code), mock.patch.object(MODULE, "api_request", side_effect=error) as api:
                with self.assertRaises(ValueError):
                    MODULE.verify_responses_backend(PROVIDER_SETTINGS["url"], "fixture-key")
                self.assertEqual(api.call_args.args[3], {"input": [], "stream": False, "store": False})
                self.assertTrue(error.fp.closed)
        with mock.patch.object(MODULE, "api_request", return_value={"output": []}):
            with self.assertRaises(ValueError):
                MODULE.verify_responses_backend(PROVIDER_SETTINGS["url"], "fixture-key")

    def test_standard_empty_input_error_proves_route_without_generation(self):
        error = urllib.error.HTTPError("http://local", 400, "fixture", {}, io.BytesIO(
            b'{"error":{"type":"invalid_request_error","param":"input"}}'))
        with mock.patch.object(MODULE, "api_request", side_effect=error):
            MODULE.verify_responses_backend(PROVIDER_SETTINGS["url"], "fixture-key")
        self.assertTrue(error.fp.closed)

    def test_failed_roundtrip_or_dropped_peer_fields_is_not_reported_verified(self):
        with mock.patch.object(MODULE, "api_request", side_effect=[providers(), providers(), {}, providers()]), mock.patch.object(MODULE, "verify_responses_backend"):
            with self.assertRaisesRegex(ValueError, "verification"):
                MODULE.reconcile_provider("http://ui", "token", PROVIDER_SETTINGS, apply=True)

    def test_unmanaged_provider_never_authenticates(self):
        with mock.patch.object(MODULE, "provider_settings", return_value=None), mock.patch.object(MODULE, "operator_session") as signin:
            self.assertEqual(MODULE.configure_provider(), 0)
        signin.assert_not_called()

    def test_provider_failure_logs_no_private_exception_data(self):
        with mock.patch.object(MODULE, "provider_settings", side_effect=ValueError("fixture-private-credential")), mock.patch("builtins.print") as output:
            self.assertEqual(MODULE.configure_provider(), 1)
        self.assertNotIn("fixture-private", str(output.call_args_list))

    def test_only_existing_administrator_credentials_are_used(self):
        credentials = SimpleNamespace(operator_load=lambda: ({"identity": {"email": "fixture@example.invalid"}},),
                                      surface_password=lambda surface, data: {"value": "fixture-private-password"},
                                      RANDOM_OPT_IN="random-opt-in")
        resolver = SimpleNamespace(resolved_export=lambda key: "http://ui")
        modules = {"mios_credentials": credentials, "mios_toml": resolver}
        with mock.patch.dict("sys.modules", modules), mock.patch.object(MODULE, "api_request", return_value={"role": "user", "token": "fixture", "id": "user"}):
            with self.assertRaises(ValueError):
                MODULE.operator_session()
        credentials.surface_password = lambda surface, data: {"value": credentials.RANDOM_OPT_IN}
        with mock.patch.dict("sys.modules", modules), mock.patch.object(MODULE, "api_request") as api:
            with self.assertRaises(ValueError):
                MODULE.operator_session()
        api.assert_not_called()

    def test_regular_install_and_provider_only_share_the_reconciler(self):
        order = []
        with mock.patch.object(MODULE.sys, "argv", ["installer"]), mock.patch.object(MODULE, "install_local_tools", side_effect=lambda: order.append("tools") or 0), mock.patch.object(MODULE, "configure_provider", side_effect=lambda: order.append("provider") or 0), mock.patch.object(MODULE, "configure_native_mcp", side_effect=lambda: order.append("mcp") or 0):
            self.assertEqual(MODULE.main(), 0)
        self.assertEqual(order, ["tools", "provider", "mcp"])
        with mock.patch.object(MODULE.sys, "argv", ["installer", "--provider-only"]), mock.patch.object(MODULE, "install_local_tools") as tools, mock.patch.object(MODULE, "configure_provider", return_value=0) as provider:
            self.assertEqual(MODULE.main(), 0)
        tools.assert_not_called()
        provider.assert_called_once_with()


if __name__ == "__main__":
    unittest.main()
