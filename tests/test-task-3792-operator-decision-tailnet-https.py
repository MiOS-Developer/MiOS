#!/usr/bin/env python3
"""Task 3792: a hand-made handler on the tailnet HTTPS root is replaced by the Portal route."""
import importlib.machinery, importlib.util, pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
def load():
    p = str(ROOT / "usr/libexec/mios/mios-tailscale-sync")
    l = importlib.machinery.SourceFileLoader("mts", p)
    m = importlib.util.module_from_spec(importlib.util.spec_from_loader("mts", l)); l.exec_module(m); return m

DATA = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
class T(unittest.TestCase):
    def routes(self, **kw):
        d = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        d["tailscale"]["serve"].update(kw)
        return load().render_routes(d)[0]
    def portal(self, **kw):
        return [r for r in self.routes(**kw) if r["name"] == "portal"][0]
    def test_ssot_decision(self):
        self.assertIs(DATA["tailscale"]["serve"]["reclaim_root"], True)
        self.assertEqual(DATA["tailscale"]["serve"]["routes"]["portal"]["path"], "/")
    def test_listing_replaced(self):
        m, r = load(), self.portal()
        k = m._rkey(r["proto"], r["port"], "/")
        self.assertEqual([a for a, _ in m.plan_serve([r], {k: "/tmp"}, {})], ["replace"])
    def test_negative_decision_off_leaves_it(self):
        m, r = load(), self.portal(reclaim_root=False)
        k = m._rkey(r["proto"], r["port"], "/")
        self.assertEqual([a for a, _ in m.plan_serve([r], {k: "/tmp"}, {})], ["conflict"])
    def test_negative_non_root_route_never_reclaims(self):
        for r in self.routes():
            if r["path"] != "/":
                self.assertFalse(r.get("reclaim"), r["name"])
if __name__ == "__main__":
    unittest.main()
