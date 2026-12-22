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
TS = _load("mios-tailscale-sync")


class HeadscaleDerive(unittest.TestCase):
    def test_no_literals_in_headscale_table(self):
        hs = DATA["headscale"]
        for k, v in hs.items():
            self.assertNotIn("8085", str(v), k)
            self.assertNotIn("mesh.mios.local", str(v), k)
        self.assertNotIn("server_url", hs)
        self.assertNotIn("listen_addr", hs)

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
