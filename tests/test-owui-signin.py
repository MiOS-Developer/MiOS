#!/usr/bin/env python3
# AI-hint: Checks that the shipped configuration puts Open WebUI on loopback behind mios-owui-signin and leads its shared tailnet name to that program's listener. The program itself is tested in its Rust module.
# AI-related: src/mios-rs/mios-runtime/src/port/mios_owui_signin.rs, usr/share/mios/mios.toml
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DATA = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))


class ShippedConfiguration(unittest.TestCase):
    def test_open_webui_itself_listens_on_loopback_behind_the_sign_in(self):
        container = DATA["containers"]["mios-open-webui"]["Container"]
        env = container["Environment"]
        self.assertIn("HOST=${MIOS_NETWORK_LOOPBACK}", env)
        self.assertIn("PORT=${MIOS_PORTS_OPEN_WEBUI_APP:-8230}", env)
        self.assertIn("DEFAULT_USER_ROLE=${MIOS_OWUI_ACCOUNTS_DEFAULT_ROLE}", env)
        self.assertIn("ENABLE_SIGNUP=False", env)
        self.assertIn("/etc/mios/secrets/open-webui-signin.env", container["EnvironmentFile"])
        self.assertIn("open_webui_app", DATA["ports"]["categories"]["webui"]["members"])
        unit = DATA["units"]["mios-owui-signin.service"]["Service"]
        self.assertEqual(unit["LoadCredential"], "open-webui-signin:/etc/mios/secrets/open-webui-signin.env")
        self.assertEqual(unit["DynamicUser"], "yes")
        quadlet = (ROOT / "usr/share/containers/systemd/mios-open-webui.container").read_text(encoding="utf-8")
        self.assertIn("Environment=HOST=127.0.0.1", quadlet)
        self.assertIn("EnvironmentFile=/etc/mios/secrets/open-webui-signin.env", quadlet)
        self.assertNotIn("DEFAULT_USER_ROLE=admin", quadlet)

    def test_the_shared_name_leads_to_this_listener(self):
        route = DATA["tailscale"]["serve"]["routes"]["open_webui"]
        self.assertEqual((route["upstream"], route["require_auth"]), ("open_webui_tailnet", True))
        self.assertIn("/", route["auth_probe_paths"])
        self.assertIn("ws:/ws/socket.io/", route["auth_probe_paths"])
        self.assertEqual(DATA["tailscale"]["services"]["open-webui"]["routes"], ["open_webui"])
        self.assertIn("open_webui_tailnet", DATA["ports"]["categories"]["webui"]["members"])
        self.assertIn("open_webui_tailnet", DATA["urls"]["non_addressable"])
        paths = DATA["owui"]["accounts"]["tailnet_portal_paths"]
        self.assertIn("/portal/device", paths, "the sign-in without a password that the person allows")
        # None of the Portal's pages is a path of Open WebUI's own.
        for path in paths:
            self.assertFalse(path.startswith(("/api/", "/ws/", "/ollama/", "/openai/", "/static/")), path)


if __name__ == "__main__":
    unittest.main()
