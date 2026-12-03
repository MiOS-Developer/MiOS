# AI-hint: Native signed lease transport and failclosed route controls; signature cryptography/lifecycle is tested by the Rust native suite.
import ast
import asyncio
import importlib.util
import json
from pathlib import Path
import sys
import time
import types
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location("mios_native_sharing_under_test", ROOT / "mios_native_sharing.py")
sharing = importlib.util.module_from_spec(spec)
spec.loader.exec_module(sharing)

class Response:
    def __init__(self, data): self.data = data
    async def __aenter__(self): return self
    async def __aexit__(self, *args): return False
    def raise_for_status(self): pass
    async def aiter_bytes(self): yield self.data
class Client:
    def __init__(self, data): self.data=data; self.calls=0
    def stream(self, *args, **kwargs): self.calls += 1; return Response(self.data)

class SharingTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        sharing._cache.update(route=None, checked=-1e9, captured=0, nonce="")
        sharing._lock=None
        self.cfg={"enabled":True,"producer":False,"health_url":"http://100.64.0.1:8700/v1/cluster/health"}
        self.config=patch.object(sharing,"config",return_value=self.cfg); self.config.start(); self.addCleanup(self.config.stop)
    async def test_current_native_verifier_route_and_expired_cache(self):
        envelope={"payload":json.dumps({"captured_unix_s":int(time.time())}),"signature":"signed"}
        client=Client(json.dumps({"native_distributed":envelope}).encode())
        verified={"state":"verified","endpoint":"http://100.64.0.1:8500/v1","model":"mios-distributed","expires_unix_s":time.time()+120,"nonce":"fresh"}
        with patch.object(sharing,"_verify",return_value=verified) as verifier:
            self.assertEqual(await sharing.selected(client),(verified["endpoint"],verified["model"]))
            await sharing.selected(client); self.assertEqual(verifier.call_count,1)
            sharing._cache["route"]["expires_unix_s"]=time.time()-1
            with self.assertRaises(sharing.NativePoolUnavailable): await sharing.selected(client)
    async def test_unsigned_or_missing_lease_never_selects_fallback(self):
        for data in [{"native_distributed":None},{"native_distributed":{"payload":"{}","signature":"forged"}}]:
            with patch.object(sharing,"_verify",side_effect=ValueError("bad signature")):
                with self.assertRaises(sharing.NativePoolUnavailable): await sharing.selected(Client(json.dumps(data).encode()))
            self.assertIsNone(sharing._cache["route"])
    async def test_carrier_destination_redirect_shape_and_size_refused(self):
        for url in ["http://example.invalid/v1/cluster/health","http://100.64.0.1:8700/v1/mcp/mesh","http://user@100.64.0.1:8700/v1/cluster/health"]:
            self.cfg["health_url"]=url; client=Client(b"{}")
            with self.assertRaises(sharing.NativePoolUnavailable): await sharing.selected(client)
            self.assertEqual(client.calls,0)
        self.cfg["health_url"]="http://100.64.0.1:8700/v1/cluster/health"
        with self.assertRaises(sharing.NativePoolUnavailable): await sharing.selected(Client(b"x"*262145))
    async def test_unqualified_transport_never_becomes_automatic_tool_brain(self):
        self.assertTrue(sharing.enabled());self.assertFalse(sharing.primary_enabled())
        self.cfg["route_primary"]=True;self.assertTrue(sharing.primary_enabled())
        self.cfg["enabled"]=False;self.assertFalse(sharing.primary_enabled())
        self.cfg.update(enabled=True,route_primary=True)
        envelope={"payload":json.dumps({"captured_unix_s":int(time.time())}),"signature":"signed"}
        verified={"state":"verified","endpoint":"http://100.64.0.1:8500/v1","model":"mios-distributed","expires_unix_s":time.time()+120,"nonce":"fresh","primary_qualified":False}
        with patch.object(sharing,"_verify",return_value=verified):
            self.cfg["route_primary"]=False
            await sharing.selected(Client(json.dumps({"native_distributed":envelope}).encode()))
            self.cfg["route_primary"]=True
            with self.assertRaises(sharing.NativePoolUnavailable): await sharing.selected(Client(json.dumps({"native_distributed":envelope}).encode()))
    async def test_explicit_shared_engine_failure_has_no_independent_model_alternative(self):
        source=ast.parse((ROOT/"mios_pipe/routing/lanes_resolver.py").read_text())
        function=next(n for n in source.body if isinstance(n,ast.AsyncFunctionDef) and n.name=="_pick_tool_backend_alternative")
        namespace={"mios_native_sharing":sharing,"_toml_section":lambda key:{"distributed":{"model_name":"mios-distributed"}}}
        exec(compile(ast.Module(body=[function],type_ignores=[]),"lanes_resolver.py","exec"),namespace)
        self.assertIsNone(await namespace["_pick_tool_backend_alternative"]({("http://100.64.0.1:8500/v1","mios-distributed")}))
    async def test_disabled_pool_does_not_probe(self):
        self.cfg["enabled"]=False;client=Client(b"{}");self.assertIsNone(await sharing.selected(client));self.assertEqual(client.calls,0)

class SchedulerTests(unittest.TestCase):
    def test_idle_toml_capacity_is_not_misreported_as_inflight(self):
        source=ast.parse((ROOT/"mios_pipe/kernel/clusterhealth.py").read_text())
        function=next(n for n in source.body if isinstance(n,ast.FunctionDef) and n.name=="_lane_sched_stats")
        calls=[]
        def dispatch(env,key,default):
            calls.append((env,key));return {"lane_concurrency":3,"lane_concurrency_cpu_node":3}.get(key,default)
        fake=types.ModuleType("mios_pipe.kernel.config");fake._dispatch_num=dispatch
        namespace={"_LANE_SEMS":{"cpu-node":asyncio.Semaphore(3)},"AGENT_CONCURRENCY":10}
        with patch.dict(sys.modules,{"mios_pipe.kernel.config":fake}):
            exec(compile(ast.Module(body=[function],type_ignores=[]),"clusterhealth.py","exec"),namespace)
            result=namespace["_lane_sched_stats"]()[0]
        self.assertEqual((result["cap"],result["available"],result["in_flight"]),(3,3,0))
        self.assertIn(("MIOS_AGENT_LANE_CONCURRENCY_CPU_NODE","lane_concurrency_cpu_node"),calls)

if __name__ == "__main__": unittest.main()
