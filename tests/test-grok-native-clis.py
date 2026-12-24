"""Truthful catalog coverage of the pinned Grok and Cursor CLIs; mios-agent-relay's own tests cover their install."""
from pathlib import Path
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]


class GrokNativeTests(unittest.TestCase):
    def test_catalog(self):
        cfg = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        rows = {row["name"]: row for row in cfg["agent_cli"]["tools"]}
        self.assertEqual(rows["grok"]["env"]["GROK_DISABLE_AUTOUPDATER"], "1")
        self.assertEqual(rows["grok"]["env"]["GROK_AGENT_HOST_RUNTIME_DIR"], cfg["agent_cli"]["linux_prefix"] + "/native/grok-" + cfg["agent_cli"]["native_assets"]["grok"]["version"] + "/runtime")
        for name in ("grok", "cursor-agent"):
            row = rows[name]
            self.assertEqual(row["kind"], "native")
            self.assertTrue(row["mcp"])
            self.assertNotIn("worker", row["launch_template"])
            self.assertEqual(row["required_credentials"], [])
            release = cfg["agent_cli"]["native_assets"][name]
            for arch in ("x86_64", "aarch64"):
                self.assertRegex(release[arch]["sha256"], r"^[0-9a-f]{64}$")
                self.assertTrue(release[arch]["url"].startswith("https://"))
            self.assertEqual(cfg["ide"]["agents"]["recipes"][name]["method"], "image")
            self.assertIn(name, {e["agent"] for e in cfg["ide"]["extensions"]["terminal_only"]})
            self.assertEqual(cfg["mcp"]["tmux"]["workspace"]["head"]["prompt_args"][name], ["{prompt}"])

    def test_the_dev_container_reconciles_releases_on_a_reused_core(self):
        shell = (ROOT / "usr/libexec/mios/mios-dev-agents").read_text()
        self.assertIn("--agent-cli --install\nelse", shell)
        self.assertIn("--agent-cli --ensure-native-releases", shell)


if __name__ == "__main__":
    unittest.main()
