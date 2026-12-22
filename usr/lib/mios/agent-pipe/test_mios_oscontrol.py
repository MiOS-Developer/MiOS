#!/usr/bin/env python3
# AI-hint: Offline stdlib test for mios_oscontrol (refactor R9): stubs every sibling (fastapi.responses + mios_sse/mios_jsonsalvage/m...
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md
"""Stub-and-import test for the OS-control window verify + anti-fabrication verdict."""

import sys
import types

_fails = 0

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _install_stubs():
    """Minimal stand-ins for every module mios_oscontrol imports at top level so
    it loads with no 3rd-party deps, network or DB. The pure verify helpers under
    test never call into any of them."""
    fastapi = sys.modules.setdefault("fastapi", types.ModuleType("fastapi"))
    responses = types.ModuleType("fastapi.responses")
    for _c in ("JSONResponse", "StreamingResponse"):
        setattr(responses, _c, type(_c, (), {"__init__": lambda self, *a, **k: None}))
    fastapi.responses = responses
    sys.modules.setdefault("fastapi.responses", responses)

    sse = types.ModuleType("mios_sse")
    for _n in ("_sse_status_phase", "_sse_status", "_sse_chunk", "_sse_done"):
        setattr(sse, _n, lambda *a, **k: b"")
    sys.modules["mios_sse"] = sse

    js = types.ModuleType("mios_jsonsalvage")
    js.loads_lenient = lambda s: {}
    sys.modules["mios_jsonsalvage"] = js

    dci = types.ModuleType("mios_dci")
    dci.DCI_ENABLED = False
    dci.critic_then_maybe_flow = lambda *a, **k: None
    sys.modules["mios_dci"] = dci

    disp = types.ModuleType("mios_dispatch")
    async def _dispatch(*a, **k):
        return {"success": True, "output": "", "exit_code": 0}
    disp.dispatch_mios_verb = _dispatch
    sys.modules["mios_dispatch"] = disp

    verity = types.ModuleType("mios_verity")
    async def _polish(*a, **k):
        return ""
    verity.polish_response = _polish
    sys.modules["mios_verity"] = verity

    know = types.ModuleType("mios_knowledge")
    know._store_knowledge = lambda *a, **k: None
    sys.modules["mios_knowledge"] = know

def main():
    _install_stubs()
    import mios_oscontrol as m

    m.configure(launch_verbs=frozenset({"open_app", "launch_app", "open_url"}),
                os_control_action_verbs=frozenset({"open_app", "close_window"}))

    from mios_pipe.routing import oscontrol_evidence as ev
    evidence = ("_OSCONTROL_ENDPOINTS_CACHE", "_load_oscontrol_endpoints", "_URI_SCHEME_RE", "_UNICODE_DASH_RE",
                "_normalize_target_text", "_execution_target", "_launch_receipt", "_receipt_target",
                "_receipt_has_contradiction", "_is_dispatched_unconfirmed", "_target_snapshot", "_probe_windows",
                "_is_loopback_url", "_should_use_windows_interop", "_window_key", "_window_diff", "_win_titles",
                "_window_delta_text", "_os_target", "_win_hay", "_launch_proc_patterns", "_proc_present",
                "_command_succeeded")
    check("routing/oscontrol_evidence.py holds the evidence helpers and oscontrol re-exports each one",
          all(getattr(m, n) is getattr(ev, n) for n in evidence))

    shell = {"hwnd": 1, "title": "Program Manager", "proc": "explorer"}
    before = {"ok": True, "count": 1, "windows": [shell]}
    opened_win = {"hwnd": 42, "title": "Sample App - Home", "proc": "msrdc"}
    after_opened = {"ok": True, "count": 2, "windows": [shell, opened_win]}
    after_none = {"ok": True, "count": 1, "windows": [shell]}

    d_open = m._window_diff(before, after_opened)
    check("window_diff sees the opened window",
          [w["hwnd"] for w in d_open["opened"]] == [42] and not d_open["closed"],
          str(d_open))
    d_close = m._window_diff(after_opened, before)
    check("window_diff sees the closed window (reverse)",
          [w["hwnd"] for w in d_close["closed"]] == [42] and not d_close["opened"],
          str(d_close))
    check("window_delta_text renders the opened title",
          "Sample App - Home" in m._window_delta_text(d_open)
          and m._window_delta_text(d_open).startswith("opened:"),
          m._window_delta_text(d_open))
    check("window_delta_text reports no change when snapshots match",
          m._window_delta_text(m._window_diff(before, before))
          == "no visible window change detected")

    destination = {"id": "fixture-windows", "platform": "windows",
                   "session_id": "fixture", "backend": "win32"}
    for snapshot in (before, after_opened, after_none):
        snapshot["targets"] = {destination["id"]: destination}
        for window in snapshot["windows"]:
            window["_execution_target_id"] = destination["id"]
    fired = {"success": True, "output": json.dumps(
        {"execution_target": destination}), "exit_code": 0}
    verdict_ok = m._verify_os_action(
        "open_app", {"app": "sample app"}, fired, before, after_opened, d_open)
    check("launch verifies the matching window on its actual session",
          verdict_ok is True)

    d_none = m._window_diff(before, after_none)
    verdict_none = m._verify_os_action(
        "open_app", {"app": "sample app"}, fired, before, after_none, d_none)
    check("launch that fired but opened NO window verifies FALSE (anti-fabrication)",
          verdict_none is False,
          "exit-0 fire must NOT be claimed a success without a window")

    blind = {"ok": False, "count": 0, "windows": []}
    verdict_blind = m._verify_os_action(
        "open_app", {"app": "sample app"}, fired, blind, blind,
        m._window_diff(blind, blind))
    check("blind enumeration fails action verification (fail-closed)",
          verdict_blind is False)

    close_res = dict(fired)
    v_close = m._verify_os_action(
        "close_window", {"title": "Sample App"}, close_res,
        after_opened, before, m._window_diff(after_opened, before))
    check("close verifies TRUE when the target window is gone", v_close is True)
    v_close_still = m._verify_os_action(
        "close_window", {"title": "Sample App"}, close_res,
        after_opened, after_opened, m._window_diff(after_opened, after_opened))
    check("close verifies FALSE when the target window is still present",
          v_close_still is False)

    tab_res = {"success": True, "output": '{"success": true, "target": "com.google.ChromeDev", "url": "https://example.com", "summary": "tab-opened-existing"}', "exit_code": 0}
    v_tab = m._verify_os_action(
        "open_url", {"url": "https://example.com"}, tab_res,
        before, after_none, m._window_diff(before, after_none))
    check("tab receipt alone does not verify the destination window", v_tab is False)

    m.configure(
        fastpath_verbs=frozenset({"open_app", "schedule"}),
        verb_catalog={
            "open_app": {"sig": "app", "desc": "Launch an app"},
            "schedule": {"sig": "when, task", "desc": "Schedule a task\nlater"},
        })
    rendered = m._render_os_control_verbs()
    lines = rendered.split("\n")
    check("render emits one line per fast-path verb", len(lines) == 2, rendered)
    check("render sorts verbs (open_app before schedule)",
          lines[0] == "  open_app(app) -- Launch an app", lines[0])
    check("render collapses newlines in the desc",
          lines[1] == "  schedule(when, task) -- Schedule a task later", lines[1])
    m.configure(fastpath_verbs=frozenset())
    check("render is empty when no verbs are registered",
          m._render_os_control_verbs() == "",
          "expected '' for empty _FASTPATH_VERBS")

    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0



# ==============================================================================
# Consolidated from test_mios_launch.py (task_1006)
# ==============================================================================
# AI-hint: Standalone unit test for the deterministic_action_route logic to ensure "open/launch" commands correctly strip filler phrases and map to open_app(n...
# AI-doc: usr/share/doc/mios/manual/agent-pipe.md

import os
import re
import sys

_RESULTS_launch: list = []

def _check_launch(name: str, ok: bool, detail: str = "") -> None:
    _RESULTS_launch.append((name, ok, detail))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

def _load_fillers() -> list:
    """Load the REAL SSOT list the same way server.py `_load_launch_fillers` does."""
    path = os.environ.get("MIOS_TOML", "/usr/share/mios/mios.toml")
    if not os.path.exists(path):
        here = os.path.dirname(os.path.abspath(__file__))
        cand = os.path.join(here, "..", "..", "..", "share", "mios", "mios.toml")
        if os.path.exists(cand):
            path = cand
    try:
        import tomllib
    except ImportError:
        import tomli as tomllib
    with open(path, "rb") as f:
        rt = (tomllib.load(f).get("routing") or {})
    return sorted(
        (str(p).lower().strip() for p in (rt.get("launch_filler_phrases") or []) if str(p).strip()),
        key=len, reverse=True)

_TRIGGERS = {"open", "launch"}

def _extract(user_text: str, fillers: list):
    t = (user_text or "").strip()
    if not t or len(t) > 80 or "?" in t:
        return None
    words = t.split()
    if len(words) < 2:
        return None
    head = words[0].lower().strip(".,:;!\"'")
    if head not in _TRIGGERS:
        return None
    rest = " ".join(words[1:]).strip()
    low = rest.lower()
    changed = True
    while changed and rest:
        changed = False
        for f in fillers:
            if f and low.endswith(f):
                rest = rest[:len(rest) - len(f)].rstrip(" ,.")
                low = rest.lower()
                changed = True
                break
    if not rest or len(rest.split()) > 3:
        return None
    if "://" in rest or re.search(r"\b(in|and|then|with|on|to)\b", low):
        return None
    return rest

def t_ssot() -> None:
    fillers = _load_fillers()
    _check_launch("fillers: SSOT list non-empty", len(fillers) > 0, f"n={len(fillers)}")
    _check_launch("fillers: longest-match-first ordering",
           fillers == sorted(fillers, key=len, reverse=True))
    _check_launch("fillers: 'for me' present (the e2e case)", "for me" in fillers)
    _check_launch("fillers: 'on my desktop' present (the e2e case)", "on my desktop" in fillers)

def t_extraction() -> None:
    fillers = _load_fillers()
    cases = {
        "open notepad": "notepad",                        # bare
        "open notepad for me": "notepad",                 # trailing courtesy stripped (was the bug)
        "open spotify on my desktop for me": "spotify",   # location+courtesy stripped (was the bug)
        "launch discord please": "discord",
        "open file explorer": "file explorer",            # 2-word app preserved
        "open file in editor": None,                      # true compound -> LLM router
        "open the calculator and minimize it": None,      # conjunction -> LLM router
        "open https://example.com": None,                 # url -> LLM router
        "what is open today": None,                       # not a launch -> None
        "open": None,                                     # bare trigger only -> None
    }
    for text, expected in cases.items():
        got = _extract(text, fillers)
        _check_launch(f"extract {text!r} -> {expected!r}", got == expected, f"got={got!r}")

def _main_launch() -> int:
    for t in (t_ssot, t_extraction):
        t()
    passed = sum(1 for _, ok, _ in _RESULTS_launch if ok)
    total = len(_RESULTS_launch)
    print(f"\n{passed}/{total} checks passed")
    return 0 if passed == total else 1


def _run_extra_launch():
    import os
    _saved_env = dict(os.environ)
    try:
        return _main_launch()
    except SystemExit as _e:
        return _e.code if _e.code is not None else 0
    finally:
        os.environ.clear()
        os.environ.update(_saved_env)



# ==============================================================================
# Linux clients: real entrypoints with hermetic HTTP responses and layered SSOT.
# ==============================================================================
import contextlib
import base64
import importlib
import io
import json
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import MagicMock, patch
import urllib.error

_CLIENT_ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(_CLIENT_ROOT / "usr/lib/mios"))
import mios_oscontrol_client as client

_LIVE_CONNECT = None


def setUpModule():
    """Hermeticity guard: every executor call is mocked, so refuse a real
    connection -- a dropped mock fails here instead of reaching a live executor."""
    global _LIVE_CONNECT
    import socket

    def _refuse(self, address, *args, **kwargs):
        raise AssertionError(f"hermetic suite attempted a live connection to {address!r}")

    _LIVE_CONNECT = patch.multiple(socket.socket, connect=_refuse, connect_ex=_refuse)
    _LIVE_CONNECT.start()


def tearDownModule():
    if _LIVE_CONNECT is not None:
        _LIVE_CONNECT.stop()


class ClientContracts(unittest.TestCase):
    def setUp(self):
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.stack.enter_context(patch.dict(os.environ, {"MIOS_OSCONTROL_EXECUTOR": ""}))
        self.config_patch = patch.object(client.mios_toml, "load_merged",
            return_value={"ports": {"oscontrol": 9659}, "os_control": {}})
        self.config = self.config_patch.start()
        self.addCleanup(self.config_patch.stop)

    def test_endpoint_uses_derived_port_without_router_discovery(self):
        with patch.object(subprocess, "check_output", side_effect=AssertionError("router discovery")):
            self.assertEqual(client.executor_endpoint(), "http://127.0.0.1:9659")
            self.config.return_value["os_control"]["executor_endpoint"] = "http://localhost:9660/"
            self.assertEqual(client.executor_endpoint(), "http://localhost:9660")
        with patch.dict(os.environ, {"MIOS_OSCONTROL_EXECUTOR": "http://192.0.2.10:9661"}):
            self.assertEqual(client.executor_endpoint(), "http://192.0.2.10:9661")

    def test_invalid_endpoint_and_port_fail(self):
        for value in (False, 0, 65536, "8950", None):
            self.config.return_value["ports"]["oscontrol"] = value
            with self.subTest(port=value), self.assertRaises(ValueError):
                client.executor_endpoint()
        for value in ("file:///tmp/executor", "http://localhost:0", "http://localhost:70000",
                      "http://user:password@localhost:9659", 'http://localhost:9659/"',
                      "http://localhost:9659/?secret=x"):
            with patch.dict(os.environ, {"MIOS_OSCONTROL_EXECUTOR": value}), self.subTest(url=value), self.assertRaises(ValueError):
                client.executor_endpoint()

    def test_actual_layered_fragments_and_port_allocation(self):
        self.config_patch.stop()
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            vendor, host, user = [directory / name for name in ("vendor.toml", "host.toml", "user.toml")]
            vendor.write_text('[ports.categories.control]\nbase=9650\nstride=1\nmembers=["oscontrol"]\n')
            host.write_text('[ports.categories.control]\nbase=9651\n')
            fragments = directory / "host.d"
            fragments.mkdir()
            (fragments / "99-local.toml").write_text('[ports.categories.control]\nbase=9652\n'
                '[os_control]\nexecutor_transport="windows-interop"\nwindows_interop_user="fixture_actor"\n')
            user.write_text('[os_control]\nexecutor_endpoint="http://localhost:9662"\n')
            empty_fragments = str(directory / "absent")
            with patch.dict(os.environ, {"MIOS_RESOLVER_NATIVE": "0", "MIOS_VENDOR_TOML": str(vendor),
                    "MIOS_HOST_TOML": str(host), "MIOS_USER_TOML": str(user),
                    "MIOS_VENDOR_TOML_D": empty_fragments, "MIOS_HOST_TOML_D": str(fragments),
                    "MIOS_USER_TOML_D": empty_fragments}):
                client.mios_toml.clear_cache()
                self.assertEqual(client.executor_endpoint(), "http://localhost:9662")
                self.assertEqual(client.executor_transport(), "windows-interop")
                self.assertEqual(client.mios_toml.load_merged()["os_control"]["windows_interop_user"], "fixture_actor")
                user.unlink()
                client.mios_toml.clear_cache()
                self.assertEqual(client.executor_endpoint(), "http://127.0.0.1:9652")
            client.mios_toml.clear_cache()

    def test_success_requires_literal_consistent_verdicts(self):
        positive = {"ok": True, "verified": True}
        self.assertEqual(client.require_verdict(positive), positive)
        self.assertEqual(client.require_verdict({"fired": True, "launched": True}, "launched")["launched"], True)
        negative = [{"received": True}, {"status": "ok", "windows": []},
                    {"fired": True, "launched": False}, {"ok": "false"}, {"ok": 1},
                    {"ok": True, "verified": False}, {"ok": True, "success": False},
                    {"ok": True, "fired": False}, {"ok": True, "error": "failed"},
                    {"launched": True, "verdict": {"launched": False}}, [], None]
        for body in negative:
            with self.subTest(body=body), self.assertRaises(ValueError):
                client.require_verdict(body)

    def response(self, body, status=200):
        response = MagicMock(status=status)
        response.__enter__.return_value = response
        response.read.return_value = body if isinstance(body, bytes) else json.dumps(body).encode()
        return response

    def test_http_errors_and_malformed_bodies_never_become_success(self):
        failure = urllib.error.HTTPError("http://localhost/test", 500, "failure", {}, io.BytesIO(b'{"ok":true}'))
        with patch.object(client.urllib.request, "urlopen", side_effect=failure), self.assertRaises(urllib.error.HTTPError):
            client.request_json("http://localhost/test")
        for reply in (self.response({"ok": True}, status=500), self.response(b"not-json"),
                      self.response({"received": True}), self.response({"ok": "false"})):
            with patch.object(client.urllib.request, "urlopen", return_value=reply), self.assertRaises(ValueError):
                client.request_json("http://localhost/test")

    def interop_response(self, body=None, status=200, returncode=0, stdout=None):
        if stdout is None:
            stdout = json.dumps({"status": status, "body": json.dumps(body)})
        return subprocess.CompletedProcess([], returncode, stdout, "private executor diagnostic")

    def test_transport_is_explicit_http_default_and_rejects_unknown_values(self):
        with patch.object(client.subprocess, "run", side_effect=AssertionError("unexpected interop")), \
                patch.object(client.urllib.request, "urlopen", return_value=self.response({"ok": True})):
            self.assertEqual(client.request_json("http://localhost/test"), {"ok": True})
        for value in ("auto", "ssh", "", None, False, []):
            self.config.return_value["os_control"]["executor_transport"] = value
            with self.subTest(value=value), patch.object(client.subprocess, "run") as run, \
                    patch.object(client.urllib.request, "urlopen") as http, self.assertRaises(ValueError):
                client.request_json("http://localhost/test")
            run.assert_not_called()
            http.assert_not_called()

    def test_interop_data_is_stdin_json_not_executable_program_or_argv(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        payload = {"app": "Milady'; $(Get-Item env:PATH); `\né🪷", "args": "a\\b\"c"}
        with patch.dict(os.environ, {"MIOS_WINDOWS_PWSH": "/mnt/c/Program Files/PowerShell/pwsh.exe"}), \
                patch.object(client.subprocess, "run", return_value=self.interop_response({"launched": True})) as run, \
                patch.object(client.urllib.request, "urlopen", side_effect=AssertionError("Linux HTTP used")):
            self.assertEqual(client.request_json("http://127.0.0.1:9659/launch", "POST", payload,
                                                timeout=45, required="launched"), {"launched": True})
        argv = run.call_args.args[0]
        self.assertEqual(argv[:-1], ["/mnt/c/Program Files/PowerShell/pwsh.exe", "-NoLogo", "-NoProfile",
                                    "-NonInteractive", "-WindowStyle", "Hidden", "-EncodedCommand"])
        program = base64.b64decode(argv[-1]).decode("utf-16le")
        self.assertNotIn(payload["app"], program)
        self.assertNotIn("9659", program)
        request = json.loads(run.call_args.kwargs["input"])
        self.assertEqual(json.loads(request["body"]), payload)
        self.assertEqual((request["url"], request["method"], request["timeout_ms"]),
                         ("http://127.0.0.1:9659/launch", "POST", 45000))
        self.assertEqual(run.call_args.kwargs["timeout"], 45)
        self.assertFalse(run.call_args.kwargs["shell"])

    def test_interop_accepts_only_loopback_urls_before_spawning(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for url in ("http://localhost:9659/health", "http://127.0.0.1:9659/windows",
                    "http://[::1]:9659/health"):
            with self.subTest(url=url), patch.object(client.subprocess, "run",
                    return_value=self.interop_response({"ok": True})) as run:
                self.assertEqual(client.request_json(url), {"ok": True})
                self.assertIsNone(json.loads(run.call_args.kwargs["input"])["body"])
        for url in ("http://192.0.2.1:9659/", "http://localhost.example/", "http://2130706433/",
                    "file:///etc/passwd", "http://user:secret@localhost/", "http://localhost/#secret",
                    "http://localhost:70000/", "http://localhost:0/", "http://localhost/\nsecret",
                    "http://localhost/\"", "http://localhost\\example/", "https://example.test/"):
            with self.subTest(url=url), patch.object(client.subprocess, "run") as run, self.assertRaises(ValueError):
                client.request_json(url)
            run.assert_not_called()

    def test_interop_explicit_nonroot_actor_preserves_program_and_stdin(self):
        import types
        self.config.return_value["os_control"].update(
            executor_transport="windows-interop", windows_interop_user="fixture_actor")
        payload = {"app": "é🪷'; $(Get-Item env:PATH); `\n", "args": "a\\b"}
        # The caller cannot run the drvfs binary itself and the named account can, so the actor runs it.
        with patch("pwd.getpwnam", return_value=types.SimpleNamespace(pw_uid=1991, pw_name="fixture_actor")) as lookup, \
                patch.object(client.os, "geteuid", return_value=2000), \
                patch.object(client.os, "access", return_value=False), \
                patch.object(client, "_account_can_execute", return_value=True), \
                patch.dict(os.environ, {"MIOS_WINDOWS_PWSH": "/mnt/c/Program Files/PowerShell/pwsh.exe"}), \
                patch.object(client.subprocess, "run", return_value=self.interop_response({"launched": True})) as run, \
                patch.object(client.urllib.request, "urlopen", side_effect=AssertionError("Linux HTTP used")):
            self.assertEqual(client.request_json("http://localhost:9659/launch", "POST", payload,
                timeout=17, required="launched"), {"launched": True})
        lookup.assert_called_once_with("fixture_actor")
        run.assert_called_once()
        self.assertEqual(run.call_args.args[0], ["sudo", "-n", "-u", "fixture_actor", "--",
            "/mnt/c/Program Files/PowerShell/pwsh.exe", "-NoLogo", "-NoProfile", "-NonInteractive",
            "-WindowStyle", "Hidden", "-EncodedCommand", client._WINDOWS_HTTP_COMMAND])
        request = json.loads(run.call_args.kwargs["input"])
        self.assertEqual(json.loads(request["body"]), payload)
        self.assertEqual(request["timeout_ms"], 17000)
        self.assertEqual(run.call_args.kwargs["encoding"], "utf-8")
        self.assertFalse(run.call_args.kwargs["shell"])
        self.assertEqual(run.call_args.kwargs["timeout"], 17)

    def test_interop_empty_or_same_actor_never_uses_sudo(self):
        import types
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for user in ("", "fixture_actor"):
            self.config.return_value["os_control"]["windows_interop_user"] = user
            with self.subTest(user=user), \
                    patch("pwd.getpwnam", return_value=types.SimpleNamespace(pw_uid=1991, pw_name="fixture_actor")) as lookup, \
                    patch.object(client.os, "geteuid", return_value=1991), \
                    patch.object(client.os, "access", return_value=False), \
                    patch.object(client.subprocess, "run", return_value=self.interop_response({"ok": True})) as run:
                client.request_json("http://localhost/health", required="ok")
            self.assertNotEqual(run.call_args.args[0][0], "sudo")
            if user:
                lookup.assert_called_once_with(user)
            else:
                lookup.assert_not_called()
        # The optional Windows actor has no effect on the default HTTP path.
        self.config.return_value["os_control"].update(executor_transport="http", windows_interop_user="root")
        with patch("pwd.getpwnam", side_effect=AssertionError("actor lookup for HTTP")), \
                patch.object(client.subprocess, "run", side_effect=AssertionError("interop for HTTP")), \
                patch.object(client.urllib.request, "urlopen", return_value=self.response({"ok": True})):
            self.assertEqual(client.request_json("http://localhost/health"), {"ok": True})

    def test_interop_rejects_root_unknown_or_invalid_actor_before_process(self):
        import types
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for user in ("root", "root_alias", "missing_account", "-u", "#0", "0", " account", "a b",
                     "a\nsecret", "$(secret)", None, False, [], {}):
            self.config.return_value["os_control"]["windows_interop_user"] = user
            with self.subTest(user=user), \
                    patch("pwd.getpwnam", side_effect=KeyError("private account lookup") if user == "missing_account"
                          else None, return_value=types.SimpleNamespace(pw_uid=0, pw_name="root")), \
                    patch.object(client.os, "access", return_value=False), \
                    patch.object(client.subprocess, "run") as run, \
                    patch.object(client.urllib.request, "urlopen") as http, self.assertRaises(ValueError) as error:
                client.request_json("http://localhost/health")
            run.assert_not_called()
            http.assert_not_called()
            self.assertNotIn("private account lookup", str(error.exception))
            self.assertNotIn("secret", str(error.exception))

    def test_interop_actor_failure_never_retries_or_weakens_verdict(self):
        import types
        self.config.return_value["os_control"].update(
            executor_transport="windows-interop", windows_interop_user="fixture_actor")
        for reply in (self.interop_response({"launched": True}, returncode=1),
                      self.interop_response({"launched": True}, status=503),
                      self.interop_response({"ok": True}),
                      self.interop_response({"launched": True, "verified": False})):
            with self.subTest(reply=reply), \
                    patch("pwd.getpwnam", return_value=types.SimpleNamespace(pw_uid=1991, pw_name="fixture_actor")), \
                    patch.object(client.os, "geteuid", return_value=2000), \
                    patch.object(client.os, "access", return_value=False), \
                    patch.object(client, "_account_can_execute", return_value=True), \
                    patch.object(client.subprocess, "run", return_value=reply) as run, \
                    patch.object(client.urllib.request, "urlopen") as http, self.assertRaises(ValueError) as error:
                client.request_json("http://localhost/launch", "POST", {"app": "fixture"}, required="launched")
            run.assert_called_once()
            self.assertEqual(run.call_args.args[0][:5], ["sudo", "-n", "-u", "fixture_actor", "--"])
            http.assert_not_called()
            self.assertNotIn("private executor diagnostic", str(error.exception))

    def test_interop_failures_and_redirects_never_become_success_or_leak_bodies(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        replies = [self.interop_response({"ok": True}, returncode=1),
                   self.interop_response({"ok": True}, status=302),
                   self.interop_response({"ok": True}, status=503),
                   self.interop_response(stdout="private executor diagnostic"),
                   self.interop_response(stdout='{"status":true,"body":"private executor diagnostic"}'),
                   self.interop_response(stdout='{"status":200,"body":null}'),
                   self.interop_response(stdout='{"status":200,"body":"private executor diagnostic"}'),
                   self.interop_response({"ok": True, "verified": False}),
                   self.interop_response({"ok": "true"}), self.interop_response({"received": True})]
        for reply in replies:
            with self.subTest(reply=reply.stdout), patch.object(client.subprocess, "run", return_value=reply), \
                    self.assertRaises(ValueError) as error:
                client.request_json("http://localhost:9659/health", required="ok")
            self.assertNotIn("private executor diagnostic", str(error.exception))

    def test_interop_unavailable_and_timeout_never_fall_back_to_linux_http(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for failure in (FileNotFoundError("private executable"), PermissionError("private executable"),
                        subprocess.TimeoutExpired("private executable", 3)):
            with self.subTest(failure=type(failure)), patch.object(client.subprocess, "run", side_effect=failure), \
                    patch.object(client.urllib.request, "urlopen") as http, \
                    self.assertRaises((ValueError, TimeoutError)) as error:
                client.request_json("http://localhost/health")
            self.assertNotIn("private executable", str(error.exception))
            http.assert_not_called()

    def test_interop_rejects_invalid_timeouts_and_methods_before_spawning(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for timeout in (None, False, 0, -1, float("inf"), float("nan"), 2147484):
            with self.subTest(timeout=timeout), patch.object(client.subprocess, "run") as run, \
                    self.assertRaises(ValueError):
                client.request_json("http://localhost/health", timeout=timeout)
            run.assert_not_called()
        for method in ("GET\r\nX-Test: value", "$(Invoke-Expression x)", "", None):
            with self.subTest(method=method), patch.object(client.subprocess, "run") as run, \
                    self.assertRaises(ValueError):
                client.request_json("http://localhost/health", method=method)
            run.assert_not_called()

    def test_interop_launch_retains_required_and_contradictory_verdict_checks(self):
        self.config.return_value["os_control"]["executor_transport"] = "windows-interop"
        for body in ({"ok": True}, {"fired": True, "launched": False},
                     {"launched": True, "verdict": {"launched": False}}):
            with self.subTest(body=body), patch.object(client.subprocess, "run",
                    return_value=self.interop_response(body)), self.assertRaises(ValueError):
                client.request_json("http://localhost/launch", "POST", {"app": "fixture"}, required="launched")

    def test_health_requires_executor_verdict_instead_of_status_code(self):
        for body, valid in (({"ok": True, "implementation": "powershell-win32"}, True),
                            ({"ok": True, "backend": "portal"}, True),
                            ({"status": "ok"}, False), ({"ok": "false"}, False),
                            ({"ok": True, "verified": False}, False)):
            with self.subTest(body=body), patch.object(sys, "argv", ["client", "health"]), \
                    patch.object(client.urllib.request, "urlopen", return_value=self.response(body)):
                if valid:
                    client.main()
                else:
                    with self.assertRaises(ValueError):
                        client.main()

    def interop_prefix(self, value, *, caller_x, euid=990, owner_uid=1000, mode=0o544, groups=()):
        """Resolve the interop prefix against a stubbed drvfs executable and account table."""
        import pwd
        os_control = self.config.return_value["os_control"]
        os_control.pop("windows_interop_user", None)
        if value is not None:
            os_control["windows_interop_user"] = value
        accounts = {"user": (1000, 1000), "mios": (991, 991), "mios-ai": (990, 990), "root": (0, 0)}

        def entry(name):
            uid, gid = accounts[name]
            return types.SimpleNamespace(pw_name=name, pw_uid=uid, pw_gid=gid)

        def by_uid(uid):
            for name, (account_uid, _gid) in accounts.items():
                if account_uid == uid:
                    return entry(name)
            raise KeyError(uid)

        status = types.SimpleNamespace(st_uid=owner_uid, st_gid=owner_uid, st_mode=0o100000 | mode)
        with patch.object(client.os, "access", return_value=caller_x), \
                patch.object(client.os, "stat", return_value=status), \
                patch.object(client.os, "geteuid", return_value=euid), \
                patch.object(client.os, "getgrouplist", side_effect=lambda name, gid: [gid, *groups]), \
                patch.object(pwd, "getpwnam", side_effect=entry), \
                patch.object(pwd, "getpwuid", side_effect=by_uid):
            return client.windows_interop_prefix("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe")

    def test_interop_runs_directly_when_the_caller_can_execute(self):
        # A wrong configured account must not break a caller that owns the drvfs mount.
        self.assertEqual(self.interop_prefix("mios", caller_x=True), [])
        self.assertEqual(self.interop_prefix(None, caller_x=False), [])

    def test_interop_auto_uses_the_drvfs_owner(self):
        self.assertEqual(self.interop_prefix("auto", caller_x=False),
                         ["sudo", "-n", "-u", "user", "--"])
        self.assertEqual(self.interop_prefix("auto", caller_x=False, euid=1000, mode=0o444), [])
        with self.assertRaises(ValueError):
            self.interop_prefix("auto", caller_x=False, owner_uid=0)

    def test_interop_account_must_be_able_to_execute(self):
        self.assertEqual(self.interop_prefix("user", caller_x=False),
                         ["sudo", "-n", "-u", "user", "--"])
        with self.assertRaises(ValueError) as raised:
            self.interop_prefix("mios", caller_x=False)
        self.assertIn("auto", str(raised.exception))
        self.assertEqual(self.interop_prefix("mios", caller_x=False, mode=0o554, groups=(1000,)),
                         ["sudo", "-n", "-u", "mios", "--"])
        for value in ("root", "not an account", "missing-account"):
            with self.subTest(value=value), self.assertRaises(ValueError):
                self.interop_prefix(value, caller_x=False)

    def test_launch_contract_preserves_three_distinct_receipt_outcomes(self):
        for fired, launched, status in ((True, True, 'confirmed'),
                (True, False, 'dispatched_unconfirmed'), (False, False, 'not_dispatched')):
            body={'fired':fired,'launched':launched,'verdict':{'launched':launched},
                  'execution_target':{'id':'fixture-session'}}
            with self.subTest(status=status), patch.object(client,'_request_json',return_value=body) as request:
                result=client.request_launch('http://localhost/launch',{'app':'Fixture'})
            self.assertEqual(result['status'],status)
            self.assertIs(result['dispatched'],fired)
            self.assertIs(result['confirmed'],launched)
            self.assertEqual(result['execution_target'],body['execution_target'])
            self.assertNotIn('status',body,'normalization must not mutate the remote receipt')
            request.assert_called_once_with('http://localhost/launch','POST',{'app':'Fixture'},45)

    def test_launch_contract_rejects_missing_forged_or_contradictory_receipts(self):
        bodies=[None, [], {}, {'fired':True}, {'fired':'true','launched':False},
            {'fired':1,'launched':True}, {'fired':False,'launched':True},
            {'fired':True,'launched':'false'}, {'fired':True,'launched':True,'verified':False},
            {'fired':True,'launched':True,'verdict':{'launched':False}},
            {'fired':True,'launched':False,'verdict':{'launched':True}},
            {'fired':True,'launched':False,'fire_error':'failed'},
            {'fired':True,'launched':True,'error':'failed'}]
        for body in bodies:
            with self.subTest(body=body), patch.object(client,'_request_json',return_value=body), self.assertRaises(ValueError):
                client.request_launch('http://localhost/launch',{'app':'Fixture'})

    def test_partial_launch_does_not_relax_generic_verdict_contract(self):
        body={'fired':True,'launched':False,'verdict':{'launched':False}}
        with patch.object(client,'_request_json',return_value=body):
            self.assertEqual(client.request_launch('http://localhost/launch',{})['status'],'dispatched_unconfirmed')
            with self.assertRaises(ValueError):
                client.request_json('http://localhost/launch',required='launched')

    def test_only_typed_not_fired_miss_is_eligible_for_resolution_fallback(self):
        for target, code in (('',None), ('not-installed',2)):
            body={'fired':False,'launched':False,'failure_kind':'unresolved',
                  'target':target,'native_error_code':code,
                  'resolution':'unresolved_name' if target else 'empty'}
            with patch.object(client,'_request_json',return_value=body):
                self.assertEqual(client.request_launch('http://localhost/launch',{})['status'],'unresolved')
        for body in ({'fired':True,'launched':False,'failure_kind':'unresolved'},
                     {'fired':False,'launched':False,'target':'Fixture','failure_kind':'unresolved','native_error_code':5},
                     {'fired':False,'launched':False,'target':'Fixture','failure_kind':'unresolved','native_error_code':True},
                     {'fired':False,'launched':False,'target':'Fixture.lnk','failure_kind':'unresolved','native_error_code':2,'resolution':'start_menu'}):
            with self.subTest(body=body), patch.object(client,'_request_json',return_value=body), self.assertRaises(ValueError):
                client.request_launch('http://localhost/launch',{})

    def test_launch_partial_receipt_uses_the_configured_interop_transport(self):
        self.config.return_value['os_control']['executor_transport']='windows-interop'
        body={'fired':True,'launched':False}
        with patch.object(client.subprocess,'run',return_value=self.interop_response(body)) as run, \
                patch.object(client.urllib.request,'urlopen') as http:
            result=client.request_launch('http://localhost/launch',{'app':'Fixture'})
        self.assertEqual(result['status'],'dispatched_unconfirmed')
        run.assert_called_once();http.assert_not_called()

    def run_pc(self, command, body):
        """Exit code of mios-pc-control against a loopback executor that is healthy and answers `body`."""
        import http.server
        import threading
        asked = []

        class Executor(http.server.BaseHTTPRequestHandler):
            def answer(self):
                asked.append(self.path)
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                reply = json.dumps({"ok": True} if self.path == "/health" else body).encode()
                self.send_response(200)
                self.send_header("Content-Length", str(len(reply)))
                self.end_headers()
                self.wfile.write(reply)

            do_GET = do_POST = answer

            def log_message(self, *args):
                pass

        with http.server.HTTPServer(("127.0.0.1", 0), Executor) as server, \
                tempfile.TemporaryDirectory() as temp:
            threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.02}, daemon=True).start()
            config = Path(temp) / "mios.toml"
            config.write_text(f"[ports]\noscontrol={server.server_port}\n")
            absent = str(Path(temp) / "absent")
            env = {key: value for key, value in os.environ.items() if not key.lower().endswith("_proxy")}
            env.update(MIOS_VENDOR_TOML=str(config), **{key: absent for key in (
                "MIOS_HOST_TOML", "MIOS_USER_TOML", "MIOS_VENDOR_TOML_D", "MIOS_HOST_TOML_D", "MIOS_USER_TOML_D")})
            try:
                done = subprocess.run(["bash", str(_CLIENT_ROOT / "tools/lib/miosd.sh"), "mios-pc-control", *command],
                                      env=env, capture_output=True, text=True, timeout=30)
            finally:
                server.shutdown()
        if done.returncode == 127:
            self.skipTest(done.stderr.strip())
        self.assertEqual(len(asked), 2, (asked, done.stderr))
        self.assertEqual(asked[0], "/health")
        return done.returncode

    def test_pc_reads_and_mouse_routes_require_real_verdict(self):
        for command, body in ((["window-list", "--json"], {"ok": True, "windows": []}),
                              (["ui-list"], {"ok": True, "elements": []}),
                              (["ui-tree"], {"ok": True, "tree": {}}),
                              (["screen-layout"], {"ok": True, "screens": []}),
                              (["mouse-move", "1", "2"], {"ok": True})):
            with self.subTest(command=command):
                self.assertEqual(self.run_pc(command, body), 0)
                self.assertEqual(self.run_pc(command, {"ok": False}), 1)
                self.assertEqual(self.run_pc(command, {"status": "ok"}), 1)

    def test_pc_launch_rejects_receipt_and_fired_without_launch(self):
        self.assertEqual(self.run_pc(["launch", "test-app"], {"launched": True, "fired": True}), 0)
        for body in ({"received": True}, {"fired": True, "launched": False},
                     {"ok": True}, {"launched": "false"}):
            with self.subTest(body=body):
                self.assertEqual(self.run_pc(["launch", "test-app"], body), 1)

    def test_shell_launch_rejects_invalid_verdict_without_interop_fallback(self):
        with tempfile.TemporaryDirectory() as temp:
            directory = Path(temp)
            fixture = directory / "mios.toml"
            fixture.write_text('[ports]\noscontrol=9659\n')
            # Patch Python's HTTP transport in the subprocess; no listener or desktop action.
            (directory / "sitecustomize.py").write_text('''import json, os, urllib.request
class Response:
    status = int(os.environ.get("MIOS_TEST_HTTP_STATUS", "200"))
    def __enter__(self): return self
    def __exit__(self, *args): pass
    def read(self): return b'{"ok":true}' if self.health else os.environ["MIOS_TEST_RESPONSE"].encode()
def open_response(request, **kwargs):
    response = Response()
    response.health = request.full_url.endswith("/health")
    return response
urllib.request.urlopen = open_response
''')
            environment = dict(os.environ, PYTHONPATH=str(directory), MIOS_RESOLVER_NATIVE="0",
                MIOS_VENDOR_TOML=str(fixture), MIOS_HOST_TOML=str(directory / "none-host"),
                MIOS_USER_TOML=str(directory / "none-user"), MIOS_VENDOR_TOML_D=str(directory / "none"),
                MIOS_HOST_TOML_D=str(directory / "none"), MIOS_USER_TOML_D=str(directory / "none"))
            script = str(_CLIENT_ROOT / "usr/libexec/mios/mios-windows")
            for body, expected_rc, expected_status in (
                ({"launched": True, "fired": True}, 0, "confirmed"),
                ({"fired": True, "launched": False}, 69, "dispatched_unconfirmed"),
                ({"fired": False, "launched": False, "failure_kind": "unresolved",
                  "target": "https://example.invalid", "resolution": "unresolved_name",
                  "native_error_code": 2}, 1, "unresolved"),
                ({"fired": False, "launched": False, "target": "Missing", "failure_kind": "unresolved",
                  "native_error_code": 2, "resolution": "unresolved_name"}, 1, "unresolved"),
                ({"received": True}, 69, "unknown"),
                ({"launched": "false"}, 69, "unknown"),
            ):
                environment["MIOS_TEST_RESPONSE"] = json.dumps(body)
                result = subprocess.run(["bash", script, "launch", "https://example.invalid"],
                    env=environment, capture_output=True, text=True, timeout=15)
                with self.subTest(body=body):
                    self.assertEqual(result.returncode, expected_rc, result.stderr)
                    receipt = json.loads(result.stdout.strip().splitlines()[-1])
                    self.assertEqual(receipt.get("status"), expected_status)
                    self.assertEqual(receipt.get("confirmed") is True, expected_rc == 0)
                    if expected_status == "dispatched_unconfirmed":
                        self.assertTrue(receipt.get("dispatched"))
            environment["MIOS_TEST_RESPONSE"] = '{"launched":true}'
            environment["MIOS_TEST_HTTP_STATUS"] = "500"
            result = subprocess.run(["bash", script, "launch", "https://example.invalid"],
                env=environment, capture_output=True, text=True, timeout=15)
            self.assertEqual(result.returncode, 69, result.stderr)
            receipt = json.loads(result.stdout.strip().splitlines()[-1])
            self.assertEqual(receipt.get("status"), "unknown")


class OSActionResponseContracts(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self):
        from unittest.mock import AsyncMock
        _install_stubs()
        self.m = importlib.import_module("mios_pipe.routing.oscontrol")
        self.stack = contextlib.ExitStack()
        self.addCleanup(self.stack.close)
        self.before = {"ok": True, "count": 1, "windows": [{"id": "shell", "title": "Terminal"}]}
        self.after = {"ok": True, "count": 2, "windows": [
            *self.before["windows"], {"id": "obs", "title": "OBS Studio"}]}
        self.destination = {"id": "fixture-linux", "platform": "linux",
                            "session_id": "fixture", "backend": "hyprland"}
        for snapshot in (self.before, self.after):
            snapshot["targets"] = {self.destination["id"]: self.destination}
            for window in snapshot["windows"]:
                window["_execution_target_id"] = self.destination["id"]
        self.result = {"success": True, "exit_code": 0,
                       "output": json.dumps({"dispatched": True, "confirmed": False,
                                             "execution_target": self.destination}),
                       "stderr": "dispatch accepted"}
        self.dispatch = AsyncMock(return_value=self.result)
        self.enumerate = AsyncMock(side_effect=[self.before, self.after])
        self.polish, self.satisfaction = AsyncMock(return_value="invented success"), AsyncMock()
        self.process = AsyncMock(return_value=True)
        self.stack.enter_context(patch.multiple(self.m,
            _OS_CONTROL_ACTION_VERBS=frozenset({"open_app", "focus_window", "close_window"}),
            _LAUNCH_VERBS=frozenset({"open_app", "open_url"}), OS_CONTROL_LAUNCH_VERIFY_S=0,
            dispatch_mios_verb=self.dispatch, _enumerate_windows=self.enumerate,
            polish_response=self.polish, _inline_satisfaction_check=self.satisfaction,
            _proc_present=self.process, _center_windows=AsyncMock(return_value=[]),
            _conv_key_var=types.SimpleNamespace(get=lambda: None), _index_window_event=lambda *a: None,
            _db_create=lambda *a, **k: "SQL", _db_post=lambda *a: None, _db_fire=lambda *a: None,
            DCI_ENABLED=False, _loads_lenient=json.loads, _load_oscontrol_endpoints=lambda: [],
            JSONResponse=lambda **k: types.SimpleNamespace(body=json.dumps(k["content"]).encode()),
            StreamingResponse=lambda iterator, **k: types.SimpleNamespace(body_iterator=iterator),
            _sse_chunk=lambda text, **k: text.encode(), _sse_done=lambda: b"",
            _sse_status=lambda **k: b"", _sse_status_phase=lambda **k: b""))

    async def respond(self, tool="open_app", streaming=False):
        response = await self.m._respond_os_control(tool, {"name": "OBS"}, None,
            streaming=streaming, chat_id="fixture", model="fixture", session_id=None,
            last_user_text="open OBS")
        if streaming:
            return b"".join([chunk async for chunk in response.body_iterator]).decode()
        return json.loads(response.body)["choices"][0]["message"]["content"]

    def envelope(self, text):
        return json.loads(text.split("```json\n", 1)[1].split("\n```", 1)[0])

    async def test_failed_launcher_has_clear_result_without_model_or_process_fallback(self):
        self.result.update(success=False, exit_code=1, stderr="MiOS launch: obsstudio")
        text = await self.respond()
        self.assertIn("I couldn't open OBS", text.split("<details", 1)[0])
        envelope = self.envelope(text)
        self.assertEqual(envelope["tool_result"], self.result)
        self.assertFalse(envelope["window_change"]["verified"])
        self.assertEqual(self.enumerate.await_count, 1)
        self.polish.assert_not_awaited()
        self.satisfaction.assert_not_awaited()
        self.process.assert_not_awaited()

    async def test_success_without_window_is_unverified_even_with_existing_process(self):
        self.enumerate.side_effect = [{"ok": False, "count": 0, "windows": []}] * 2
        text = await self.respond()
        self.assertIn("couldn't verify its window", text.split("<details", 1)[0])
        self.assertFalse(self.envelope(text)["window_change"]["verified"])
        self.assertTrue(self.envelope(text)["tool_result"]["success"])
        self.process.assert_not_awaited()
        self.polish.assert_not_awaited()

    async def test_verified_window_has_grounded_success_and_keeps_stderr(self):
        text = await self.respond()
        self.assertIn("OBS is open; its window was verified", text)
        self.assertTrue(self.envelope(text)["window_change"]["verified"])
        self.assertEqual(self.envelope(text)["tool_result"]["stderr"], "dispatch accepted")
        self.polish.assert_not_awaited()
        self.satisfaction.assert_not_awaited()

    async def test_denied_focus_is_not_retried_or_converted_into_launch(self):
        self.result.update(success=False, exit_code=126, stderr="human approval required")
        text = await self.respond(tool="focus_window")
        self.assertIn("failed", text.split("<details", 1)[0])
        self.assertEqual(self.dispatch.await_count, 1)
        self.assertEqual(self.dispatch.await_args.args[0], "focus_window")
        self.assertEqual(self.envelope(text)["tool_result"]["exit_code"], 126)

    async def test_streaming_failure_contains_human_failure(self):
        self.result.update(success=False, exit_code=1)
        text = await self.respond(streaming=True)
        self.assertIn("I couldn't open OBS", text)
        self.assertFalse(self.envelope(text)["window_change"]["verified"])

    async def test_streaming_exception_does_not_claim_completion(self):
        self.dispatch.side_effect = RuntimeError("fixture failure")
        text = await self.respond(streaming=True)
        self.assertIn("couldn't complete or verify", text)
        self.assertNotIn("action completed", text)

    async def test_failed_or_contradictory_command_cannot_verify_new_window(self):
        for success in (False, True):
            self.assertFalse(self.m._verify_os_action("open_app", {"name": "OBS"},
                {"success": success, "exit_code": 1}, self.before, self.after,
                self.m._window_diff(self.before, self.after)))

    async def test_unrelated_session_cannot_verify_launch(self):
        other = dict(self.destination, id="fixture-windows", platform="windows")
        self.result["output"] = json.dumps({"execution_target": other})
        text = await self.respond()
        self.assertFalse(self.envelope(text)["window_change"]["verified"])
        self.assertIn("couldn't verify", text.split("<details", 1)[0])
        self.assertEqual(self.envelope(text)["window_change"]["after_count"], 0)

    async def test_unrelated_app_on_same_session_does_not_verify_launch(self):
        self.after["windows"][-1]["title"] = "Unrelated application"
        text = await self.respond()
        self.assertFalse(self.envelope(text)["window_change"]["verified"])
        self.assertIn("couldn't verify", text.split("<details", 1)[0])

    async def test_unverified_unrelated_window_is_not_recorded_or_centered(self):
        self.after["windows"][-1]["title"] = "Unrelated application"
        with patch.object(self.m, "_record_last_opened_window") as record:
            await self.respond()
        record.assert_not_called()
        self.m._center_windows.assert_not_awaited()

    async def test_native_probe_with_conflicting_operator_identity_is_unavailable(self):
        other = dict(self.destination, session_id="different")
        snapshot, _ = await self.snapshot({"success": True, "exit_code": 0,
            "operator_context": other, "output": json.dumps({
                "local": True, "execution_target": self.destination, "windows": []})})
        self.assertFalse(snapshot["ok"])
        self.assertIn("differs from its operator context", " ".join(snapshot["errors"]))

    async def test_missing_destination_is_unverified_despite_new_local_window(self):
        self.result["output"] = '{"dispatched":true,"confirmed":false}'
        text = await self.respond()
        self.assertFalse(self.envelope(text)["window_change"]["verified"])
        self.assertIn("couldn't verify", text.split("<details", 1)[0])

    async def test_same_target_id_with_different_session_is_unverified(self):
        other = dict(self.destination, session_id="different")
        self.result["output"] = json.dumps({"execution_target": other})
        text = await self.respond()
        self.assertFalse(self.envelope(text)["window_change"]["verified"])


    async def test_requested_unavailable_session_is_rejected_before_dispatch(self):
        response = await self.m._respond_os_control("open_app", {"name":"OBS","session":"offline-guest"}, None,
            streaming=False,chat_id="fixture",model="fixture",session_id=None,last_user_text="open OBS")
        text=json.loads(response.body)["choices"][0]["message"]["content"]
        self.dispatch.assert_not_awaited()
        self.assertFalse(self.envelope(text)["tool_result"]["success"])
        self.assertIn("unavailable",self.envelope(text)["tool_result"]["stderr"])

    async def test_requested_ready_session_is_bound_to_dispatch_and_proof(self):
        response = await self.m._respond_os_control("open_app", {"name":"OBS","session":"fixture"}, None,
            streaming=False,chat_id="fixture",model="fixture",session_id=None,last_user_text="open OBS")
        text=json.loads(response.body)["choices"][0]["message"]["content"]
        self.assertEqual(self.dispatch.await_args.args[1]["session"],self.destination["id"])
        self.assertTrue(self.envelope(text)["window_change"]["verified"])

    async def test_requested_session_changed_receipt_fails_without_retry(self):
        self.result["output"]=json.dumps({"dispatched":True,"execution_target":dict(self.destination,session_id="changed")})
        response = await self.m._respond_os_control("open_app", {"name":"OBS","session":"fixture"}, None,
            streaming=False,chat_id="fixture",model="fixture",session_id=None,last_user_text="open OBS")
        text=json.loads(response.body)["choices"][0]["message"]["content"]
        self.assertFalse(self.envelope(text)["tool_result"]["success"])
        self.assertEqual(self.dispatch.await_count,1)

    async def test_native_inventory_contributes_nested_targets_without_losing_identity(self):
        nested=dict(self.destination,id="nested",session_id="nested")
        probe=self.m._probe_windows({"execution_target":self.destination,"windows":[],
            "session_inventory":{"ok":True,"sessions":[{"execution_target":nested,"available":True,
                "windows":[{"id":"obs","title":"OBS"}]}]}},"native")
        self.assertEqual(probe["targets"],{self.destination["id"]:self.destination,"nested":nested})
        self.assertEqual(probe["windows"][0]["_execution_target_id"],"nested")

    async def test_registered_nodes_are_loaded_from_both_sections_on_each_invocation(self):
        self.stack.close()  # Exercise discovery, not this class's empty-registry stub.
        import sys
        config={"os_control":{"nodes":{"console":{"endpoint":"http://console.invalid"}}},
                "computer_use":{"nodes":{"mobile":{"endpoint":"http://mobile.invalid"}}}}
        module=types.SimpleNamespace(section=lambda _,name:config[name])
        with patch.dict(sys.modules,{"mios_db_config":module}):
            first=self.m._load_oscontrol_endpoints()
            config["computer_use"]["nodes"]["mobile"]["endpoint"]="http://replacement.invalid"
            second=self.m._load_oscontrol_endpoints()
        self.assertEqual(len(first),2)
        self.assertTrue(any(row["registration_id"]=="computer_use.nodes.mobile" and row["url"]=="http://replacement.invalid" for row in second))


    async def test_explicit_platform_location_is_not_swallowed_as_an_application_name(self):
        from mios_pipe.routing import routing
        with patch.multiple(routing,_FASTPATH_VERBS=frozenset({"open_app"}),
                _LAUNCH_TRIGGERS=frozenset({"open"}),_LAUNCH_FILLERS=["on my desktop"],
                _LAUNCH_LEAD_WORDS=frozenset(),_LAUNCH_TRAIL_WORDS=frozenset(),
                _COMPOUND_ACTION_ALT="",_COMPOUND_CONNECTIVE_ALT=""):
            self.assertIsNone(routing._deterministic_action_route("open OBS on xbox"))
            self.assertEqual(routing._deterministic_action_route("open OBS")["args"],{"name":"OBS"})
            self.assertEqual(routing._deterministic_action_route("open OBS on my desktop")["args"],{"name":"OBS"})

    async def snapshot(self, result):
        self.stack.close()
        from unittest.mock import AsyncMock
        dispatch = AsyncMock(return_value=result)
        with patch.object(self.m, "dispatch_mios_verb", dispatch), \
             patch.object(self.m, "_loads_lenient", json.loads), \
             patch.object(self.m, "_load_oscontrol_endpoints", return_value=[]), \
             patch.object(self.m, "OS_CONTROL_ENUM_RETRY", 0), \
             patch.object(self.m.os.path, "exists", return_value=False):
            value = await self.m._enumerate_windows()
        return value, dispatch

    async def test_linux_probe_valid_empty_is_successful_without_retries(self):
        snapshot, dispatch = await self.snapshot(
            {"success": True, "exit_code": 0, "output": '{"windows":[]}'})
        self.assertTrue(snapshot["ok"])
        self.assertEqual(snapshot["count"], 0)
        self.assertEqual([call.args[0] for call in dispatch.await_args_list], ["cu_window_list"])

    async def test_native_probe_can_bind_its_authoritative_operator_context(self):
        snapshot, _ = await self.snapshot({"success": True, "exit_code": 0,
            "operator_context": self.destination,
            "output": '{"local":true,"windows":[{"id":"obs","title":"OBS"}]}'})
        self.assertEqual(snapshot["targets"], {self.destination["id"]: self.destination})

    async def test_forwarded_probe_cannot_borrow_local_operator_identity(self):
        snapshot, _ = await self.snapshot({"success": True, "exit_code": 0,
            "operator_context": self.destination,
            "output": '{"local":false,"windows":[{"id":"obs","title":"OBS"}]}'})
        self.assertEqual(snapshot["targets"], {})
        self.assertFalse(self.m._target_snapshot(snapshot, self.destination)["ok"])

    async def test_probe_failure_preserves_diagnostic(self):
        snapshot, _ = await self.snapshot({"success": False, "exit_code": 1,
            "output": '{"windows":[]}', "stderr": "Wayland unavailable"})
        self.assertFalse(snapshot["ok"])
        self.assertIn("Wayland unavailable", " ".join(snapshot["errors"]))

    async def test_native_window_identity_does_not_change_with_title(self):
        before = {"windows": [{"id": "0x1", "title": "OBS", "_source": "linux"}]}
        after = {"windows": [{"id": "0x1", "title": "OBS Studio", "_source": "linux"}]}
        self.assertEqual(self.m._window_diff(before, after), {"opened": [], "closed": []})

    async def test_dispatched_unconfirmed_exit_69_polls_and_verifies_when_window_appears(self):
        receipt = {
            "status": "dispatched_unconfirmed",
            "dispatched": True,
            "fired": True,
            "confirmed": False,
            "launched": False,
            "execution_target": self.destination,
        }
        self.result.update(
            success=False,
            exit_code=69,
            output="Mios-launch: Windows precedence\n" + json.dumps(receipt),
        )
        text = await self.respond()
        self.assertIn("OBS is open; its window was verified", text.split("<details", 1)[0])
        self.assertEqual(self.enumerate.await_count, 2)
        env = self.envelope(text)
        self.assertTrue(env["window_change"]["verified"])
        self.assertEqual(env["window_change"]["execution_target"], self.destination)

    async def test_dispatched_unconfirmed_exit_69_without_window_reports_honest_non_failure(self):
        receipt = {
            "status": "dispatched_unconfirmed",
            "dispatched": True,
            "fired": True,
            "confirmed": False,
            "launched": False,
            "execution_target": self.destination,
        }
        self.result.update(success=False, exit_code=69, output=json.dumps(receipt))
        self.enumerate.side_effect = [self.before, self.before]
        text = await self.respond()
        body = text.split("<details", 1)[0]
        self.assertIn("was dispatched", body)
        self.assertNotIn("failed (exit code 69)", body)
        env = self.envelope(text)
        self.assertFalse(env["window_change"]["verified"])
        self.assertTrue(env["window_change"]["after_available"])
        self.assertEqual(env["window_change"]["after_errors"], [])

    async def test_exit_69_without_attested_dispatch_or_execution_target_fails_closed(self):
        for payload in (
            {"status": "not_dispatched", "dispatched": False, "execution_target": self.destination},
            {"status": "unknown", "dispatched": None, "execution_target": self.destination},
            {"status": "dispatched_unconfirmed", "dispatched": True, "fired": True},
        ):
            self.enumerate.side_effect = [self.before, self.after]
            self.result.update(success=False, exit_code=69, output=json.dumps(payload))
            text = await self.respond()
            self.assertIn("failed (exit code 69)", text.split("<details", 1)[0])
            self.assertFalse(self.envelope(text)["window_change"]["verified"])

    async def test_dispatched_unconfirmed_cross_session_window_never_verifies(self):
        other = dict(self.destination, id="other-node", session_id="other")
        receipt = {
            "status": "dispatched_unconfirmed",
            "dispatched": True,
            "fired": True,
            "execution_target": other,
        }
        self.result.update(success=False, exit_code=69, output=json.dumps(receipt))
        text = await self.respond()
        env = self.envelope(text)
        self.assertFalse(env["window_change"]["verified"])
        self.assertFalse(env["window_change"]["after_available"])

    async def test_failed_launch_exit_3_preserves_probe_without_spurious_mismatch_error(self):
        self.result.update(success=False, exit_code=3, output="", stderr="launch call failed")
        self.enumerate.side_effect = [self.before]
        text = await self.respond()
        self.assertIn("I couldn't open OBS", text.split("<details", 1)[0])
        env = self.envelope(text)
        self.assertTrue(env["window_change"]["before_available"])
        self.assertEqual(env["window_change"]["before_errors"], [])
        self.assertFalse(env["window_change"]["after_available"])
        self.assertEqual(env["window_change"]["after_errors"], [])

    async def test_windows_interop_loopback_endpoint_probes_via_interop_not_httpx(self):
        import mios_oscontrol_client as oc_client
        from unittest.mock import AsyncMock
        ep_local = {"label": "local-executor", "url": "http://127.0.0.1", "registration_id": "os_control.executor_endpoint"}
        ep_remote = {"label": "node-b", "url": "http://node-b.invalid", "registration_id": "os_control.nodes.node-b"}
        http_client = types.SimpleNamespace(get=AsyncMock(return_value=types.SimpleNamespace(
            status_code=200,
            json=lambda: {"ok": True, "windows": [], "execution_target": dict(self.destination, id="node-b")},
        )))
        with patch.object(oc_client, "executor_transport", return_value="windows-interop"), \
             patch.object(oc_client, "request_json", return_value={"ok": True, "windows": [], "execution_target": self.destination}) as interop_req, \
             patch.object(self.m, "_get_client", AsyncMock(return_value=http_client)):
            res_local = await self.m._remote_enumerate_windows_one(ep_local)
            self.assertTrue(res_local["ok"])
            interop_req.assert_called_once()
            http_client.get.assert_not_awaited()
            res_remote = await self.m._remote_enumerate_windows_one(ep_remote)
            self.assertTrue(res_remote["ok"])
            http_client.get.assert_awaited_once()

    async def test_exit_0_contradictory_receipt_rejected_and_already_running_accepted(self):
        for bad_receipt in (
            {"fired": False, "launched": True, "execution_target": self.destination},
            {"dispatched": False, "launched": True, "execution_target": self.destination},
            {"status": "not_dispatched", "execution_target": self.destination},
            {"error": "failed dispatch", "execution_target": self.destination},
        ):
            self.result.update(success=True, exit_code=0, output=json.dumps(bad_receipt))
            self.enumerate.side_effect = [self.before, self.after]
            self.assertFalse(
                self.m._verify_os_action("open_app", {"name": "OBS"}, self.result,
                                         self.before, self.after, {}),
                f"contradictory exit-0 receipt should fail: {bad_receipt!r}",
            )
            text = await self.respond()
            env = self.envelope(text)
            self.assertFalse(env["window_change"]["verified"])
            self.assertIn("I couldn't open OBS", text.split("<details", 1)[0])

        self.result.update(
            success=True, exit_code=0,
            output=json.dumps({"success": True, "target": "OBS", "already_running": True,
                               "execution_target": self.destination}),
        )
        self.enumerate.side_effect = [self.before, self.after]
        text_ok = await self.respond()
        env_ok = self.envelope(text_ok)
        self.assertTrue(env_ok["window_change"]["verified"])
        self.assertTrue(env_ok["tool_result"]["success"])

    async def test_last_launch_attempt_session_isolation_and_ttl(self):
        import contextvars
        import time as _time
        ck = contextvars.ContextVar("test_launch_ck", default=None)
        with patch.object(self.m, "_conv_key_var", ck), \
             patch.dict(self.m._LAST_LAUNCH_ATTEMPT, {}, clear=True):
            self.m._record_launch_attempt("open_app", {"name": "UnkeyedApp"}, status="failed", exit_code=1)
            self.assertIsNone(self.m.get_last_launch_attempt())
            self.assertFalse(self.m._LAST_LAUNCH_ATTEMPT)
            self.assertIsNone(self.m.get_last_launch_attempt("named-conv"))
            ck.set("named-conv")
            self.assertIsNone(self.m.get_last_launch_attempt())
            self.m._LAST_LAUNCH_ATTEMPT["named-conv"] = {
                "verb": "open_app", "target_name": "StaleApp", "args": {"name": "StaleApp"},
                "status": "failed", "exit_code": 1, "timestamp": _time.time() - 9999,
            }
            with patch.object(self.m, "_LAST_LAUNCH_TTL_S", 60.0):
                self.assertIsNone(self.m.get_last_launch_attempt("named-conv"))
            self.m._LAST_LAUNCH_ATTEMPT["named-conv"] = {
                "verb": "open_app", "target_name": "FixtureApp", "args": {"name": "FixtureApp"},
                "status": "dispatched_unconfirmed", "exit_code": 69,
            }
            self.assertEqual(self.m.get_last_launch_attempt("named-conv")["target_name"], "FixtureApp")
            # Explicit non-empty session_key must NOT fall back to _conv_key_var ("named-conv")
            self.assertIsNone(self.m.get_last_launch_attempt("other-conv"))

    async def test_unicode_dash_normalized_in_target_matching(self):
        self.after["windows"][-1]["title"] = "Dark-Theme Editor"
        resp = await self.m._respond_os_control(
            "open_app", {"name": "dark\u2011theme editor"}, None,
            streaming=False, chat_id="fixture", model="fixture",
            session_id=None, last_user_text="open dark\u2011theme editor")
        text = json.loads(resp.body)["choices"][0]["message"]["content"]
        self.assertIn("dark-theme editor is open; its window was verified", text)
        self.assertTrue(self.envelope(text)["window_change"]["verified"])


class OscontrolEnumAndCuaContracts(unittest.IsolatedAsyncioTestCase):
    async def test_enumerate_windows_dedup_mixed_id_hwnd_and_null_conv_key_guard(self):
        from unittest.mock import AsyncMock
        _install_stubs()
        m = importlib.import_module("mios_pipe.routing.oscontrol")
        dest = {"id": "fixture-linux", "platform": "linux", "session_id": "fixture", "backend": "hyprland"}
        cu_out = json.dumps({
            "ok": True,
            "local": True,
            "execution_target": dest,
            "windows": [{"id": "42", "pid": 100, "title": "Editor"}, {"id": "77", "pid": 200, "title": "Shell"}],
        })
        wsl_out = json.dumps({
            "ok": True,
            "local": True,
            "execution_target": dest,
            "windows": [{"hwnd": 42, "pid": 100, "title": "Editor"}],
        })
        async def fake_dispatch(verb, args, **kw):
            if verb == "cu_window_list":
                return {"success": True, "exit_code": 0, "output": cu_out}
            if verb == "list_windows":
                return {"success": True, "exit_code": 0, "output": wsl_out}
            return {"success": False, "exit_code": 1, "output": ""}

        with patch.multiple(
            m,
            dispatch_mios_verb=AsyncMock(side_effect=fake_dispatch),
            _load_oscontrol_endpoints=lambda: [],
            _loads_lenient=json.loads,
            _conv_key_var=None,
        ):
            snap = await m._enumerate_windows()
            self.assertEqual(snap["count"], 2, snap["windows"])
            m._record_last_opened_window({"opened": [{"title": "Editor"}]})

    async def test_snapshot_skips_duplicate_wsl_probe_when_local_oscontrol_registered(self):
        import mios_pipe.routing.oscontrol as m
        called_sources = []
        local_verbs = []

        async def _track_local(verb, args=None, **kw):
            local_verbs.append(verb)
            return {"ok": True, "windows": []}

        async def fake_remote(ep):
            called_sources.append(ep.get("registration_id") or ep.get("label"))
            return {"ok": True, "windows": [{"hwnd": 101, "title": "RemoteWin"}]}

        with patch.object(m, "_load_oscontrol_endpoints", return_value=[{
            "registration_id": "os_control.executor_endpoint",
            "label": "windows",
            "url": "http://localhost",
        }]), \
             patch.object(m.os.path, "exists", return_value=True), \
             patch.dict(m.os.environ, {}, clear=True), \
             patch.object(m, "dispatch_mios_verb", side_effect=_track_local), \
             patch.object(m, "_remote_enumerate_windows_one", side_effect=fake_remote):
            snap = await m._enumerate_windows()
        self.assertNotIn("list_windows", local_verbs, local_verbs)
        self.assertNotIn("cu_window_list", local_verbs, local_verbs)
        self.assertIn("os_control.executor_endpoint", called_sources)
        self.assertEqual(snap["count"], 1, snap)

        local_verbs_wayland = []
        async def _track_wayland(verb, args=None, **kw):
            local_verbs_wayland.append(verb)
            return {"ok": True, "windows": []}
        with patch.object(m, "_load_oscontrol_endpoints", return_value=[{
            "registration_id": "os_control.executor_endpoint",
            "label": "windows",
            "url": "http://localhost",
        }]), \
             patch.object(m.os.path, "exists", return_value=True), \
             patch.dict(m.os.environ, {"HYPRLAND_INSTANCE_SIGNATURE": "hypr-1"}, clear=True), \
             patch.object(m, "dispatch_mios_verb", side_effect=_track_wayland), \
             patch.object(m, "_remote_enumerate_windows_one", side_effect=fake_remote):
            await m._enumerate_windows()
        self.assertIn("cu_window_list", local_verbs_wayland, local_verbs_wayland)

    async def test_cua_launch_in_session_already_running_and_contradiction(self):
        import importlib.machinery
        import importlib.util
        from unittest.mock import AsyncMock, MagicMock
        cu_path = _CLIENT_ROOT / "usr" / "libexec" / "mios" / "mios-computer-use-server"
        saved_mods = {k: sys.modules.get(k) for k in ("fastapi", "fastapi.responses")}
        for k in ("fastapi", "fastapi.responses"):
            sys.modules.pop(k, None)
        try:
            loader = importlib.machinery.SourceFileLoader("mios_cua_srv_m2_test", str(cu_path))
            spec = importlib.util.spec_from_loader(loader.name, loader)
            cu_mod = importlib.util.module_from_spec(spec)
            loader.exec_module(cu_mod)
        finally:
            for k, v in saved_mods.items():
                if v is None:
                    sys.modules.pop(k, None)
                else:
                    sys.modules[k] = v

        target = {"id": "local-fixture", "platform": "linux", "session_id": "s1", "backend": "hyprland"}
        before = {"local": True, "execution_target": target, "windows": []}
        after = {"local": True, "execution_target": target, "windows": [{"id": "custom", "title": "CustomApp", "mapped": True}]}
        proc = MagicMock(returncode=0)
        proc.communicate = AsyncMock(return_value=(json.dumps({
            "success": True, "target": "CustomApp", "already_running": True, "execution_target": target,
        }).encode(), b""))
        proc.wait = AsyncMock()
        with patch.object(cu_mod, "_toml", return_value={"desktop": {"launch": {"overall_timeout_ms": 1500, "probe_timeout_ms": 500}}}), \
             patch.object(cu_mod, "_run_json", AsyncMock(side_effect=[before, after])), \
             patch.object(cu_mod.asyncio, "create_subprocess_exec", AsyncMock(return_value=proc)):
            res_ok = await cu_mod._launch_in_session("CustomApp", target)
        self.assertTrue(res_ok.get("launched") and res_ok.get("confirmed"), res_ok)

        proc_bad = MagicMock(returncode=69)
        proc_bad.communicate = AsyncMock(return_value=(json.dumps({
            "dispatched": True, "fired": False, "launched": True, "execution_target": target,
        }).encode(), b""))
        proc_bad.wait = AsyncMock()
        with patch.object(cu_mod, "_toml", return_value={"desktop": {"launch": {"overall_timeout_ms": 1500, "probe_timeout_ms": 500}}}), \
             patch.object(cu_mod, "_run_json", AsyncMock(side_effect=[before, after])), \
             patch.object(cu_mod.asyncio, "create_subprocess_exec", AsyncMock(return_value=proc_bad)):
            res_bad = await cu_mod._launch_in_session("CustomApp", target)
        self.assertIs(res_bad.get("launched"), False, res_bad)


def _run_all_folded_oscontrol_suites():
    rc = _run_extra_launch()
    if rc not in (None, 0):
        sys.exit(f"Folded test suite failed: exit code {rc}")
    suite = unittest.TestSuite([unittest.defaultTestLoader.loadTestsFromTestCase(case)
                                for case in (ClientContracts, OSActionResponseContracts, OscontrolEnumAndCuaContracts)])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    if not result.wasSuccessful():
        sys.exit(1)

if __name__ == "__main__":
    _rc_main = main()
    _run_all_folded_oscontrol_suites()
    sys.exit(_rc_main)
