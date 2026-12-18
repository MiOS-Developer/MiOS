# AI-hint: task 1771 -- Portal config handlers live in routing/portal_config.py, portal.py is under the ceiling and off the oversize allowlist, and a malformed config write is refused with 422 naming the field and its line.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, usr/lib/mios/agent-pipe/mios_pipe/routing/portal_config.py, usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py
import pathlib
import sys
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
PIPE = ROOT / "usr/lib/mios/agent-pipe"
ROUTING = PIPE / "mios_pipe/routing"
LIMIT = 800


def _lines(p):
    return len(p.read_text(encoding="utf-8").splitlines())


class PortalSplit(unittest.TestCase):
    def test_config_module_exists_and_both_files_under_ceiling(self):
        cfg = ROUTING / "portal_config.py"
        self.assertTrue(cfg.is_file(), "portal_config.py missing")
        self.assertLess(_lines(ROUTING / "portal.py"), LIMIT)
        self.assertLess(_lines(cfg), LIMIT)

    def test_config_handlers_moved_out_of_portal(self):
        cfg = (ROUTING / "portal_config.py").read_text(encoding="utf-8") if (ROUTING / "portal_config.py").is_file() else ""
        self.assertIn("/portal/config", cfg)
        self.assertNotIn('"/portal/config")', (ROUTING / "portal.py").read_text(encoding="utf-8"))

    def test_oversize_allowlist_entry_removed(self):
        toml = (ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8")
        self.assertNotIn('"mios_pipe/routing/portal.py"', toml)


class MalformedWrite(unittest.TestCase):
    LIVE = {"identity": {"mios_user": "mios"}, "ports": {"a": 1}, "ai": {"enabled": True, "n": 3}}

    def setUp(self):
        sys.path.insert(0, str(PIPE))
        from mios_pipe.kernel import config
        self.config = config

    def _errors(self, text):
        return self.config.config_field_errors(text, self.LIVE)

    def test_bad_port_is_rejected_with_field_span(self):
        e = self._errors('[identity]\nmios_user = "mios"\n[ports]\nhermes = "x"\n')
        self.assertEqual([(x["field"], x["line"]) for x in e], [("ports.hermes", 4)])

    def test_port_out_of_range(self):
        e = self._errors('[ports]\na = 70000\n')
        self.assertEqual((e[0]["field"], e[0]["line"]), ("ports.a", 2))

    def test_identity_type_is_rejected_with_span(self):
        e = self._errors('[identity]\nmios_user = 5\n')
        self.assertEqual((e[0]["field"], e[0]["line"]), ("identity.mios_user", 2))

    def test_type_change_against_live_value_is_rejected(self):
        e = self._errors('[ai]\nenabled = "yes"\nn = 4\n')
        self.assertEqual([(x["field"], x["line"]) for x in e], [("ai.enabled", 2)])

    def test_valid_write_passes(self):
        self.assertEqual(self._errors('[identity]\nmios_user = "mios"\n[ports]\na = 8\n[ai]\nenabled = false\n'), [])


try:
    import fastapi  # noqa: F401
except ImportError:
    fastapi = None


@unittest.skipUnless(fastapi, "fastapi is not installed on this host; the head runs this in the agent-pipe environment")
class PortalReturns422(unittest.TestCase):
    def test_post_returns_422_with_fields(self):
        sys.path.insert(0, str(PIPE))
        import asyncio
        from types import SimpleNamespace
        from mios_pipe.routing import portal_config as pc, portal
        portal._portal_authed = lambda r: True
        body = b'[identity]\nmios_user = "mios"\n[ports]\nhermes = "x"\n'

        async def rd():
            return body
        req = SimpleNamespace(headers={"content-type": "text/plain"}, body=rd)
        res = asyncio.run(pc.post_portal_config(req, SimpleNamespace(add_task=lambda *a, **k: None)))
        self.assertEqual(res.status_code, 422)
        import json
        data = json.loads(res.body)
        self.assertEqual(data["fields"][0]["field"], "ports.hermes")
        self.assertEqual(data["fields"][0]["line"], 4)


if __name__ == "__main__":
    unittest.main()
