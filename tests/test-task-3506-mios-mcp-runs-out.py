#!/usr/bin/env python3
"""Task 3506: MiOS-MCP relay runs out of the box: executable, no port literals."""
import http.server, json, os, re, subprocess, tempfile, threading, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
FILES = ["usr/libexec/mios/mios-mcp-server", "usr/libexec/mios/mios-a2a-test",
         ".devcontainer/boot-mios-systems.sh"]
LITERAL = re.compile(r"(?<![\d.])(8700|8640|8770)(?!\d)")


def read(p):
    with open(os.path.join(ROOT, p), encoding="utf-8") as f:
        return f.read()


class Task3506(unittest.TestCase):
    def test_relay_tracked_executable(self):
        out = subprocess.run(["git", "ls-files", "-s", FILES[0]], cwd=ROOT, capture_output=True, text=True).stdout
        self.assertTrue(out.startswith("100755"), out)

    def test_no_port_literals(self):
        for p in FILES:
            for n, line in enumerate(read(p).splitlines(), 1):
                self.assertIsNone(LITERAL.search(line), f"{p}:{n}: {line.strip()}")

    def test_detector_catches_planted_literal(self):  # negative control
        self.assertTrue(LITERAL.search("url = 'http://localhost:8700'"))
        self.assertTrue(LITERAL.search("peer http://127.0.0.1:8640/a2a"))
        self.assertIsNone(LITERAL.search("86400"))

    def delegate(self, config, *args):
        """Run mios-a2a-delegate with `config` as the only SSOT layer."""
        with tempfile.TemporaryDirectory() as h:
            vendor = os.path.join(h, "vendor.toml")
            with open(vendor, "w", encoding="utf-8") as f:
                f.write(config)
            absent = os.path.join(h, "absent")
            env = {k: v for k, v in os.environ.items()
                   if k != "MIOS_AGENT_PIPE_URL" and not k.lower().endswith("_proxy")}
            env.update(HOME=h, XDG_CONFIG_HOME=h, MIOS_PORTS_AGENT_PIPE="bogus", MIOS_VENDOR_TOML=vendor,
                       **{k: absent for k in ("MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_VENDOR_TOML_D",
                                              "MIOS_HOST_TOML_D", "MIOS_USER_TOML_D")})
            r = subprocess.run(["bash", os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-a2a-delegate", *args],
                               capture_output=True, text=True, env=env, timeout=30)
        if r.returncode == 127:
            self.skipTest(r.stderr.strip())
        return r

    def test_delegate_fails_naming_key_without_port(self):
        r = self.delegate("[ports]\n")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("[ports].agent_pipe", r.stderr)

    def test_delegate_asks_the_configured_port(self):
        asked = []

        class Peer(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                asked.append(self.path)
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b'{"peers": []}')

            def log_message(self, *args):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Peer)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        r = self.delegate(f"[ports]\nagent_pipe = {server.server_port}\n", "--list-peers")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout), {"peers": []})
        self.assertEqual(asked, ["/v1/a2a/peers"])

    def test_devcontainer_starts_gateway_on_ssot_ports(self):
        s = read(FILES[2])
        self.assertIn("mios-mcp-server --http", s)
        self.assertIn("mios-agent-pipe-dev\" start", s)


if __name__ == "__main__":
    unittest.main()
