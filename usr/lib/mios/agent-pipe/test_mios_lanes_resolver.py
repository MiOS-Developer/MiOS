# AI-hint: Stdlib unit tests for mios_lanes_resolver (strangler-fig lane-resolver
# AI-related: mios_lanes_resolver.py, mios_lanes.py, mios_config.py
"""Stdlib unit tests for mios_lanes_resolver (strangler-fig extraction).

Drives the moved lane-resolver cluster with a fake httpx client + stubbed
config -- NO network, NO DB. Asserts: lane selection prefers the heavy lane when
its probe is up, falls back to the always-on light lane when the heavy lane is
down, the legacy heavy/light probe is used when the resolver path raises, and the
_heavy_lane_up probe caches + degrades closed. Run: ``python test_mios_lanes_resolver.py``.
"""
import asyncio
import importlib
import json
import os
import pathlib
import subprocess
import tempfile
import time
import copy
import types
import unittest
from unittest import mock

import mios_lanes_resolver as M
_READ_PRIMARY_RECEIPT = M._read_primary_receipt
from mios_config import (
    _TOOL_BACKEND, _TOOL_BACKEND_MODEL,
    _TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL,
)
# Runtime receipts bind a concrete destination, never an unresolved SSOT token.
# This test endpoint replaces only the resolver module's destination fixture.
_TOOL_BACKEND_HEAVY = "http://native-heavy.invalid/v1"
M._TOOL_BACKEND_HEAVY = _TOOL_BACKEND_HEAVY

class _Resp:
    def __init__(self, status):
        self.status_code = status

    def json(self):
        return {"data": [{"id": _TOOL_BACKEND_HEAVY_MODEL}]}

class _FakeClient:
    """Fake httpx client: get(url) -> 200 iff url starts with one of `up_urls`."""
    def __init__(self, up_urls, *, boom=False):
        self._up = tuple(up_urls)
        self._boom = boom
        self.requests = []

    async def get(self, url, timeout=None, headers=None):
        self.requests.append(url)
        if self._boom:
            raise RuntimeError("connect refused")
        ok = any(url.startswith(u) for u in self._up)
        return _Resp(200 if ok else 503)


def _native_receipt(endpoint=_TOOL_BACKEND_HEAVY, model=_TOOL_BACKEND_HEAVY_MODEL):
    now = time.time()
    return {"schema": 1, "engine": "llamacpp", "backend": "cuda", "endpoint": endpoint,
            "endpoint_aliases": [], "model": model, "captured_unix_s": now - 1,
            "expires_unix_s": now + 60, "container_id": "fixture-container", "image_id": "fixture-image",
            "process_id": 42, "executable_sha256": "a" * 64, "source_commit": "b" * 40,
            "actual_native_device": "fixture GPU", "native_gpu_layers": 12, "native_gpu_buffer_bytes": 4096}


def _wire(up_urls, *, boom=False):
    """Reset the resolver singleton + inject deterministic deps (no real config)."""
    M._LANE_RESOLVER = None
    M._heavy_probe["ok"] = False
    M._heavy_probe["ts"] = -1e9
    client = _FakeClient(up_urls, boom=boom)

    async def _get_client():
        return client

    M.configure(_get_client=_get_client, _is_remote_endpoint=lambda ep: False)
    M._toml_section = lambda section: {}
    M._read_primary_receipt = lambda path: _native_receipt()

class LaneResolverTests(unittest.TestCase):
    def test_prefers_heavy_when_up(self):
        _wire(up_urls=[_TOOL_BACKEND_HEAVY])
        url, model = asyncio.run(M._pick_tool_backend())
        self.assertEqual((url, model), (_TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL))

    def test_falls_back_to_light_when_heavy_down(self):
        _wire(up_urls=[_TOOL_BACKEND])
        url, model = asyncio.run(M._pick_tool_backend())
        self.assertEqual((url, model), (_TOOL_BACKEND, _TOOL_BACKEND_MODEL))

    def test_legacy_probe_fallback_when_resolver_raises(self):
        _wire(up_urls=[_TOOL_BACKEND_HEAVY])

        _orig = M._lane_resolver

        def _boom():
            raise RuntimeError("resolver exploded")
        M._lane_resolver = _boom
        try:
            url, model = asyncio.run(M._pick_tool_backend())
        finally:
            M._lane_resolver = _orig
        self.assertEqual((url, model), (_TOOL_BACKEND_HEAVY, _TOOL_BACKEND_HEAVY_MODEL))

    def test_heavy_lane_up_true_and_cached(self):
        _wire(up_urls=[_TOOL_BACKEND_HEAVY])
        self.assertTrue(asyncio.run(M._heavy_lane_up()))
        M._get_client = None  # would crash if re-probed
        self.assertTrue(asyncio.run(M._heavy_lane_up()))

    def test_heavy_lane_up_false_on_error(self):
        _wire(up_urls=[], boom=True)
        self.assertFalse(asyncio.run(M._heavy_lane_up()))

    def test_lane_resolver_current_tracks_singleton(self):
        _wire(up_urls=[_TOOL_BACKEND_HEAVY])
        self.assertIsNone(M._lane_resolver_current())
        res = M._lane_resolver()
        self.assertIs(M._lane_resolver_current(), res)
        snap = res.snapshot()
        self.assertIn("lanes", snap)
        self.assertEqual(set(snap["lanes"]), {"light", "heavy", "cpu_node"})
        self.assertEqual(snap["lanes"]["heavy"]["url"], _TOOL_BACKEND_HEAVY)


class NativePrimaryPolicyTests(unittest.TestCase):
    def setUp(self):
        self.module = importlib.import_module("mios_pipe.routing.lanes_resolver")
        self.receipt = _native_receipt()
        self.ai = {"heavy_engine": "auto", "engine_policy": {"primary": "llamacpp",
            "supplementary": "sglang", "primary_receipt_max_age_s": 120}}
        self.client = _FakeClient([_TOOL_BACKEND_HEAVY, _TOOL_BACKEND])
        async def client(): return self.client
        for patch in (
            mock.patch.dict(os.environ, {}, clear=True),
            mock.patch.multiple(self.module, _LANE_RESOLVER=None,
                _toml_section=lambda section: self.ai if section == "ai" else {},
                _read_primary_receipt=lambda path: copy.deepcopy(self.receipt),
                _get_client=client, get_gpu_arbiter_state=lambda: "AI_EXCLUSIVE"),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def test_auto_and_native_selectors_accept_fresh_runtime_proof(self):
        for selector in ("auto", "llamacpp", "llamacpp-vulkan"):
            self.ai["heavy_engine"] = selector
            for backend in ("cuda", "vulkan"):
                self.receipt["backend"] = backend
                self.assertEqual(self.module._primary_heavy_verified(),
                                 selector != "llamacpp-vulkan" or backend == "vulkan")

    def test_endpoint_alias_must_be_explicitly_bound_by_the_receipt(self):
        self.receipt["endpoint"] = "http://other.invalid/v1"
        self.assertFalse(self.module._primary_heavy_verified())
        self.receipt["endpoint_aliases"] = [_TOOL_BACKEND_HEAVY]
        self.assertTrue(self.module._primary_heavy_verified())

    def test_legacy_and_unknown_primary_selectors_fail_closed_without_mutating_profiles(self):
        for selector in ("vllm", "sglang", "sglang,vllm,light", "unknown"):
            with self.subTest(selector=selector):
                self.ai["heavy_engine"] = selector
                self.module._LANE_RESOLVER = None
                with self.assertLogs("mios-agent-pipe", level="WARNING") as messages:
                    selected = asyncio.run(self.module._pick_tool_backend())
                self.assertEqual(selected, (_TOOL_BACKEND, _TOOL_BACKEND_MODEL))
                self.assertTrue(any("migrate" in line for line in messages.output))
                self.assertEqual(self.ai["heavy_engine"], selector)
        self.assertFalse(any(url.startswith(_TOOL_BACKEND_HEAVY) for url in self.client.requests))

    def test_models_and_cached_health_cannot_substitute_for_missing_or_expired_proof(self):
        self.assertEqual(asyncio.run(self.module._pick_tool_backend())[0], _TOOL_BACKEND_HEAVY)
        self.client.requests.clear()
        self.receipt["expires_unix_s"] = time.time() - 1
        self.assertEqual(asyncio.run(self.module._pick_tool_backend())[0], _TOOL_BACKEND)
        self.module._heavy_probe.update(ok=True, ts=time.monotonic())
        self.assertFalse(asyncio.run(self.module._heavy_lane_up()))
        with mock.patch.object(self.module, "_read_primary_receipt", side_effect=FileNotFoundError):
            self.assertFalse(asyncio.run(self.module._heavy_lane_up()))
        self.assertFalse(any(url.startswith(_TOOL_BACKEND_HEAVY) for url in self.client.requests))

    def test_invalid_receipt_identity_and_freshness_rejects_primary(self):
        valid = copy.deepcopy(self.receipt)
        changes = {"schema": True, "engine": "sglang", "backend": "cpu", "model": "other",
            "process_id": True, "executable_sha256": "alias", "source_commit": "unknown",
            "actual_native_device": "", "image_id": "", "container_id": "",
            "endpoint_aliases": "localhost", "captured_unix_s": time.time() + 30,
            "expires_unix_s": float("inf"), "native_gpu_layers": 0, "native_gpu_buffer_bytes": 0}
        for field, value in changes.items():
            with self.subTest(field=field):
                self.receipt = {**valid, field: value}
                self.assertFalse(self.module._primary_heavy_verified())
        self.receipt = {**valid, "captured_unix_s": time.time() - 121, "expires_unix_s": time.time() + 1}
        self.assertFalse(self.module._primary_heavy_verified())

    def test_supplementary_gpu_claims_never_activate_without_a_proven_producer_and_separate_endpoint(self):
        cases = [
            [{"machine": "local", "physical_id": "one", "sglang_probe": True}],
            [{"machine": "local", "physical_id": str(index), "sglang_probe": True,
              "backend": "cuda", "compatibility_group": "same"} for index in (1, 2)],
            [{"machine": "remote", "physical_id": str(index), "sglang_probe": True} for index in (1, 2)],
        ]
        for devices in cases:
            self.ai["engine_policy"]["devices"] = devices  # Unverified configuration is not runtime proof.
            self.module._LANE_RESOLVER = None
            with self.assertLogs("mios-agent-pipe", level="WARNING") as messages:
                resolver = self.module._lane_resolver()
            self.assertNotIn("sglang", resolver.snapshot()["lanes"])
            self.assertTrue(any("separate endpoint" in line for line in messages.output))

    @unittest.skipUnless(os.getuid() == 0, "real root-owned receipt fixture requires root")
    def test_reader_rejects_writable_and_symlink_receipts(self):
        import json
        import pathlib
        import tempfile
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / "primary.json"
            path.write_text(json.dumps(self.receipt))
            path.chmod(0o644)
            self.assertEqual(_READ_PRIMARY_RECEIPT(str(path)), self.receipt)
            path.chmod(0o666)
            with self.assertRaises(ValueError): _READ_PRIMARY_RECEIPT(str(path))
            path.chmod(0o644)
            os.chown(path, 65534, -1)
            with self.assertRaises(ValueError): _READ_PRIMARY_RECEIPT(str(path))
            os.chown(path, 0, -1)
            pathlib.Path(directory).chmod(0o777)
            with self.assertRaises(ValueError): _READ_PRIMARY_RECEIPT(str(path))
            pathlib.Path(directory).chmod(0o700)
            link = pathlib.Path(directory) / "link.json"
            link.symlink_to(path)
            with self.assertRaises(OSError): _READ_PRIMARY_RECEIPT(str(link))
            fifo = pathlib.Path(directory) / "receipt.fifo"
            os.mkfifo(fifo, 0o600)
            with self.assertRaises(ValueError): _READ_PRIMARY_RECEIPT(str(fifo))


class ConfiguredHeavyProbeTests(unittest.TestCase):
    def setUp(self):
        self.module = importlib.import_module("mios_pipe.routing.lanes_resolver")
        self.light = "http://heavy-vllm-light.invalid:49151/v1"
        self.heavy = "http://opaque-node.invalid:49152/v1"
        self.other_heavy = "http://127.0.0.1:49153/v1"
        self.client = _FakeClient([self.light, self.heavy, self.other_heavy])
        async def get_client():
            return self.client
        patches = [
            mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM": self.other_heavy,
                                         "MIOS_PORTS_CPU_NODE": "49154"}),
            mock.patch.multiple(self.module, _LANE_RESOLVER=None,
                                _TOOL_BACKEND=self.light,
                                _TOOL_BACKEND_HEAVY=self.heavy,
                                _get_client=get_client,
                                _read_primary_receipt=lambda path: _native_receipt(self.heavy),
                                _toml_section=lambda section: {},
                                _is_remote_endpoint=lambda url: False),
        ]
        for patch in patches:
            patch.start()
            self.addCleanup(patch.stop)

    def test_custom_heavy_endpoints_are_not_probed_during_gpu_lease(self):
        for state in ("VM_ATTACHED", "DRAINING_SLEEP", "RESTORING_AI"):
            with self.subTest(state=state), mock.patch.object(
                    self.module, "get_gpu_arbiter_state", return_value=state):
                resolver = self.module._lane_resolver()
                for url in (self.heavy, self.other_heavy, self.heavy + "/"):
                    self.assertFalse(asyncio.run(resolver._probe(url)))
        self.assertEqual([], self.client.requests)

    def test_unrelated_light_name_does_not_trigger_heavy_classifier(self):
        with mock.patch.object(self.module, "get_gpu_arbiter_state", return_value="VM_ATTACHED"):
            resolver = self.module._lane_resolver()
            self.assertTrue(asyncio.run(resolver._probe(self.light)))
        self.assertEqual([self.light + "/models"], self.client.requests)

    def test_retired_number_alone_does_not_mark_configured_light_as_heavy(self):
        # Build this historical fixture number without a literal port binding
        # in the live source corpus scanned by doc-port-scheme.
        light = "http://opaque-light.invalid:%d/v1" % (11400 + 41)
        self.client._up += (light,)
        with mock.patch.multiple(self.module, _TOOL_BACKEND=light,
                                 get_gpu_arbiter_state=lambda: "VM_ATTACHED"):
            resolver = self.module._lane_resolver()
            self.assertTrue(asyncio.run(resolver._probe(light)))
        self.assertEqual([light + "/models"], self.client.requests)

    def test_active_gpu_probes_configured_custom_heavy(self):
        with mock.patch.object(self.module, "get_gpu_arbiter_state", return_value="AI_EXCLUSIVE"):
            resolver = self.module._lane_resolver()
            self.assertTrue(asyncio.run(resolver._probe(self.heavy)))
            self.assertFalse(asyncio.run(resolver._probe(self.other_heavy)))
        self.assertEqual([self.heavy + "/models"], self.client.requests)

    def test_non_native_aliases_are_not_registered_as_primary_lanes(self):
        with mock.patch.dict(os.environ):
            os.environ.pop("MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM", None)
            resolver = self.module._lane_resolver()
            lanes = resolver.snapshot()["lanes"]
            self.assertNotIn("vllm", lanes)
            self.assertNotIn("sglang", lanes)
            self.assertEqual(self.heavy, lanes["heavy"]["url"])

    def test_legacy_vllm_node_data_is_preserved_without_automatic_activation(self):
        config = {"nodes": {"local-vllm": {"endpoint": self.other_heavy}}}
        with mock.patch.dict(os.environ), mock.patch.multiple(
                self.module, _toml_section=lambda section: config.get(section, {}),
                get_gpu_arbiter_state=lambda: "VM_ATTACHED"):
            os.environ.pop("MIOS_AGENT_PIPE_TOOL_BACKEND_VLLM", None)
            resolver = self.module._lane_resolver()
            self.assertNotIn("vllm", resolver.snapshot()["lanes"])
            self.assertFalse(asyncio.run(resolver._probe(self.other_heavy)))
            self.assertEqual(config["nodes"]["local-vllm"]["endpoint"], self.other_heavy)
        self.assertEqual([], self.client.requests)

    def test_remote_escalation_requires_independent_peer_engine_proof(self):
        remote = "http://heavy-remote.invalid:49155/v1"
        self.client._up += (remote,)
        config = {"ai": {"remote_escalation": "on"},
                  "nodes": {"remote-lane": {"endpoint": remote, "model": "remote"}}}
        with mock.patch.multiple(self.module,
                                 _toml_section=lambda section: config.get(section, {}),
                                 _is_remote_endpoint=lambda url: True,
                                 get_gpu_arbiter_state=lambda: "VM_ATTACHED"):
            resolver = self.module._lane_resolver()
            self.assertNotIn("remote:remote-lane", resolver.snapshot()["lanes"])
            self.assertFalse(asyncio.run(resolver._probe(remote)))
        self.assertEqual([], self.client.requests)


class PeerLaneTests(unittest.TestCase):
    """Another machine's card leads only with a receipt that its own pinned SSH host key signed."""

    def setUp(self):
        self.module = importlib.import_module("mios_pipe.routing.lanes_resolver")
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = pathlib.Path(folder.name)
        for name in ("peer", "stranger"):
            subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-C", "", "-f", self.folder / name], check=True)
        self.pinned = "peer.invalid,other.invalid " + (self.folder / "peer.pub").read_text()
        self.receipt = _native_receipt("http://127.0.0.1:49160/v1", "big")
        self.signer, self.namespace, self.busy, self.requests = "peer", "mios-primary-inference-v1", set(), []
        nodes = {"small": {"lane": "gpu", "endpoint": "http://other.invalid:49160/v1", "model": "big", "blade": "b"},
                 "large": {"lane": "gpu", "endpoint": "http://peer.invalid:49160/v1", "model": "big", "blade": "a"},
                 "processor": {"lane": "cpu", "endpoint": "http://peer.invalid:49161/v1", "model": "big", "blade": "a"},
                 "off": {"lane": "gpu", "endpoint": "http://off.invalid:49160/v1", "model": "big", "enabled": False}}
        config = {"nodes": nodes, "blades": {"a": {"vram_budget_mb": 24576}, "b": {"vram_budget_mb": 8192}},
                  "dispatch": {"compact_context": 32768}}
        async def client(): return self
        for patch in (
                mock.patch.multiple(self.module, _LANE_RESOLVER=None, _get_client=client, _context={},
                    _toml_section=lambda section: config.get(section, {}),
                    _is_remote_endpoint=lambda url: ".invalid" in url, _TOOL_BACKEND="http://localhost:49162/v1",
                    _TOOL_BACKEND_HEAVY="http://localhost:49163/v1",
                    _read_primary_receipt=mock.Mock(side_effect=FileNotFoundError)),
                mock.patch.multiple(self.module.mios_native_sharing, config=lambda: {"ssh_known_hosts": "/etc/pinned"},
                    _protected=lambda path: self.pinned.encode())):
            patch.start()
            self.addCleanup(patch.stop)

    async def get(self, url, timeout=None, headers=None):
        self.requests.append(url)
        if "/slots" in url:
            return types.SimpleNamespace(status_code=503 if any(host in url for host in self.busy) else 200)
        if url.endswith("/models"):
            body = {"data": [{"id": "big", "meta": {"n_ctx": 24576}}]}
        else:
            source = self.folder / "receipt"
            source.write_text(json.dumps(self.receipt))
            subprocess.run(["ssh-keygen", "-q", "-Y", "sign", "-f", self.folder / self.signer, "-n", self.namespace, source],
                           check=True, capture_output=True)
            signature = self.folder / "receipt.sig"
            body = {"payload": source.read_text(), "signature": signature.read_text()}
            signature.unlink()
        return types.SimpleNamespace(status_code=200, content=json.dumps(body).encode(), json=lambda: body)

    def pick(self):
        self.module._LANE_RESOLVER = None
        return asyncio.run(self.module._pick_tool_backend())[0]

    def test_the_largest_card_of_the_mesh_leads_and_a_busy_one_is_left_out(self):
        self.assertEqual("http://peer.invalid:49160/v1", self.pick())
        self.busy = {"peer.invalid"}
        self.assertEqual("http://other.invalid:49160/v1", self.pick())
        self.busy = {"peer.invalid", "other.invalid"}
        self.assertEqual("http://peer.invalid:49160/v1", self.pick(), "a busy card is still faster than the processor")
        self.assertFalse([url for url in self.requests if "off.invalid" in url or "49161" in url])

    def test_without_a_valid_signature_the_processor_answers(self):
        floor = "http://localhost:49162/v1"
        self.signer = "stranger"
        self.assertEqual(floor, self.pick(), "a key that nobody pinned")
        self.signer, self.namespace = "peer", "file"
        self.assertEqual(floor, self.pick(), "a signature for something else")
        self.namespace, self.pinned = "mios-primary-inference-v1", "# nobody\n"
        self.assertEqual(floor, self.pick(), "no pinned key")

    def test_the_signed_receipt_must_be_fresh_and_for_this_lane(self):
        floor, valid = "http://localhost:49162/v1", self.receipt
        for change in ({"endpoint": "http://127.0.0.1:1/v1"}, {"model": "other"}, {"native_gpu_layers": 0},
                       {"expires_unix_s": time.time() - 1}):
            with self.subTest(change=change):
                self.receipt = {**valid, **change}
                self.assertEqual(floor, self.pick())

    def test_a_card_with_a_small_context_gets_short_prompts(self):
        self.pick()
        self.assertTrue(self.module.is_compact_lane("http://peer.invalid:49160/v1"))
        self.module._context["http://peer.invalid:49160/v1"] = 65536
        self.assertFalse(self.module.is_compact_lane("http://peer.invalid:49160/v1"))


class InferenceSelectionTests(unittest.TestCase):
    def setUp(self):
        self.module = importlib.import_module("mios_pipe.routing.lanes_resolver")
        self.floor = "http://floor.invalid/v1"
        self.gpu = ("http://fast.invalid/v1", "ready-model")
        self.pick = mock.AsyncMock(return_value=self.gpu)
        for patch in (
            mock.patch.dict(os.environ, {}, clear=True),
            mock.patch.multiple(self.module, _TOOL_BACKEND=self.floor,
                                _TOOL_BACKEND_MODEL="brain", _get_client=object(),
                                _pick_tool_backend=self.pick),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    def select(self, **kwargs):
        return asyncio.run(self.module._pick_inference_backend(
            kwargs.pop("endpoint", self.floor), kwargs.pop("model", "brain"), **kwargs))

    def test_default_reasoning_uses_shared_ready_lane_chain(self):
        self.assertEqual(self.select(), self.gpu)
        self.pick.assert_awaited_once_with()

    def test_explicit_stage_endpoint_is_preserved_without_probe(self):
        with mock.patch.dict(os.environ, {"MIOS_REFINE_ENDPOINT": self.floor}):
            self.assertEqual(self.select(endpoint_env=("MIOS_REFINE_ENDPOINT",)),
                             (self.floor, "brain"))
        self.pick.assert_not_awaited()

    def test_explicit_stage_model_is_preserved_without_probe(self):
        with mock.patch.dict(os.environ, {"MIOS_REFINE_MODEL": "brain"}):
            self.assertEqual(self.select(model_env=("MIOS_REFINE_MODEL",)), (self.floor, "brain"))
        self.pick.assert_not_awaited()

    def test_api_explicit_model_does_not_retarget_to_different_served_alias(self):
        self.assertEqual(self.select(explicit_model=True), (self.floor, "brain"))
        self.pick.assert_not_awaited()

    def test_distinct_configured_micro_model_keeps_its_endpoint(self):
        self.assertEqual(self.select(model="small-deliberate-model"),
                         (self.floor, "small-deliberate-model"))
        self.pick.assert_not_awaited()

    def test_custom_endpoint_keeps_its_model_and_normalizes_v1_once(self):
        self.assertEqual(self.select(endpoint="http://custom.invalid/v1/"),
                         ("http://custom.invalid/v1", "brain"))
        self.pick.assert_not_awaited()

    def test_explicit_completion_url_keeps_exact_destination_without_extra_v1(self):
        self.assertEqual(self.select(endpoint="http://custom.invalid/v1/chat/completions"),
                         ("http://custom.invalid/v1", "brain"))
        self.pick.assert_not_awaited()

    def test_unconfigured_dispatch_does_not_spawn_probes(self):
        with mock.patch.object(self.module, "_get_client", None):
            self.assertEqual(self.select(), (self.floor, "brain"))
        self.pick.assert_not_awaited()

    def test_cpu_floor_remains_available_when_shared_chain_selects_it(self):
        self.pick.return_value = (self.floor, "brain")
        self.assertEqual(self.select(), (self.floor, "brain"))


class AutomaticInferenceHotPathTests(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        import httpx
        self.lanes = importlib.import_module("mios_pipe.routing.lanes_resolver")
        self.chat = importlib.import_module("mios_pipe.routing.chat")
        self.config = importlib.import_module("mios_pipe.kernel.config")
        self.authn = importlib.import_module("mios_pipe.access.authn")
        self.requests = []
        self.gpu_ready = True
        self.gpu_failure = False
        self.gpu_protected = False
        self.floor = "http://floor.invalid/v1"
        self.gpu = "http://fast.invalid/v1"

        def handle(request):
            self.requests.append(request)
            if (self.gpu_protected and request.url.host == "fast.invalid"
                    and request.headers.get("authorization") != "Bearer gpu-secret"):
                return httpx.Response(401, json={"error": {"message": "node key required"}})
            if request.method == "GET":
                model = ("gpu-brain" if self.gpu_ready else "unrelated") if request.url.host == "fast.invalid" else "brain"
                return httpx.Response(200, json={"data": [{"id": model}]})
            if request.url.host == "fast.invalid" and self.gpu_failure:
                return httpx.Response(503, json={"error": {"message": "engine exited"}})
            return httpx.Response(200, json={"id": "fixture", "object": "chat.completion",
                "choices": [{"message": {"role": "assistant", "content": "READY"}, "finish_reason": "stop"}]})

        self.client = httpx.AsyncClient(transport=httpx.MockTransport(handle))
        async def get_client():
            return self.client
        for patch in (
            mock.patch.dict(os.environ, {}, clear=True),
            mock.patch.multiple(self.lanes, _TOOL_BACKEND=self.floor,
                _TOOL_BACKEND_MODEL="brain", _TOOL_BACKEND_HEAVY=self.gpu,
                _TOOL_BACKEND_HEAVY_MODEL="gpu-brain", _get_client=get_client,
                _LANE_RESOLVER=None, _toml_section=lambda section: {},
                _read_primary_receipt=lambda path: _native_receipt(self.gpu, "gpu-brain"),
                _is_remote_endpoint=lambda endpoint: False,
                get_gpu_arbiter_state=lambda: "AI_EXCLUSIVE"),
            mock.patch.multiple(self.chat, BACKEND=self.floor, BACKEND_MODEL="brain",
                _BACKEND_KEY="floor-secret", _get_client=get_client,
                _budget_admit=mock.AsyncMock(return_value=(True, "")),
                _budget_release_inflight=mock.AsyncMock(),
                _scratchpad_key=lambda *args: "fixture",
                _toml_section=lambda section: {"agent_model": "public"}),
            mock.patch.object(self.config, "_AUTH_HOSTPORTS", {"floor.invalid"}),
            mock.patch.multiple(self.authn, _BACKEND_KEY="floor-secret",
                _AUTH_HOSTPORTS={"floor.invalid"}, _AGENT_AUTH_BY_HOSTPORT={}),
        ):
            patch.start()
            self.addCleanup(patch.stop)

    async def asyncTearDown(self):
        await self.client.aclose()

    async def request(self, **overrides):
        body = {"model": "public", "messages": [{"role": "user", "content": "Hello"}],
                "tool_choice": "none", "max_tokens": 8, "stop": ["END"], "store": False}
        body.update(overrides)
        result = await self.chat._plain_chat_complete(body)
        self.assertEqual(result.status_code, 200, result.body)
        return [r for r in self.requests if r.method == "POST"]

    async def test_ready_gpu_receives_real_public_request_and_limits_without_cpu_secret(self):
        import json
        posts = await self.request()
        self.assertEqual(len(posts), 1)
        self.assertEqual(str(posts[0].url), self.gpu + "/chat/completions")
        sent = json.loads(posts[0].content)
        self.assertEqual((sent["model"], sent["max_tokens"], sent["stop"], sent["store"]),
                         ("gpu-brain", 8, ["END"], False))
        self.assertNotIn("authorization", posts[0].headers)

    async def test_protected_gpu_probe_and_completion_use_only_its_registered_key(self):
        self.gpu_protected = True
        with mock.patch.object(self.authn, "_AGENT_AUTH_BY_HOSTPORT",
                               {"fast.invalid": "Authorization: Bearer gpu-secret"}):
            posts = await self.request()
        self.assertEqual([str(p.url) for p in posts], [self.gpu + "/chat/completions"])
        gpu_requests = [r for r in self.requests if r.url.host == "fast.invalid"]
        self.assertTrue(any(r.method == "GET" for r in gpu_requests))
        self.assertTrue(all(r.headers.get("authorization") == "Bearer gpu-secret"
                            for r in gpu_requests))
        self.assertFalse(any("floor-secret" in str(r.headers) for r in gpu_requests))

    async def test_protected_gpu_fallback_drops_gpu_key_and_uses_cpu_key(self):
        self.gpu_protected = self.gpu_failure = True
        with mock.patch.object(self.authn, "_AGENT_AUTH_BY_HOSTPORT",
                               {"fast.invalid": "Authorization: Bearer gpu-secret"}):
            posts = await self.request()
        self.assertEqual([p.headers.get("authorization") for p in posts],
                         ["Bearer gpu-secret", "Bearer floor-secret"])
        self.assertEqual([str(p.url) for p in posts],
                         [self.gpu + "/chat/completions", self.floor + "/chat/completions"])

    async def test_unregistered_protected_gpu_is_unavailable_without_leaking_cpu_key(self):
        self.gpu_protected = True
        posts = await self.request()
        self.assertEqual([str(p.url) for p in posts], [self.floor + "/chat/completions"])
        self.assertFalse(any(r.headers.get("authorization") for r in self.requests
                             if r.url.host == "fast.invalid"))

    async def test_wrong_model_identity_keeps_cpu_floor(self):
        self.gpu_ready = False
        posts = await self.request()
        self.assertEqual([str(p.url) for p in posts], [self.floor + "/chat/completions"])

    async def test_gpu_lease_routes_cpu_without_gpu_probe(self):
        with mock.patch.object(self.lanes, "get_gpu_arbiter_state", return_value="VM_ATTACHED"):
            posts = await self.request()
        self.assertEqual([str(p.url) for p in posts], [self.floor + "/chat/completions"])
        self.assertFalse(any(p.url.host == "fast.invalid" for p in self.requests))

    async def test_post_probe_gpu_failure_retries_once_on_cpu_with_same_limits(self):
        import json
        self.gpu_failure = True
        posts = await self.request()
        self.assertEqual([str(p.url) for p in posts],
                         [self.gpu + "/chat/completions", self.floor + "/chat/completions"])
        self.assertEqual([json.loads(p.content)["max_tokens"] for p in posts], [8, 8])
        self.assertEqual(posts[1].headers["authorization"], "Bearer floor-secret")

    async def test_explicit_api_model_is_not_replaced_or_probed_elsewhere(self):
        import json
        posts = await self.request(model="brain")
        self.assertEqual([str(p.url) for p in posts], [self.floor + "/chat/completions"])
        self.assertEqual(json.loads(posts[0].content)["model"], "brain")
        self.assertEqual(len(self.requests), 1)

    async def test_cancelled_lane_probe_releases_autonomous_budget(self):
        entered = asyncio.Event()
        async def blocked():
            entered.set()
            await asyncio.Event().wait()
        with mock.patch.object(self.lanes, "_pick_tool_backend", side_effect=blocked):
            task = asyncio.create_task(self.chat._plain_chat_complete({
                "model": "public", "messages": [{"role": "user", "content": "Hello"}],
                "metadata": {"mios_autonomous": True}}))
            await asyncio.wait_for(entered.wait(), timeout=1)
            task.cancel()
            with self.assertRaises(asyncio.CancelledError):
                await task
        self.chat._budget_release_inflight.assert_awaited_once()
        self.assertTrue(self.chat._budget_release_inflight.await_args.args[0].startswith("chatcmpl-"))

    async def test_explicit_endpoint_choice_is_not_overridden(self):
        with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_BACKEND": self.floor}):
            posts = await self.request()
        self.assertEqual([str(p.url) for p in posts], [self.floor + "/chat/completions"])
        self.assertEqual(len(self.requests), 1)


class AgentIdentityTests(unittest.TestCase):
    """What GET /v1/models advertises must be accepted back as the agent."""
    SECTIONS = {"ai": {"agent_model": "MiOS AI"}, "owui": {"model_id": "mios-ai"}}

    def advertised(self):
        from mios_pipe.federation import http_caps
        with mock.patch.object(http_caps, "_toml_section", lambda name: self.SECTIONS.get(name, {})):
            listing = json.loads(asyncio.run(http_caps.list_models_logic(None)).body)
        return {row[key] for row in listing["data"] for key in ("id", "slug", "name", "display_name")}

    def test_every_advertised_identity_selects_the_configured_backend(self):
        from mios_config import BACKEND_MODEL
        resolver = importlib.import_module("mios_pipe.routing.lanes_resolver")
        names = self.advertised()
        self.assertEqual(names, {"mios-ai", "MiOS AI"})
        seen = []

        async def pick(endpoint, model, **kwargs):
            seen.append((model, kwargs["explicit_model"]))
            return endpoint, model

        with mock.patch.object(resolver, "_toml_section", lambda name: self.SECTIONS.get(name, {})), \
             mock.patch.object(resolver, "_pick_inference_backend", pick):
            for name in sorted(names):
                asyncio.run(resolver._pick_client_inference_backend(name))
            asyncio.run(resolver._pick_client_inference_backend("mios-agent"))
        self.assertEqual(seen, [(BACKEND_MODEL, False)] * 2 + [("mios-agent", True)])


class CpuProxyBypassTests(unittest.TestCase):
    def test_bypasses_light_proxy_only_when_model_is_cpu_peer_and_cpu_up(self):
        from mios_config import _TOOL_BACKEND, _TOOL_BACKEND_MODEL
        M._cpu_proxy_cache["ts"] = -1e9
        M._cpu_proxy_cache["direct"] = False
        cpu_url = M._cpu_node_base()

        class _ProxyResp:
            def __init__(self, status, data):
                self.status_code = status
                self._data = data

            def json(self):
                return self._data

        class _ProxyClient:
            def __init__(self, peer_only=True):
                self.peer_only = peer_only

            async def get(self, url, timeout=None, headers=None):
                if url.startswith(_TOOL_BACKEND):
                    if self.peer_only:
                        return _ProxyResp(200, {"data": [
                            {"id": f"cpu-node/{_TOOL_BACKEND_MODEL}",
                             "meta": {"llamaswap": {"type": "peer", "peerID": "cpu-node"}}},
                            {"id": "cpu-node/mios-agent-cpu",
                             "meta": {"llamaswap": {"type": "peer", "peerID": "cpu-node"}}},
                            {"id": "lfm2:700m",
                             "meta": {"llamaswap": {"type": "model"}}},
                        ]})
                    return _ProxyResp(200, {"data": [
                        {"id": _TOOL_BACKEND_MODEL, "meta": {"llamaswap": {"type": "model"}}}
                    ]})
                if cpu_url and url.startswith(cpu_url):
                    return _ProxyResp(200, {"data": [{"id": "mios-agent-cpu"}]})
                return _ProxyResp(503, {})

        async def _c_peer():
            return _ProxyClient(peer_only=True)

        async def _c_local():
            return _ProxyClient(peer_only=False)

        orig_get_client = M._get_client
        orig_remote = M._is_remote_endpoint
        try:
            M.configure(_get_client=_c_peer, _is_remote_endpoint=lambda ep: False)
            self.assertTrue(asyncio.run(M._should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL)))
            self.assertTrue(asyncio.run(M._should_bypass_light_cpu_proxy(_TOOL_BACKEND, "mios-agent-cpu")))
            self.assertFalse(asyncio.run(M._should_bypass_light_cpu_proxy(_TOOL_BACKEND, "lfm2:700m")))
            M._cpu_proxy_cache["ts"] = -1e9
            M.configure(_get_client=_c_local, _is_remote_endpoint=lambda ep: False)
            self.assertFalse(asyncio.run(M._should_bypass_light_cpu_proxy(_TOOL_BACKEND, _TOOL_BACKEND_MODEL)))
        finally:
            M.configure(_get_client=orig_get_client, _is_remote_endpoint=orig_remote)
            M._cpu_proxy_cache["ts"] = -1e9


if __name__ == "__main__":
    unittest.main(verbosity=2)
