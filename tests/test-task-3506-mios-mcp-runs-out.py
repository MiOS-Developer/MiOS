#!/usr/bin/env python3
"""Task 3506: MiOS-MCP relay runs out of the box: executable, no port literals."""
import os, re, subprocess, sys, tempfile, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
FILES = ["usr/libexec/mios/mios-mcp-server", "usr/libexec/mios/mios-a2a-delegate",
         "usr/libexec/mios/mios-a2a-test", ".devcontainer/boot-mios-systems.sh"]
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

    def test_delegate_fails_naming_key_without_port(self):
        with tempfile.TemporaryDirectory() as h:
            env = {k: v for k, v in os.environ.items() if k != "MIOS_AGENT_PIPE_URL"}
            env.update(HOME=h, XDG_CONFIG_HOME=h, MIOS_PORTS_AGENT_PIPE="bogus")
            code = ("import runpy,sys,mios_toml;"
                    "mios_toml.load_merged=lambda *a,**k:{'ports':{}};"
                    "runpy.run_path(sys.argv[1],run_name='m')")
            r = subprocess.run([sys.executable, "-c", code, os.path.join(ROOT, FILES[1])],
                               capture_output=True, text=True, env=dict(env, PYTHONPATH=os.path.join(ROOT, "usr/lib/mios")))
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("[ports].agent_pipe", r.stderr)

    def test_devcontainer_starts_gateway_on_ssot_ports(self):
        s = read(FILES[3])
        self.assertIn("mios-mcp-server --http", s)
        self.assertIn("mios-agent-pipe-dev\" start", s)


if __name__ == "__main__":
    unittest.main()
