#!/usr/bin/env python3
"""Task 3506: MiOS-MCP relay runs out of the box: executable, no port literals."""
import os, re, socket, subprocess, tempfile, tomllib, unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
SERVER = "usr/libexec/mios/mios-mcp-server"
# The two Rust programs show in their own tests that their port comes from [ports].
FILES = ["usr/libexec/mios/mios-a2a-test", ".devcontainer/boot-mios-systems.sh"]
LITERAL = re.compile(r"(?<![\d.])(8700|8640|8770)(?!\d)")


def read(p):
    with open(os.path.join(ROOT, p), encoding="utf-8") as f:
        return f.read()


class Task3506(unittest.TestCase):
    def test_relay_tracked_and_runs(self):
        """A tracked link to the Rust program, which answers under that name."""
        out = subprocess.run(["git", "ls-files", "-s", SERVER], cwd=ROOT, capture_output=True, text=True).stdout
        self.assertTrue(out.startswith("120000"), out)
        self.assertEqual(os.readlink(os.path.join(ROOT, SERVER)), "mios-agent-relay")
        r = subprocess.run([os.path.join(ROOT, "tools/lib/native.sh"), "mios-agent-relay", "run", "mios-mcp-server", "--help"],
                           capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("MiOS MCP server", r.stdout)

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
            vendor = os.path.join(h, "mios.toml")
            with open(vendor, "w", encoding="utf-8") as f:
                f.write("[ports]\n")
            env = {k: v for k, v in os.environ.items() if k != "MIOS_AGENT_PIPE_URL"}
            env.update(HOME=h, XDG_CONFIG_HOME=h, MIOS_PORTS_AGENT_PIPE="bogus", MIOS_TOML=vendor, MIOS_VENDOR_TOML=vendor)
            r = subprocess.run([os.path.join(ROOT, "tools/lib/miosd.sh"), "mios-a2a-delegate", "--text", "x"],
                               capture_output=True, text=True, env=env)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("[ports].agent_pipe", r.stderr)

    def test_server_fails_naming_key_without_port(self):
        """The same for the server: no built-in port takes the place of an unusable one."""
        vendor = os.path.join(ROOT, "usr/share/mios/mios.toml")
        with open(vendor, "rb") as f:
            categories = tomllib.load(f)["ports"]["categories"]
        owner = next(name for name, one in categories.items() if "agent_pipe" in one.get("members", ()))
        with tempfile.TemporaryDirectory() as h, socket.create_server(("127.0.0.1", 0)) as free:
            host, port = os.path.join(h, "host.toml"), free.getsockname()[1]
            with open(host, "w", encoding="utf-8") as f:
                f.write(f"[ports.categories.{owner}]\nbase = 65536\n")
            env = {k: v for k, v in os.environ.items() if k in ("PATH", "MIOS_NATIVE_BIN_DIR")}
            env.update(HOME=h, MIOS_TOML=vendor, MIOS_HOST_TOML=host, MIOS_MCP_TOOLS_CACHE=os.path.join(h, "tools"))
            for how in ([], ["--http", f"--port={port}"]):
                r = subprocess.run([os.path.join(ROOT, "tools/lib/native.sh"), "mios-agent-relay", "run", "mios-mcp-server",
                                    *how], stdin=subprocess.DEVNULL, capture_output=True, text=True, env=env, timeout=60)
                self.assertNotEqual(r.returncode, 0, how)
                self.assertIn("[ports].agent_pipe is missing or invalid", r.stderr, how)

    def test_devcontainer_starts_gateway_on_ssot_ports(self):
        s = read(FILES[1])
        self.assertIn("mios-mcp-server --http", s)
        self.assertIn("mios-agent-pipe-dev\" start", s)


if __name__ == "__main__":
    unittest.main()
