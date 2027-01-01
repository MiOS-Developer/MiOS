#!/usr/bin/env python3
# AI-hint: Standalone assert-script unit test for mios_routing (refactor R2 ROUTING-layer extraction). Pure stdlib, no server.py/DB/network/pytest.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Unit tests for mios_routing (refactor R2)."""

import sys
import os
sys.path.insert(0, "/usr/lib/mios")
sys.path.insert(0, os.path.abspath(os.path.join(os.path.dirname(__file__), "..")))
import tempfile

import mios_routing as r

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

_TOML = """
[routing]
router_enable = true
launch_filler_phrases = ["for me", "on my desktop", "please"]
remember_trigger_phrases = ["Remember That", "note that"]
web_search_trigger_phrases = ["search for"]

[routing.domains.web]
desc = "web research"
verbs = ["web_search", "web_scrape", "crawl", "web_extract"]
"""

def _write_toml():
    fd, path = tempfile.mkstemp(suffix=".toml")
    with os.fdopen(fd, "w", encoding="utf-8") as f:
        f.write(_TOML)
    os.environ["MIOS_TOML"] = path
    return path

def t_load_phrases():
    fillers = r._load_routing_phrases("launch_filler_phrases")
    check("phrases longest-first", fillers[0] == "on my desktop", str(fillers))
    check("phrases complete", set(fillers) == {"on my desktop", "for me", "please"},
          str(fillers))
    remember = r._load_routing_phrases("remember_trigger_phrases")
    check("phrases lowercased", "remember that" in remember and "note that" in remember,
          str(remember))
    check("missing key -> []", r._load_routing_phrases("does_not_exist") == [])
    check("launch_fillers loader", r._load_launch_fillers() == fillers)

def t_load_domains():
    domains, enable = r._load_routing_domains()
    check("router_enable parsed", enable is True)
    check("domain desc parsed", domains.get("web", {}).get("desc") == "web research",
          str(domains))
    check("domain verbs parsed",
          domains.get("web", {}).get("verbs") == ["web_search", "web_scrape", "crawl", "web_extract"],
          str(domains))

def t_deterministic_route():
    r.configure(
        compound_action_alt="type|write",
        fastpath_verbs=frozenset({"open_app", "pc_type", "schedule", "remember"}),
        launch_triggers=frozenset({"open"}),
        launch_fillers=["on my desktop", "for me", "please"],
        launch_lead_words=frozenset({"the", "my"}),
        launch_trail_words=frozenset({"app", "application"}),
    )
    o = r._deterministic_action_route("open notepad")
    check("open -> open_app", o == {"intent": "dispatch", "tool": "open_app",
                                    "args": {"name": "notepad"}, "_deterministic": True},
          str(o))
    o2 = r._deterministic_action_route("open the calculator app")
    check("lead/trail stripped", o2 and o2["args"]["name"] == "calculator", str(o2))
    o3 = r._deterministic_action_route("open spotify for me")
    check("filler stripped", o3 and o3["args"]["name"] == "spotify", str(o3))
    p = r._deterministic_action_route("type 'hello world'")
    check("type -> pc_type", p == {"intent": "dispatch", "tool": "pc_type",
                                   "args": {"text": "hello world"}, "_deterministic": True},
          str(p))
    check("question -> None", r._deterministic_action_route("what is the weather?") is None)
    check("non-trigger -> None", r._deterministic_action_route("tell me a story") is None)
    check("compound -> None",
          r._deterministic_action_route("open notepad and type hello") is None)
    uri_ok = r._deterministic_action_route("open mycustomscheme://action/1")
    check("non-http protocol URI -> open_app",
          uri_ok == {"intent": "dispatch", "tool": "open_app",
                     "args": {"name": "mycustomscheme://action/1"}, "_deterministic": True},
          str(uri_ok))
    for web_or_unsafe in (
        "open https://example.com",
        "open http://localhost:8200",
        "open file:///etc/passwd",
        "open javascript:alert(1)",
    ):
        check(f"web/unsafe URI declined -> None ({web_or_unsafe})",
              r._deterministic_action_route(web_or_unsafe) is None)

def t_unicode_dash_and_followup_phrases():
    r.configure(
        fastpath_verbs=frozenset({"open_app", "pc_type"}),
        launch_triggers=frozenset({"open", "launch"}),
        launch_fillers=["for me", "please"],
        launch_lead_words=frozenset({"the", "my"}),
        launch_trail_words=frozenset({"app"}),
        launch_followup_phrases=["didn't open", "nothing happened"],
        launch_retry_phrases=["try again", "launch and verify"],
    )
    for dash in ("\u2010", "\u2011", "\u2013", "\u2014", "\u2212"):
        res = r._deterministic_action_route(f"open dark{dash}theme editor for me")
        check(f"unicode dash normalized ({dash!r})",
              res and res["args"]["name"] == "dark-theme editor", str(res))
    attempt = {"verb": "open_app", "target_name": "fixture-app", "args": {"name": "fixture-app"}, "status": "dispatched_unconfirmed"}
    ret_retry = r.match_launch_followup("try again", attempt)
    check("retry phrase routes back to last attempt",
          ret_retry and ret_retry["intent"] == "dispatch" and ret_retry["tool"] == "open_app"
          and ret_retry["args"]["name"] == "fixture-app" and ret_retry["followup_kind"] == "retry",
          str(ret_retry))
    ret_status = r.match_launch_followup("nothing happened?", attempt)
    check("followup phrase routes to agent status check",
          ret_status and ret_status["intent"] == "agent" and ret_status["followup_kind"] == "status",
          str(ret_status))
    check("no prior attempt -> match_launch_followup is None",
          r.match_launch_followup("try again", None) is None)
    check("unrelated chat -> match_launch_followup is None",
          r.match_launch_followup("what is the capital of France", attempt) is None)
    r.configure(
        launch_retry_phrases=["retry", "re-launch", "try again", "launch and verify"],
        launch_followup_exclude_phrases=["explain", "what is", "mean", "means"],
    )
    ret_curly = r.match_launch_followup("it didn\u2019t open", attempt)
    check("curly apostrophe normalized for launch followup",
          ret_curly and ret_curly["intent"] == "agent" and ret_curly["followup_kind"] == "status",
          str(ret_curly))
    check("question containing retry does not hijack to open_app",
          r.match_launch_followup("can you explain what retry means in TCP?", attempt) is None)
    check("prose explanation containing retry does not hijack to open_app",
          r.match_launch_followup("can you explain what retry means in TCP", attempt) is None)
    ret_relaunch = r.match_launch_followup("re\u2011launch", attempt)
    check("unicode dash relaunch matches retry",
          ret_relaunch and ret_relaunch["intent"] == "dispatch" and ret_relaunch["followup_kind"] == "retry",
          str(ret_relaunch))

def main():
    # The folded route-parity suite runs next and imports server against the
    # real mios.toml, so the fixture must not outlive these checks.
    saved_environment = dict(os.environ)
    path = _write_toml()
    os.environ.update(MIOS_VENDOR_TOML=path, MIOS_VENDOR_TOML_D=path + ".vendor.d",
        MIOS_HOST_TOML=path + ".host", MIOS_HOST_TOML_D=path + ".host.d",
        MIOS_USER_TOML=path + ".user", MIOS_USER_TOML_D=path + ".user.d")
    try:
        t_load_phrases()
        t_load_domains()
        t_deterministic_route()
        t_unicode_dash_and_followup_phrases()
    finally:
        os.unlink(path)
        os.environ.clear()
        os.environ.update(saved_environment)
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0



# ==============================================================================
# Consolidated from test_mios_approutes.py (task_1006)
# ==============================================================================
# AI-hint: server.py builds a real FastAPI application with routes, and names no module of this repo that is missing.
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
import os
import sys
import types
import unittest

def _is_repo_module(name: str) -> bool:
    """True when a missing module is one THIS repo ships, so its absence is a
    code defect rather than an uninstalled third-party dependency."""
    head = (name or "").split(".")[0]
    if not head:
        return False
    here = os.path.dirname(os.path.abspath(__file__))
    return (head.startswith("mios")
            and (os.path.isdir(os.path.join(here, head))
                 or os.path.isfile(os.path.join(here, head + ".py"))))

def _install_websockets_stub():
    """Insert a no-op stand-in for the ONE heavy dependency this gate does not require
    installed (``websockets``), leaving every OTHER runtime dep
    (fastapi/starlette/pydantic/uvicorn/httpx) as the REAL package so ``server.app`` is
    a genuine FastAPI instance. server.py imports a handful of websockets submodules at
    module load for its portal terminal proxy; an empty module satisfies the import
    without a live client (no route is exercised at import time -- daemons start in the
    FastAPI lifespan, not at import). ``setdefault`` leaves a real websockets in place
    when one IS installed."""
    ws = types.ModuleType("websockets")
    wse = types.ModuleType("websockets.exceptions")
    wse.ConnectionClosed = type("ConnectionClosed", (Exception,), {})
    ws.exceptions = wse
    sys.modules.setdefault("websockets", ws)
    sys.modules.setdefault("websockets.exceptions", wse)
    for sub in ("legacy", "legacy.client", "client", "sync", "sync.client",
                "asyncio", "asyncio.client"):
        sys.modules.setdefault("websockets." + sub, types.ModuleType("websockets." + sub))

def _repo_root():
    """Repo root = four levels up from this file (usr/lib/mios/agent-pipe/), the SAME
    anchor test_server_import._resolve_toml uses, so the vendor toml is
    found relative to the checkout on any host (no absolute path baked in)."""
    here = os.path.dirname(os.path.abspath(__file__))
    return os.path.abspath(os.path.join(here, "..", "..", "..", ".."))

def _resolve_mios_toml():
    """Point MIOS_TOML at the real vendor mios.toml before importing server, reusing
    test_server_import._resolve_toml when that sibling import gate is present so the
    resolution stays single-sourced; degrade to the same relative resolution when it is
    not. server.py turns into a crashing None-logger if the toml is unresolved, so this
    must run before ``import server``."""
    try:
        from test_server_import import _resolve_toml
    except Exception:  # noqa: BLE001 -- sibling gate absent on a partial checkout
        toml = os.path.join(_repo_root(), "usr", "share", "mios", "mios.toml")
        if "MIOS_TOML" not in os.environ and os.path.isfile(toml):
            os.environ["MIOS_TOML"] = toml
        return
    _resolve_toml()

class TestRealApp(unittest.TestCase):
    """The app server.py builds is a real FastAPI application with routes. Which routes are served is
    the Rust server's matter: its crate's tests and check_surface_parity compare them."""

    app = None
    fastapi = None

    @classmethod
    def setUpClass(cls):
        try:
            import fastapi
        except Exception as exc:  # noqa: BLE001 -- web stack absent on a bare checkout
            raise unittest.SkipTest(f"fastapi unavailable: {exc!r}")
        _resolve_mios_toml()
        _install_websockets_stub()
        try:
            import server
        except ModuleNotFoundError as exc:  # a third-party dep is absent -> environmental skip
            if _is_repo_module(getattr(exc, "name", "") or ""):
                raise AssertionError(
                    f"server.py imports a REPO module that does not exist: {exc!r}"
                ) from exc
            raise unittest.SkipTest(f"server import needs a dependency absent here: {exc!r}")
        except (ImportError, NameError, AttributeError) as exc:
            # NOT environmental. An ImportError naming a symbol, or a
            # module-scope NameError, means server.py references something the
            # repo does not define -- the service cannot start. Skipping that
            # made this gate vacuous while agent-pipe was unimportable.
            raise AssertionError(f"server.py is unimportable (repo defect): {exc!r}") from exc
        cls.fastapi = fastapi
        cls.app = server.app

    def test_app_is_real_fastapi(self):
        """The gate must not silently pass against a stubbed app: server.app is a
        genuine fastapi.FastAPI instance whose class lives in the real fastapi package,
        never a test double."""
        app = self.app
        self.assertIsInstance(app, self.fastapi.FastAPI)
        self.assertEqual(type(app).__module__.split(".")[0], self.fastapi.__name__)
        self.assertTrue(app.routes, "real app exposes a non-empty route table")

def _run_extra_approutes():
    import os
    _saved_env = dict(os.environ)
    try:
        import unittest
        suite = unittest.TestSuite()
        suite.addTests(unittest.defaultTestLoader.loadTestsFromTestCase(TestRealApp))
        res = unittest.TextTestRunner().run(suite)
        return 0 if res.wasSuccessful() else 1
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



def _run_all_folded_routing_suites():
    rc = _run_extra_approutes()
    if rc not in (None, 0):
        import sys
        sys.exit(f"Folded test suite failed: exit code {rc}")

if __name__ == "__main__":
    import sys
    _rc_main = main()
    _run_all_folded_routing_suites()
    sys.exit(_rc_main)
