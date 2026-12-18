#!/usr/bin/env python3
"""task 3583: [headscale].server_url / listen_addr derive from [metal.mesh] + [ports]."""
import copy, importlib.machinery, importlib.util, os, sys, tomllib, unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LIBEXEC = os.path.join(ROOT, "usr/libexec/mios")
sys.path.insert(0, LIBEXEC)


def _load(name):
    path = os.path.join(LIBEXEC, name)
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


with open(os.path.join(ROOT, "usr/share/mios/mios.toml"), "rb") as f:
    DATA = tomllib.load(f)
FB = _load("mios-headscale-firstboot")
TS = _load("mios-tailscale-sync")


def _yaml_value(text, key):
    return next(l.split(": ", 1)[1] for l in text.splitlines() if l.startswith(key + ": "))


class HeadscaleDerive(unittest.TestCase):
    def test_no_literals_in_headscale_table(self):
        hs = DATA["headscale"]
        for k, v in hs.items():
            self.assertNotIn("8085", str(v), k)
            self.assertNotIn("mesh.mios.local", str(v), k)
        self.assertNotIn("server_url", hs)
        self.assertNotIn("listen_addr", hs)

    def test_rendered_follows_ports_and_domain(self):
        d = copy.deepcopy(DATA)
        d["ports"]["headscale"] = 9123
        d["metal"]["mesh"]["headscale_domain"] = "tail.example.test"
        y = FB._build_config_yaml(d)
        self.assertEqual(_yaml_value(y, "server_url"), "http://control.tail.example.test:9123")
        self.assertEqual(_yaml_value(y, "listen_addr"), "0.0.0.0:9123")

    def test_default_render_uses_ssot_port(self):
        y = FB._build_config_yaml(DATA)
        self.assertIn(":%d" % DATA["ports"]["headscale"], _yaml_value(y, "listen_addr"))

    def test_explicit_override_wins(self):
        d = copy.deepcopy(DATA)
        d["headscale"]["server_url"] = "https://hs.example.test"
        d["headscale"]["listen_addr"] = "127.0.0.1:1"
        y = FB._build_config_yaml(d)
        self.assertEqual(_yaml_value(y, "server_url"), "https://hs.example.test")
        self.assertEqual(_yaml_value(y, "listen_addr"), "127.0.0.1:1")

    def test_tailscale_login_server_derived(self):
        d = copy.deepcopy(DATA)
        d["headscale"]["enabled"] = True
        d["ports"]["headscale"] = 9123
        d["tailscale"]["login_server"] = ""
        self.assertEqual(TS._load_config(d)["login_server"],
                         "http://control.%s:9123" % d["metal"]["mesh"]["headscale_domain"])
        d["headscale"]["enabled"] = False  # negative: disabled -> no login server
        self.assertEqual(TS._load_config(d)["login_server"], "")


if __name__ == "__main__":
    unittest.main()
