#!/usr/bin/env python3
"""Task 3806: serve route proto/path defaults are declared once ([tailscale.serve.defaults])."""
import importlib.machinery, importlib.util, os, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SYNC = os.path.join(ROOT, "usr/libexec/mios/mios-tailscale-sync")
TOML = os.path.join(ROOT, "usr/share/mios/mios.toml")


def _load():
    loader = importlib.machinery.SourceFileLoader("mios_ts_sync_3806", SYNC)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _data(routes, defaults=None):
    serve = {"enabled": True, "routes": routes}
    if defaults is not None:
        serve["defaults"] = defaults
    return {"network": {"loopback": "127.0.0.1"}, "ports": {"forge_http": 3000, "tailnet_https": 443,
            "forge_ssh": 2222}, "tailscale": {"serve": serve}}


class Defaults(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.mod = _load()
        with open(TOML, "rb") as f:
            cls.serve = tomllib.load(f)["tailscale"]["serve"]

    def test_ssot_declares_defaults_once(self):
        self.assertEqual(self.serve["defaults"], {"proto": "https", "path": "/"})
        for name in ("agent_share", "code_server", "forge_http", "portal", "ttyd_bash"):
            self.assertNotIn("proto", self.serve["routes"][name], name)
        self.assertEqual(self.serve["routes"]["forge_ssh"]["proto"], "tcp")

    def test_route_falls_back_to_defaults(self):
        d = _data({"forge_http": {"enabled": True, "upstream": "forge_http"}}, {"proto": "https", "path": "/"})
        routes, errors = self.mod.render_routes(d)
        self.assertEqual(errors, [])
        self.assertEqual((routes[0]["proto"], routes[0]["path"]), ("https", "/"))

    def test_own_value_beats_default(self):
        d = _data({"forge_ssh": {"enabled": True, "proto": "tcp", "upstream": "forge_ssh"}},
                  {"proto": "https", "path": "/"})
        routes, errors = self.mod.render_routes(d)
        self.assertEqual((errors, routes[0]["proto"], routes[0]["path"]), ([], "tcp", ""))

    def test_validation_kept_without_defaults(self):
        routes, errors = self.mod.render_routes(_data({"forge_http": {"enabled": True, "upstream": "forge_http"}}))
        self.assertEqual(routes, [])
        self.assertIn("proto must be https|tcp", errors[0])

    def test_bad_default_is_still_rejected(self):
        d = _data({"forge_http": {"enabled": True, "upstream": "forge_http"}}, {"proto": "ftp", "path": "/"})
        routes, errors = self.mod.render_routes(d)
        self.assertEqual(routes, [])
        self.assertTrue(errors)
        d = _data({"forge_http": {"enabled": True, "upstream": "forge_http"}}, {"proto": "https", "path": "x"})
        self.assertTrue(self.mod.render_routes(d)[1])

    def test_shipped_routes_all_render(self):
        with open(TOML, "rb") as f:
            full = tomllib.load(f)
        for r in full["tailscale"]["serve"]["routes"].values():
            r["enabled"] = True
        full["tailscale"]["serve"]["enabled"] = True
        routes, errors = self.mod.render_routes(full)
        self.assertFalse([e for e in errors if "proto must" in e], errors)
        self.assertIn("portal", {r["name"] for r in routes})


if __name__ == "__main__":
    unittest.main()
