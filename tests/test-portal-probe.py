#!/usr/bin/env python3
# AI-hint: Positive and negative controls for usr/libexec/mios/mios-portal-probe, the MiOS-Portal live layout/egress probe: hermetic checks that its socket sampler sees a non-loopback peer (a connected UDP socket to TEST-NET-1 sends nothing), that its resolver-log parser and loopback test classify hosts right, and that its console patterns are the builder smoke's; with MIOS_PORTAL_LIVE=1 it also runs the probe against the installed app (layout + egress must pass) and plants egress (must fail).
# AI-related: usr/libexec/mios/mios-portal-probe, usr/share/mios/portal-build/mios-portal-build-inner, usr/share/mios/mios.toml
"""Hermetic by default; the live cases launch a headless instance of their own (never the operator's)."""

import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.environ.get("MIOS_ROOT") or os.path.normpath(os.path.join(HERE, ".."))
PROBE = os.path.join(REPO, "usr/libexec/mios/mios-portal-probe")
INNER = os.path.join(REPO, "usr/share/mios/portal-build/mios-portal-build-inner")
LIVE = os.environ.get("MIOS_PORTAL_LIVE") == "1"


def load_probe():
    loader = importlib.machinery.SourceFileLoader("mios_portal_probe", PROBE)
    spec = importlib.util.spec_from_loader("mios_portal_probe", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


P = load_probe()

# Lines from a real smoke log of a build whose policies were refused (20261017T033628Z), and clean ones.
BAD_LINES = [
    "console.error: Policies: \n",
    "  Unable to set preference services.settings.server. Preference not allowed for stability reasons.\n",
    "console.warn: services.settings: Ignoring preference override of remote settings server\n",
]
CLEAN_LINES = [
    "*** You are running in headless mode.\n",
    'console.error: AboutHomeStartupCache: "requestCache called with no _procManager!"\n',
    "Missing chrome or resource URL: resource://gre/modules/UpdateServiceStub.sys.mjs\n",
]


class TestSocketSampler(unittest.TestCase):
    def test_negative_a_non_loopback_peer_is_reported(self):
        # connect() on UDP only records the peer; no packet leaves the host.
        s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            s.connect(("192.0.2.1", 9))
            peers = P.socket_peers([os.getpid()])
        finally:
            s.close()
        self.assertTrue(any(p.startswith("192.0.2.1:9 ") for p in peers), peers)

    def test_positive_loopback_peers_are_not_egress(self):
        srv = socket.socket()
        srv.bind(("127.0.0.1", 0))
        srv.listen(1)
        cli = socket.create_connection(srv.getsockname())
        acc, _ = srv.accept()
        try:
            peers = P.socket_peers([os.getpid()])
        finally:
            for x in (cli, acc, srv):
                x.close()
        self.assertEqual([p for p in peers if "127.0.0.1" in p], [])


class TestResolverLog(unittest.TestCase):
    LOG = (
        "2026-10-17 17:01:52.800704 UTC - [Parent 1: Socket Thread]: D/nsHostResolver Resolving host "
        "[localhost]<^partitionKey=%28http%2Clocalhost%29> type 0. [this=7fa0]\n"
        "2026-10-17 17:01:52.915478 UTC - [Parent 1: Socket Thread]: D/nsHostResolver Resolving host [127.0.0.1] type 0.\n"
        "2026-10-17 17:01:53.000000 UTC - [Parent 1: Socket Thread]: D/nsHostResolver Resolving host [aus5.mozilla.org] type 0.\n"
    )

    def test_parse_and_classify(self):
        with tempfile.TemporaryDirectory() as d:
            with open(os.path.join(d, "moz-resolver.log.moz_log"), "w") as fh:
                fh.write(self.LOG)
            with open(os.path.join(d, "moz-resolver.log.child-1.moz_log"), "w") as fh:
                fh.write("")
            hosts = P.resolved_hosts(d)
        self.assertEqual(hosts, {"localhost", "127.0.0.1", "aus5.mozilla.org"})
        self.assertEqual(sorted(h for h in hosts if not P._host_is_local(h)), ["aus5.mozilla.org"])

    def test_loopback_names(self):
        for h in ("localhost", "127.0.0.1", "::1", "[::1]", "app.localhost"):
            self.assertTrue(P._host_is_local(h), h)
        for h in ("192.0.2.1", "mios-egress-probe.invalid", "localhost.example.com", "content-signature-2.cdn.mozilla.net"):
            self.assertFalse(P._host_is_local(h), h)


class TestConsolePatterns(unittest.TestCase):
    def test_probe_patterns_catch_refused_policies_only(self):
        for ln in BAD_LINES:
            self.assertTrue(any(p.search(ln) for p in P.CONSOLE_FAILURES), ln)
        for ln in CLEAN_LINES:
            self.assertFalse(any(p.search(ln) for p in P.CONSOLE_FAILURES), ln)

    def test_builder_smoke_uses_the_same_patterns(self):
        with open(INNER, encoding="utf-8") as fh:
            m = re.search(r"^SMOKE_CONSOLE_FAILURES='([^']+)'", fh.read(), re.M)
        self.assertTrue(m, "SMOKE_CONSOLE_FAILURES is gone from the builder smoke")
        for ln in BAD_LINES + CLEAN_LINES:
            r = subprocess.run(["grep", "-qE", m.group(1)], input=ln, text=True)
            self.assertEqual(r.returncode == 0, any(p.search(ln) for p in P.CONSOLE_FAILURES), ln)



class TestLayoutSurfaceChecks(unittest.TestCase):
    def _valid_tools(self):
        return [
            {"view": "mios-app-portal", "miosApp": "mios-app-portal", "label": "Portal",
             "x": 8, "y": 680, "w": 32, "h": 32, "shown": True},
            {"view": "mios-app-settings", "miosApp": "mios-app-settings", "label": "MiOS Settings",
             "x": 8, "y": 720, "w": 32, "h": 32, "shown": True},
            {"view": "mios-app-ai-chat", "miosApp": "mios-app-ai-chat", "label": "Portal AI Chat",
             "x": 8, "y": 760, "w": 32, "h": 32, "shown": True},
        ]

    def test_positive_footer_tools_collapsed_and_expanded(self):
        st = {"inner": {"w": 1440, "h": 810}, "tools": self._valid_tools()}
        self.assertEqual(P.check_footer_tools("tabs-shown", st, {"right": 49}), [])
        self.assertEqual(P.check_footer_tools("tabs-shown", st, {"right": 242}), [])

    def test_negative_clipped_footer_button_in_collapsed_rail_fails(self):
        tools = self._valid_tools()
        tools[2]["y"] = 829  # off-screen below 810px window
        st = {"inner": {"w": 1440, "h": 810}, "tools": tools}
        errs = P.check_footer_tools("tabs-shown", st, {"right": 49})
        self.assertTrue(any("clipped or off-screen" in e for e in errs), errs)

    def test_negative_firefox_builtin_sidebar_tool_fails(self):
        tools = self._valid_tools()
        tools[0] = {"view": "viewBookmarksSidebar", "miosApp": "", "x": 8, "y": 680, "w": 32, "h": 32, "shown": True}
        st = {"inner": {"w": 1440, "h": 810}, "tools": tools}
        errs = P.check_footer_tools("tabs-shown", st, {"right": 49})
        self.assertTrue(any("Firefox built-in tool" in e for e in errs), errs)

    def test_positive_chat_surface_valid(self):
        rv = {
            "inner": {"w": 1440, "h": 810},
            "boxes": {"#sidebar-box": {"x": 1060, "y": 40, "w": 380, "h": 770, "right": 1440}},
            "chat": {
                "loaded": True,
                "href": "chrome://browser/content/genai/chat.html",
                "panel": {"x": 1070, "y": 80, "w": 360, "h": 720, "shown": True},
                "messages": {"x": 1070, "y": 80, "w": 360, "h": 660, "shown": True},
                "input": {"x": 1070, "y": 756, "w": 290, "h": 34, "shown": True},
                "send": {"x": 1366, "y": 756, "w": 64, "h": 34, "shown": True},
                "summarizeShown": False,
                "remoteBrowserShown": False,
                "hasNotFound": False,
            },
        }
        self.assertEqual(P.check_chat_surface(rv), [])

    def test_negative_chat_404_or_summarize_button_fails(self):
        rv = {
            "inner": {"w": 1440, "h": 810},
            "boxes": {"#sidebar-box": {"x": 1060, "y": 40, "w": 380, "h": 770, "right": 1440}},
            "chat": {
                "loaded": True,
                "href": "chrome://browser/content/genai/chat.html",
                "panel": None,
                "messages": None,
                "input": None,
                "send": None,
                "summarizeShown": True,
                "remoteBrowserShown": True,
                "hasNotFound": True,
            },
        }
        errs = P.check_chat_surface(rv)
        self.assertTrue(any("Summarize page" in e for e in errs), errs)
        self.assertTrue(any("Not Found" in e for e in errs), errs)
        self.assertTrue(any("input" in e for e in errs), errs)

    def test_positive_smartwindow_surface_with_mios_ai_valid(self):
        rv = {
            "inner": {"w": 1440, "h": 810},
            "boxes": {"#sidebar-box": {"x": 1060, "y": 0, "w": 380, "h": 810, "right": 1440}},
            "chat": {
                "loaded": True,
                "smartWindow": True,
                "mode": "sidebar",
                "href": "chrome://browser/content/aiwindow/aiWindow.html",
                "panel": {"x": 1074, "y": 80, "w": 352, "h": 710, "shown": True},
                "messages": {"x": 1074, "y": 120, "w": 352, "h": 540, "shown": True},
                "input": {"x": 1080, "y": 690, "w": 330, "h": 34, "shown": True},
                "send": {"x": 1380, "y": 730, "w": 38, "h": 32, "shown": True},
                "modelSelect": {
                    "x": 1160, "y": 730, "w": 140, "h": 28, "shown": True,
                    "label": "MiOS-AI (granite4.1:8b)",
                    "miosAi": True,
                },
                "summarizeShown": False,
                "remoteBrowserShown": False,
                "hasNotFound": False,
            },
        }
        self.assertEqual(P.check_chat_surface(rv), [])

    def test_negative_smartwindow_missing_mios_ai_model_select_fails(self):
        rv = {
            "inner": {"w": 1440, "h": 810},
            "boxes": {"#sidebar-box": {"x": 1060, "y": 0, "w": 380, "h": 810, "right": 1440}},
            "chat": {
                "loaded": True,
                "smartWindow": True,
                "mode": "sidebar",
                "href": "chrome://browser/content/aiwindow/aiWindow.html",
                "panel": {"x": 1074, "y": 80, "w": 352, "h": 710, "shown": True},
                "messages": {"x": 1074, "y": 120, "w": 352, "h": 540, "shown": True},
                "input": {"x": 1080, "y": 690, "w": 330, "h": 34, "shown": True},
                "send": {"x": 1380, "y": 730, "w": 38, "h": 32, "shown": True},
                "modelSelect": {
                    "x": 1160, "y": 730, "w": 140, "h": 28, "shown": True,
                    "label": "Qwen3",
                    "miosAi": False,
                },
                "summarizeShown": False,
                "remoteBrowserShown": False,
                "hasNotFound": False,
            },
        }
        errs = P.check_chat_surface(rv)
        self.assertTrue(any("MiOS-AI model selector" in e for e in errs), errs)


class TestPanelChecks(unittest.TestCase):
    LAYOUT = {"chat_at_end": True, "tabs_min_width_px": 200, "chat_min_width_px": 300, "panel_min_height_px": 224}
    SPLIT = {"height": 0.618, "tabs": 0.236, "chat": 0.382, "gap": 8, "paper": 1.414, "radius": 28}

    def states(self):
        def box(x, w, hidden):
            return {"x": x, "y": 155, "w": w, "h": 501, "right": x + w, "hidden": hidden, "glass": True, "light": True, "radius": 28}

        def state(tabs_shown, chat_shown, page_x=0):
            return {"inner": {"w": 1440, "h": 810}, "px": 1, "content": {"x": page_x, "y": 0, "w": 1440 - page_x, "h": 810},
                    "edgesArePage": [not tabs_shown, not chat_shown], "pageCut": False, "goesOn": page_x > 0,
                    "address": {"shown": "localhost:8700/#/settings", "page": "localhost"},
                    "boxes": {"#sidebar-container": box(8 if tabs_shown else -235, 219, not tabs_shown),
                              "#sidebar-box": box(1078 if chat_shown else 1448, 354, not chat_shown)}}

        states = {"panels-hidden": state(False, False), "tabs-shown": state(True, False), "tabs-pinned": state(True, False, 219),
                  "chat-shown": state(False, True), "panels-hidden-again": state(False, False)}
        states["tabs-pinned"]["boxes"]["#sidebar-container"].update(x=0, right=219, y=0, h=810, radius=0)
        return states

    def test_positive_hidden_by_default_and_shown_at_their_edges(self):
        self.assertEqual(P.check_panels(self.states(), self.LAYOUT, self.SPLIT), [])

    def test_positive_lengths_are_the_desktops(self):
        # A smaller text size makes the browser's pixels smaller than the desktop's.
        states = self.states()
        for state in states.values():
            state["px"] = 1.25
            for part in (state["inner"], state["content"], *state["boxes"].values()):
                for key in ("x", "y", "w", "h", "right", "radius"):
                    if key in part:
                        part[key] *= 1.25
        self.assertEqual(P.check_panels(states, self.LAYOUT, self.SPLIT), [])

    def test_negative_each_wrong_state_is_reported(self):
        def shown_at_startup(s):
            s["panels-hidden"]["boxes"]["#sidebar-box"]["hidden"] = False

        def takes_clicks(s):
            s["panels-hidden-again"]["edgesArePage"] = [True, False]

        def wrong_width(s):
            s["chat-shown"]["boxes"]["#sidebar-box"].update(x=1126, w=306)

        def card_in_a_strip(s):
            s["tabs-pinned"]["boxes"]["#sidebar-container"].update(y=155, h=501)

        def gap_outside_pinned(s):
            s["tabs-pinned"]["boxes"]["#sidebar-container"].update(x=8, right=227)

        def not_centred(s):
            s["tabs-shown"]["boxes"]["#sidebar-container"]["y"] = 8

        def wrong_side(s):
            s["tabs-shown"]["boxes"]["#sidebar-container"].update(x=1213, right=1432)

        def page_left_out(s):
            s["tabs-shown"]["pageCut"] = True

        def page_not_seen(s):
            s["chat-shown"]["boxes"]["#sidebar-box"]["glass"] = False

        def small_corners(s):
            s["tabs-shown"]["boxes"]["#sidebar-container"]["radius"] = 23.7

        def no_edge_light(s):
            s["chat-shown"]["boxes"]["#sidebar-box"]["light"] = False

        def long_address(s):
            s["tabs-shown"]["address"]["shown"] = "http://localhost:8700"

        def nothing_under_pinned(s):
            s["tabs-pinned"]["goesOn"] = False

        def page_resized(s):
            s["chat-shown"]["content"]["w"] = 1060

        def page_under_pinned(s):
            s["tabs-pinned"]["content"].update(x=0, w=1440)

        for change, needle in ((shown_at_startup, "panels-hidden: #sidebar-box is shown"), (takes_clicks, "takes clicks"),
                               (wrong_width, "306x501, SSOT 354x501"), (card_in_a_strip, "219x501, SSOT 219x810"), (gap_outside_pinned, "not on the left"),
                               (not_centred, "not in the middle"), (wrong_side, "not on the left"),
                               (page_left_out, "left out"), (page_not_seen, "does not see the page"),
                               (small_corners, "edge of the desktop's windows"), (no_edge_light, "edge of the desktop's windows"),
                               (long_address, "the address starts with"), (nothing_under_pinned, "nothing of the page is under"),
                               (page_resized, "the page is not at 0, 1440x810"),
                               (page_under_pinned, "the page is not at 219, 1221x810")):
            with self.subTest(change=change.__name__):
                states = self.states()
                change(states)
                errs = P.check_panels(states, self.LAYOUT, self.SPLIT)
                self.assertTrue(any(needle in e for e in errs), errs)


class TestBeyondChecks(unittest.TestCase):
    """A page at 200, 0, scrolled to 900, 1350: squares of 90, red, green and blue in turn."""
    VIEW = {"left": 200, "zoom": 1, "x": 900, "y": 1350}
    POINTS = [(245 + 90 * at, 675) for at in range(6)] + [(155, 45)]
    # The squares at column 10, 11, ... of row 22, and at column 9 of row 15.
    SEEN = [(9, 9, 120), (120, 9, 9), (9, 120, 9)] * 2 + [(120, 9, 9)]

    def test_positive_the_glass_shows_what_the_page_has_there(self):
        self.assertEqual(P.check_beyond("x", self.VIEW, self.POINTS, self.SEEN), [])

    def test_negative_another_part_of_the_page_or_none_is_reported(self):
        self.assertIn("7 of 7", P.check_beyond("x", {**self.VIEW, "y": 1260}, self.POINTS, self.SEEN)[0])
        self.assertIn("only 0 points", P.check_beyond("x", self.VIEW, [], [])[0])


@unittest.skipUnless(LIVE, "set MIOS_PORTAL_LIVE=1 to launch headless MiOS-Portal instances")
class TestLive(unittest.TestCase):
    def probe(self, *argv):
        out = tempfile.mkdtemp(prefix="portal-probe-", dir=os.environ.get("MIOS_PORTAL_PROBE_DIR"))
        if not os.environ.get("MIOS_PORTAL_PROBE_DIR"):
            # Evidence is opt-in: only a caller-supplied MIOS_PORTAL_PROBE_DIR keeps the output.
            self.addCleanup(shutil.rmtree, out, True)
        r = subprocess.run([sys.executable, "-I", PROBE, *argv, "--out", out], capture_output=True, text=True, timeout=600)
        with open(os.path.join(out, "result.json"), encoding="utf-8") as fh:
            return r, json.load(fh)

    def test_positive_layout(self):
        r, res = self.probe("layout")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertTrue(res["ok"])

    def test_positive_what_comes_next_in_a_page_lies_under_the_pinned_panels(self):
        r, res = self.probe("beyond")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_positive_the_browser_still_asks_an_assistant_on_the_web(self):
        r, res = self.probe("assistants")
        self.assertEqual(r.returncode, 0, r.stderr)

    def test_positive_no_egress(self):
        r, res = self.probe("egress")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertIn("firefox-bin", res["tracked_processes"].values())

    def test_negative_planted_lookup_fails(self):
        r, res = self.probe("egress", "--seconds", "20", "--plant-url", "http://mios-egress-probe.invalid/")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("mios-egress-probe.invalid", res["non_loopback_hosts"])

    def test_negative_planted_socket_fails(self):
        r, res = self.probe("egress", "--seconds", "20", "--plant-url", "http://192.0.2.1/")
        self.assertNotEqual(r.returncode, 0)
        self.assertTrue(any(p.startswith("192.0.2.1:80 ") for p in res["non_loopback_peers"]), res["non_loopback_peers"])


if __name__ == "__main__":
    unittest.main()
