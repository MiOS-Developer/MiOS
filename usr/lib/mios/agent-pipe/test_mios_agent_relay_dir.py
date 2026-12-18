# AI-hint: The agent relay keeps its state in a writable directory.
# AI-related: /usr/libexec/mios/mios-mcp-server, /usr/share/mios/mios.toml [mcp.agents]
"""The agent relay must keep state where it can write.

A hardened mios-mcp.service sees the caller's ~/.local/state read-only. When the
relay directory already exists there, mkdir(exist_ok=True) succeeds, so only a
real write probe tells the relay to fall back to /var/lib/mios/mcp. Without it
mios_agent_list and mios_agent_register fail with "Read-only file system".
"""
import errno
import importlib.machinery
import importlib.util
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
RELAY = ROOT / "usr/libexec/mios/mios-mcp-server"
os.environ["MIOS_TOML"] = str(ROOT / "usr/share/mios/mios.toml")
os.environ["MIOS_RESOLVER_NATIVE"] = "0"


def load_relay():
    loader = importlib.machinery.SourceFileLoader("mios_mcp_relay_dir", str(RELAY))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


relay = load_relay()


class TestAgentRelayDirectory(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        base = Path(self.tmp.name)
        self.state_home = base / "state"
        self.mcp_root = base / "mcp"
        self.env = patch.dict(os.environ, {
            "XDG_STATE_HOME": str(self.state_home),
            "MIOS_MCP_STATE_DIR": str(self.mcp_root),
        })
        self.env.start()
        os.environ.pop("MIOS_AGENT_RELAY_STATE", None)
        self.relative = Path(relay.mios_toml.load_merged()["mcp"]["agents"]["state_directory"])
        self.primary = self.state_home / self.relative
        self.fallback = self.mcp_root / self.relative

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def _read_only(self, *blocked):
        real = tempfile.mkstemp

        def mkstemp(*args, **kwargs):
            if Path(kwargs.get("dir", "")) in blocked:
                raise OSError(errno.EROFS, "Read-only file system")
            return real(*args, **kwargs)
        return patch.object(relay.tempfile, "mkstemp", mkstemp)

    def test_writable_primary_is_used(self):
        self.assertEqual(relay._agent_relay_directory(), self.primary)
        self.assertEqual(list(self.primary.iterdir()), [], "write probe must not be left behind")

    def test_existing_read_only_primary_falls_back(self):
        self.primary.mkdir(parents=True)
        with self._read_only(self.primary):
            self.assertEqual(relay._agent_relay_directory(), self.fallback)
        self.assertTrue(self.fallback.is_dir())

    def test_both_read_only_keeps_primary(self):
        self.primary.mkdir(parents=True)
        with self._read_only(self.primary, self.fallback):
            self.assertEqual(relay._agent_relay_directory(), self.primary)


if __name__ == "__main__":
    unittest.main()
