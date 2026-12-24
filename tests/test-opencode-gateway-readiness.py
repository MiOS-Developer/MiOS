#!/usr/bin/env python3
"""Exercise gateway routing and actual bounded local HTTP readiness."""
import importlib.util
import json
from contextlib import contextmanager
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Thread
from unittest import TestCase, main
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "opencode_gateway", Path(__file__).resolve().parents[1]
    / "usr/lib/mios/agents/opencode-gateway/server.py")
gateway = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gateway)


@contextmanager
def server(handler):
    with ThreadingHTTPServer(("127.0.0.1", 0), handler) as daemon:
        worker = Thread(target=daemon.serve_forever, kwargs={"poll_interval": 0.01})
        worker.start()
        try:
            yield daemon.server_port
        finally:
            daemon.shutdown()
            worker.join()


class GatewayReadiness(TestCase):
    def setUp(self):
        self.calls = []
        self.backend_status = 200
        self.backend_body = {"data": [{"id": gateway.OPENCODE_MODEL}]}
        case = self

        class Backend(BaseHTTPRequestHandler):
            def do_GET(self):
                case.calls.append((self.path, self.headers.get("Authorization")))
                self.send_response(case.backend_status)
                self.send_header("Location", "http://127.0.0.1:9/no-redirect")
                self.end_headers()
                self.wfile.write(json.dumps(case.backend_body).encode())

            def log_message(self, *args):
                pass

        self.backend = self.enterContext(server(Backend))
        self.port = self.enterContext(server(gateway.Handler))
        self.config = Path(self.enterContext(TemporaryDirectory())) / "opencode.json"
        self.enterContext(patch.object(gateway, "OPENCODE_CONFIG", str(self.config)))
        self.set_config(f"http://127.0.0.1:{self.backend}/v1")

    def set_config(self, endpoint):
        self.config.write_text(json.dumps({
            "provider": {gateway.OPENCODE_PROVIDER: {
                "options": {"baseURL": endpoint},
            }}
        }))

    def get(self, path):
        conn = HTTPConnection("127.0.0.1", self.port, timeout=3)
        try:
            conn.request("GET", path)
            res = conn.getresponse()
            return res.status, json.loads(res.read())
        finally:
            conn.close()

    def test_liveness_does_not_probe_backend(self):
        self.assertEqual(200, self.get("/healthz")[0])
        self.assertEqual([], self.calls)

    def test_configured_model_is_advertised_only_when_listed(self):
        self.assertEqual(200, self.get("/readyz")[0])
        status, models = self.get("/v1/models")
        self.assertEqual(200, status)
        self.assertEqual(gateway.ADVERTISED_MODEL, models["data"][0]["id"])
        self.assertEqual([("/v1/models", None)] * 2, self.calls)
        self.backend_body = {"data": [{"id": "another-model"}]}
        self.assertEqual(503, self.get("/v1/models")[0])

    def test_backend_failures_are_not_readiness(self):
        for status in (302, 401, 503):
            with self.subTest(status=status):
                self.backend_status = status
                self.assertEqual(503, self.get("/readyz")[0])
        self.assertEqual([("/v1/models", None)] * 3, self.calls)

    def test_unavailable_or_unusable_catalogue_is_not_readiness(self):
        for value in ({"data": {}}, {"data": [{"id": "x" * 65537}]}):
            with self.subTest(kind=type(value["data"])):
                self.backend_body = value
                self.assertEqual(503, self.get("/v1/models")[0])
        self.config.unlink()
        self.assertEqual(503, self.get("/readyz")[0])
        self.assertEqual(200, self.get("/health")[0])

    def test_invalid_config_fails_closed_without_network(self):
        for url in (42, "http://example.com:8500/v1", "http://localhost/v1",
                    f"http://token@127.0.0.1:{self.backend}/v1",
                    f"http://127.0.0.1:{self.backend}/v1?token=private"):
            with self.subTest(url=url):
                self.set_config(url)
                status, response = self.get("/v1/models")
                self.assertEqual(503, status)
                self.assertNotIn("private", str(response))
        self.assertEqual([], self.calls)


if __name__ == "__main__":
    main()
