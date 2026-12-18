#!/usr/bin/env python3
# AI-hint: task 1768 -- verdict golden + taint invariants + type hardening of the agent-pipe access gates.
"""Task 1768: type-harden mios_pipe/access/{policy,firewall,quarantine}.py.

1. GOLDEN: the (verb, tier, taint) verdicts of the HITL gate, the quarantine gate
   and the firewall taint classifier are pinned (captured before any type work).
2. INVARIANTS (hypothesis when installed, seeded random otherwise): a tainted
   session never auto-allows a privileged verb; _is_external_url is total;
   the quarantine gate covers everything the HITL gate blocks, and more.
3. TYPES: every function in the three modules is fully annotated, and
   `mypy --strict` is clean when mypy is installed.
"""
from __future__ import annotations

import ast
import contextvars
import io
import json
import os
import random
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from typing import Any, Dict, List, Optional

ROOT = Path(__file__).resolve().parent.parent
PIPE = ROOT / "usr/lib/mios/agent-pipe"
ACCESS = PIPE / "mios_pipe/access"
MODULES = ("policy.py", "firewall.py", "quarantine.py")
sys.path.insert(0, str(PIPE))
with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
    from mios_pipe.access import firewall, policy, quarantine

try:
    from hypothesis import given, settings, strategies as st
    HAVE_HYPOTHESIS = True
except ImportError:  # pragma: no cover
    HAVE_HYPOTHESIS = False

TIERS = ["read", "write", "interactive", "bogus"]
MODES = ["off", "audit", "enforce", "garbage"]
URLS = ["", "http://example.com/x", "https://a.b.c:8443/p", "http://localhost/", "http://127.0.0.1:8700/v1",
        "http://svc.local/", "http://nas.lan/", "http://x.internal", "http://[::1]/", "file:///etc/passwd",
        "not a url", "http://", "ftp://ftp.example.org", "//evil.example.com", "http://allow.example.com/"]
TOOLS = [("open_url", {"url": u}) for u in URLS] + [
    ("powershell_run", {}), ("text_view", {"path": "/etc/shadow"}), ("text_view", {"path": "/home/x"}),
    ("mcp.tainted", {}), ("mcp.clean", {}), ("web_fetch", {}), ("read_file", None), ("open_url", None)]


def _pin_firewall() -> None:
    firewall.configure(taint_verbs={"web_fetch"}, provenance_taint_enable=True,
                       allowlist_hosts={"allow.example.com"},
                       mcp_client_tools={"mcp.tainted": {"taint": "web"}, "mcp.clean": {}})


def compute_matrix() -> Dict[str, Any]:
    out: Dict[str, Any] = {}
    # quarantine: (tainted, tier, sensitive, mode) -> action
    q = {}
    for tainted in (False, True):
        for tier in TIERS:
            for sens in (False, True):
                for mode in MODES:
                    v = quarantine.evaluate(session_tainted=tainted, permission_tier=tier,
                                            sensitive=sens, mode=mode)
                    q[f"{int(tainted)}|{tier}|{int(sens)}|{mode}"] = v.action
    out["quarantine"] = q
    # HITL: (mode, threshold, tier) -> blocked?  (verb catalog pinned, no approval)
    saved = (policy._HITL_MODE, policy._HITL_THRESHOLD, policy._VERB_CATALOG, policy._hitl_approved_var,
             policy._hitl_blocked_var, policy._pending_hash)
    h = {}
    try:
        policy._VERB_CATALOG = {f"v_{t}": {"permission": t} for t in TIERS}
        policy._hitl_approved_var = contextvars.ContextVar("a", default="")
        policy._hitl_blocked_var = contextvars.ContextVar("b", default=None)
        policy._pending_hash = lambda tool, args: "h"
        for mode in ("off", "audit", "block"):
            for thr in ("read", "write", "interactive"):
                for tier in TIERS:
                    policy._HITL_MODE, policy._HITL_THRESHOLD = mode, thr
                    h[f"{mode}|{thr}|{tier}"] = policy._hitl_block_reason(f"v_{tier}", {}) is not None
    finally:
        (policy._HITL_MODE, policy._HITL_THRESHOLD, policy._VERB_CATALOG, policy._hitl_approved_var,
         policy._hitl_blocked_var, policy._pending_hash) = saved
    out["hitl"] = h
    # firewall: (verb, args) -> (tainted, reason)
    _pin_firewall()
    out["firewall"] = {f"{t}|{json.dumps(a, sort_keys=True)}": list(firewall._classify_verb_taint(t, a))  # type: ignore[arg-type]
                       for t, a in TOOLS}
    out["url"] = {u: firewall._is_external_url(u) for u in URLS}
    return out



def unannotated(source: str) -> List[str]:
    """Names of functions in `source` missing a parameter or return annotation."""
    bad = []
    for n in ast.walk(ast.parse(source)):
        if isinstance(n, (ast.FunctionDef, ast.AsyncFunctionDef)):
            a = n.args
            params = a.posonlyargs + a.args + a.kwonlyargs + ([a.vararg] if a.vararg else []) + ([a.kwarg] if a.kwarg else [])
            params = [p for i, p in enumerate(params) if not (i == 0 and p.arg in ("self", "cls"))]
            if n.returns is None or any(p.annotation is None for p in params):
                bad.append(n.name)
    return bad


class TestAccessGates(unittest.TestCase):
    def test_golden_unchanged(self) -> None:
        self.assertEqual(compute_matrix(), json.loads(GOLDEN))

    def test_golden_detects_drift(self) -> None:  # negative control
        g = json.loads(GOLDEN)
        g["quarantine"]["1|write|0|enforce"] = "proceed"
        self.assertNotEqual(compute_matrix(), g)

    def test_tainted_never_auto_allows_privileged(self) -> None:
        for tier in TIERS:
            for sens in (False, True):
                v = quarantine.evaluate(session_tainted=True, permission_tier=tier,
                                        sensitive=sens, mode="enforce")
                if v.privileged:
                    self.assertEqual(v.action, "gate", (tier, sens))
        for tier in ("write", "interactive", "bogus"):  # state-changing tiers are privileged
            self.assertTrue(quarantine.evaluate(session_tainted=True, permission_tier=tier,
                                                sensitive=False, mode="enforce").bites)
        # negative: an untainted session is not gated
        self.assertEqual(quarantine.evaluate(session_tainted=False, permission_tier="interactive",
                                             sensitive=True, mode="enforce").action, "proceed")

    def _url_total(self, s: Any) -> None:
        r = firewall._is_external_url(s)
        self.assertIsInstance(r, bool, repr(s))

    def test_is_external_url_total(self) -> None:
        _pin_firewall()
        for s in URLS + [None, 0, b"http://x.y", [], {}, "http://%zz", "http://[", "\x00", "http://a.b:99999999"]:
            self._url_total(s)
        rnd = random.Random(1768)
        alphabet = "ab./:@[]%\\ \x00é-_?#0123456789"
        for _ in range(500):
            self._url_total("".join(rnd.choice(alphabet) for _ in range(rnd.randint(0, 24))))
        # negative: external vs internal still distinguished
        self.assertTrue(firewall._is_external_url("https://example.com/"))
        self.assertFalse(firewall._is_external_url("http://svc.local/"))

    @unittest.skipUnless(HAVE_HYPOTHESIS, "hypothesis not installed")
    def test_is_external_url_total_hypothesis(self) -> None:
        @settings(max_examples=300, deadline=None)
        @given(st.one_of(st.text(), st.none(), st.integers(), st.binary()))
        def prop(s: Any) -> None:
            self._url_total(s)
        prop()

    def test_quarantine_covers_hitl(self) -> None:
        m = compute_matrix()
        for key, blocked in m["hitl"].items():
            mode, thr, tier = key.split("|")
            if mode == "block" and thr == "interactive" and blocked:
                self.assertEqual(m["quarantine"][f"1|{tier}|0|enforce"], "gate", key)
        # strict: quarantine gates a tier HITL (default threshold) lets through
        self.assertFalse(m["hitl"]["block|interactive|write"])
        self.assertEqual(m["quarantine"]["1|write|0|enforce"], "gate")
        # negative: HITL off blocks nothing
        self.assertFalse(any(v for k, v in m["hitl"].items() if k.startswith("off|")))

    def test_modules_fully_annotated(self) -> None:
        for name in MODULES:
            self.assertEqual(unannotated((ACCESS / name).read_text()), [], name)

    def test_annotation_checker_negative(self) -> None:
        self.assertEqual(unannotated("def f(a, b: int) -> int:\n    return 1\n"), ["f"])
        self.assertEqual(unannotated("def g(a: int):\n    return 1\n"), ["g"])
        self.assertEqual(unannotated("def h(a: int) -> int:\n    return a\n"), [])

    def test_mypy_strict_clean(self) -> None:
        try:
            import mypy  # noqa: F401
        except ImportError:
            self.skipTest("mypy not installed")
        with tempfile.TemporaryDirectory() as cache:
            r = subprocess.run([sys.executable, "-m", "mypy", "--strict", "--cache-dir", cache,
                                *[str(ACCESS / m) for m in MODULES]], cwd=PIPE, capture_output=True, text=True,
                               env={**os.environ, "MYPYPATH": str(PIPE)})
        self.assertEqual(r.returncode, 0, r.stdout[-2000:])

    def test_no_symbol_renamed(self) -> None:
        for mod, names in ((policy, ("_hitl_block_reason", "_dispatch_pdp_reason", "_dispatch_quota_reason",
                                     "needs_approval", "configure")),
                           (firewall, ("_classify_verb_taint", "_session_is_tainted", "_is_external_url")),
                           (quarantine, ("evaluate", "QuarantineVerdict", "normalize_mode", "quarantined_extract"))):
            for n in names:
                self.assertTrue(hasattr(mod, n), n)


GOLDEN = r'''{"firewall": {"mcp.clean|{}": [false, ""], "mcp.tainted|{}": [true, "mcp_web:mcp.tainted"], "open_url|null": [false, ""], "open_url|{\"url\": \"\"}": [false, ""], "open_url|{\"url\": \"//evil.example.com\"}": [true, "external_open_url://evil.example.com"], "open_url|{\"url\": \"file:///etc/passwd\"}": [false, ""], "open_url|{\"url\": \"ftp://ftp.example.org\"}": [true, "external_open_url:ftp://ftp.example.org"], "open_url|{\"url\": \"http://\"}": [false, ""], "open_url|{\"url\": \"http://127.0.0.1:8700/v1\"}": [true, "external_open_url:http://127.0.0.1:8700/v1"], "open_url|{\"url\": \"http://[::1]/\"}": [false, ""], "open_url|{\"url\": \"http://allow.example.com/\"}": [false, ""], "open_url|{\"url\": \"http://example.com/x\"}": [true, "external_open_url:http://example.com/x"], "open_url|{\"url\": \"http://localhost/\"}": [false, ""], "open_url|{\"url\": \"http://nas.lan/\"}": [false, ""], "open_url|{\"url\": \"http://svc.local/\"}": [false, ""], "open_url|{\"url\": \"http://x.internal\"}": [false, ""], "open_url|{\"url\": \"https://a.b.c:8443/p\"}": [true, "external_open_url:https://a.b.c:8443/p"], "open_url|{\"url\": \"not a url\"}": [false, ""], "powershell_run|{}": [true, "powershell_output"], "read_file|null": [false, ""], "text_view|{\"path\": \"/etc/shadow\"}": [true, "text_view_system:/etc/"], "text_view|{\"path\": \"/home/x\"}": [false, ""], "web_fetch|{}": [true, "web_fetch_external"]}, "hitl": {"audit|interactive|bogus": false, "audit|interactive|interactive": false, "audit|interactive|read": false, "audit|interactive|write": false, "audit|read|bogus": false, "audit|read|interactive": false, "audit|read|read": false, "audit|read|write": false, "audit|write|bogus": false, "audit|write|interactive": false, "audit|write|read": false, "audit|write|write": false, "block|interactive|bogus": true, "block|interactive|interactive": true, "block|interactive|read": false, "block|interactive|write": false, "block|read|bogus": true, "block|read|interactive": true, "block|read|read": true, "block|read|write": true, "block|write|bogus": true, "block|write|interactive": true, "block|write|read": false, "block|write|write": true, "off|interactive|bogus": false, "off|interactive|interactive": false, "off|interactive|read": false, "off|interactive|write": false, "off|read|bogus": false, "off|read|interactive": false, "off|read|read": false, "off|read|write": false, "off|write|bogus": false, "off|write|interactive": false, "off|write|read": false, "off|write|write": false}, "quarantine": {"0|bogus|0|audit": "proceed", "0|bogus|0|enforce": "proceed", "0|bogus|0|garbage": "proceed", "0|bogus|0|off": "proceed", "0|bogus|1|audit": "proceed", "0|bogus|1|enforce": "proceed", "0|bogus|1|garbage": "proceed", "0|bogus|1|off": "proceed", "0|interactive|0|audit": "proceed", "0|interactive|0|enforce": "proceed", "0|interactive|0|garbage": "proceed", "0|interactive|0|off": "proceed", "0|interactive|1|audit": "proceed", "0|interactive|1|enforce": "proceed", "0|interactive|1|garbage": "proceed", "0|interactive|1|off": "proceed", "0|read|0|audit": "proceed", "0|read|0|enforce": "proceed", "0|read|0|garbage": "proceed", "0|read|0|off": "proceed", "0|read|1|audit": "proceed", "0|read|1|enforce": "proceed", "0|read|1|garbage": "proceed", "0|read|1|off": "proceed", "0|write|0|audit": "proceed", "0|write|0|enforce": "proceed", "0|write|0|garbage": "proceed", "0|write|0|off": "proceed", "0|write|1|audit": "proceed", "0|write|1|enforce": "proceed", "0|write|1|garbage": "proceed", "0|write|1|off": "proceed", "1|bogus|0|audit": "audit", "1|bogus|0|enforce": "gate", "1|bogus|0|garbage": "proceed", "1|bogus|0|off": "proceed", "1|bogus|1|audit": "audit", "1|bogus|1|enforce": "gate", "1|bogus|1|garbage": "proceed", "1|bogus|1|off": "proceed", "1|interactive|0|audit": "audit", "1|interactive|0|enforce": "gate", "1|interactive|0|garbage": "proceed", "1|interactive|0|off": "proceed", "1|interactive|1|audit": "audit", "1|interactive|1|enforce": "gate", "1|interactive|1|garbage": "proceed", "1|interactive|1|off": "proceed", "1|read|0|audit": "proceed", "1|read|0|enforce": "proceed", "1|read|0|garbage": "proceed", "1|read|0|off": "proceed", "1|read|1|audit": "audit", "1|read|1|enforce": "gate", "1|read|1|garbage": "proceed", "1|read|1|off": "proceed", "1|write|0|audit": "audit", "1|write|0|enforce": "gate", "1|write|0|garbage": "proceed", "1|write|0|off": "proceed", "1|write|1|audit": "audit", "1|write|1|enforce": "gate", "1|write|1|garbage": "proceed", "1|write|1|off": "proceed"}, "url": {"": false, "//evil.example.com": true, "file:///etc/passwd": false, "ftp://ftp.example.org": true, "http://": false, "http://127.0.0.1:8700/v1": true, "http://[::1]/": false, "http://allow.example.com/": false, "http://example.com/x": true, "http://localhost/": false, "http://nas.lan/": false, "http://svc.local/": false, "http://x.internal": false, "https://a.b.c:8443/p": true, "not a url": false}}'''

if __name__ == "__main__":
    if "--dump-golden" in sys.argv:
        print(json.dumps(compute_matrix(), sort_keys=True))
    else:
        unittest.main()
