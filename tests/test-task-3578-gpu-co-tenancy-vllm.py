#!/usr/bin/env python3
# AI-hint: task 3578: vLLM sleep/wake from admission, native KV offload, per-lane device key, no stale 256k claim.
"""task 3578: vLLM sleep/wake from admission, native KV offload, per-lane device key, no stale 256k claim."""
import asyncio, http.server, pathlib, sys, threading, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "usr/lib/mios/agent-pipe"))
TOML = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
VLLM = TOML["ai"]["vllm"]
ENG = TOML["containers"]["mios-llm-heavy"]["engine"]["vllm"]["Container"]
RAW = (ROOT / "usr/share/mios/mios.toml").read_text()


class _H(http.server.BaseHTTPRequestHandler):
    calls = []
    def do_POST(self):
        _H.calls.append(self.path); self.send_response(200); self.end_headers()
    def log_message(self, *a): pass


class Ssot(unittest.TestCase):
    def test_sleep_and_offload_keys(self):
        self.assertIs(VLLM["sleep_mode"], True)
        self.assertGreater(VLLM["kv_offload_gb"], 0)
        self.assertIn("--enable-sleep-mode", ENG["Exec"])
        self.assertIn("--kv-offloading-backend native", ENG["Exec"])
        self.assertTrue(any(e.startswith("VLLM_SERVER_DEV_MODE=") for e in ENG["Environment"]))

    def test_device_key_rendered_into_adddevice(self):
        self.assertTrue(VLLM["device"])
        self.assertIn("MIOS_VLLM_DEVICE", ENG["AddDevice"])

    def test_stale_256k_claim_gone(self):
        self.assertNotIn("select the SGLang engine below", RAW)
        self.assertNotIn("SGLang is the engine for the FULL 256k", RAW)


class Admission(unittest.TestCase):
    def setUp(self):
        from mios_pipe.scheduler import vram
        self.v = vram
        _H.calls.clear()
        self.srv = http.server.HTTPServer(("127.0.0.1", 0), _H)
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()
        self.ep = f"http://127.0.0.1:{self.srv.server_port}/v1"
        vram.VLLM_SLEEP_MODE, vram.VLLM_SLEEP_LEVEL = True, 1
        vram._SLEEPING.clear(); vram._ACTIVE_MODELS.clear()

    def tearDown(self):
        self.srv.shutdown(); self.v._SLEEPING.clear(); self.v._ACTIVE_MODELS.clear()

    def test_sleep_then_wake(self):
        v = self.v
        self.assertTrue(asyncio.run(v._reclaim_idle_vram(self.ep, "m", 100)))
        self.assertEqual(_H.calls, ["/sleep?level=1"])
        asyncio.run(v._model_active(self.ep, "m", 1))
        self.assertEqual(_H.calls, ["/sleep?level=1", "/wake_up"])

    def test_no_sleep_while_busy(self):
        v = self.v
        asyncio.run(v._model_active(self.ep, "m", 1))
        self.assertFalse(asyncio.run(v._engine_sleep(self.ep)))
        self.assertEqual(_H.calls, [])

    def test_disabled_never_sleeps(self):
        self.v.VLLM_SLEEP_MODE = False
        self.assertFalse(asyncio.run(self.v._engine_sleep(self.ep)))
        self.assertEqual(_H.calls, [])

    def test_wake_without_sleep_is_noop(self):
        asyncio.run(self.v._model_active(self.ep, "m", 1))
        self.assertEqual(_H.calls, [])


if __name__ == "__main__":
    unittest.main()
