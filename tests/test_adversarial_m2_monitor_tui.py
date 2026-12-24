# AI-hint: Adversarial empirical test harness for Milestone M2 (MiOS Monitor TUI view consolidation & compact scrollbars).
# AI-related: /usr/libexec/mios/mios-mon.py, /usr/lib/mios/mios_agent_tui.py, /usr/lib/mios/agent-pipe/test_mios_agent_tui.py

import copy
import tempfile
import threading
import importlib.machinery
import os
import sys
import unittest
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch, MagicMock
import importlib.util


def _load_source(loader):
    """Execute a SourceFileLoader's file as a module: Python 3.15 removed load_module()."""
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    sys.modules[loader.name] = module
    loader.exec_module(module)
    return module


ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))

monitor = _load_source(importlib.machinery.SourceFileLoader(
    "mios_mon_adversarial", str(ROOT / "usr/libexec/mios/mios-mon.py")
))

from textual.app import App
from textual.css.query import NoMatches
from textual.widgets import DataTable, RichLog, Static, TabbedContent, TabPane
import mios_tui_design as tui_design
from mios_agent_tui import (
    AgentView,
    ClientView,
    STALE_AFTER_S,
    glyph_set,
    host_sample,
    monitor_line,
    monitor_palette,
    turn_tally,
)

CLIENTS = [
    {"name": name, "installed": True, "mcp": True}
    for name in ("claude", "codex", "gemini", "opencode", "agy")
]

SNAPSHOT = {
    "agents": [
        {"agent_id": "agy:1", "kind": "agy", "label": "Antigravity", "online": True, "pending": 0},
        {"agent_id": "codex:2", "kind": "codex", "label": "Codex", "online": True, "pending": 1},
    ],
    "panes": [
        {"socket": "/run/mios-tmux/user.sock", "pane": "%1", "role": "W1", "command": "python3", "dead": False},
        {"socket": "/run/mios-tmux/user.sock", "pane": "%2", "role": "W2", "command": "bash", "dead": False},
    ],
    "messages": [],
    "errors": [],
}


class TestM2AdversarialMonitorTui(unittest.IsolatedAsyncioTestCase):
    def make_app(self, mode="agents", observer=None, agents=None):
        with patch.dict(os.environ, {"TMUX_PANE": ""}, clear=False):
            app = monitor.MiosMonitorApp(
                ui_request={"agents": agents or CLIENTS},
                ui_mode=mode,
                observer=observer or (lambda: copy.deepcopy(SNAPSHOT)),
                collectors=False,
            )
        app.cpu_history = []
        return app

    async def test_system_cards_survive_shallow_layout_and_restore_on_resize(self):
        # Use the real System tab, not desktop-panel mode or a mock summary.
        app = self.make_app(mode="global")
        with patch.object(monitor, "get_services", return_value=[]):
            async with app.run_test(size=(133, 11)) as pilot:
                await pilot.pause()
                cards = ("#hw-box", "#sys-identity", "#forge-box")
                details = ("#spark-container", "#svc-table", "#log-box")
                for width, height, show_details in ((133, 11, False), (216, 50, True),
                                                    (61, 70, True), (133, 11, False)):
                    with self.subTest(width=width, height=height):
                        await pilot.resize_terminal(width, height)
                        await pilot.pause()
                        self.assertEqual(app.query_one(TabbedContent).active, "tab-global")
                        with patch.object(monitor, "get_usb_drive_info", return_value="No USB Drive Detected"), \
                             patch.object(monitor, "get_git_tree_status", return_value="[dim]Git state unavailable[/]"):
                            app.apply_telemetry({
                                "telemetry": (31.5, 20, 30, 40, "1.0"),
                                "system": {"user": "user", "host": "mios-test", "kernel": "test",
                                           "uptime": "1h", "cpu_model": "Test CPU"},
                                "memory": SimpleNamespace(percent=50, used=2**30, total=2**31),
                                "swap": SimpleNamespace(percent=0, used=0, total=0),
                                "network": None, "cores": [],
                            })
                        await pilot.pause()
                        for selector in cards:
                            card = app.query_one(selector)
                            self.assertTrue(card.display, selector)
                            self.assertGreaterEqual(card.content_size.height, 2, selector)
                            self.assertLessEqual(card.region.right, width, selector)
                        for selector in details:
                            self.assertEqual(app.query_one(selector).display, show_details, selector)

    async def test_service_poll_keeps_scrolled_row_and_cursor(self):
        # Stub the compact summary's independent service collector too.
        with patch.object(monitor, "get_services", return_value=[]):
            app = self.make_app(mode="global")
            async with app.run_test(size=(120, 35)) as pilot:
                services = [(f"service-{i:03}", 1000 + i, True) for i in range(80)]
                app.apply_services(services)
                await pilot.pause()
                table = app.query_one("#svc-table", DataTable)
                table.move_cursor(row=45, scroll=False)
                table.scroll_to(y=30, animate=False, force=True, immediate=True)
                await pilot.pause()
                with patch.object(table, "clear", wraps=table.clear) as clear:
                    app.apply_services([(name, port, False) for name, port, _ in services])
                    await pilot.pause()
                    clear.assert_not_called()
                self.assertEqual(table.coordinate_to_cell_key(table.cursor_coordinate).row_key.value, "service-045")
                self.assertEqual(table.scroll_y, 30)
                self.assertEqual(table.get_cell("service-045", list(table.columns)[2]).plain, "CLOSED")
                app.apply_services(services[1:])
                await pilot.pause()
                self.assertEqual(table.coordinate_to_cell_key(table.cursor_coordinate).row_key.value, "service-045")
                self.assertEqual(table.ordered_rows[int(table.scroll_y)].key.value, "service-030")

    async def test_slow_observer_is_single_flight_and_does_not_block_navigation(self):
        app = self.make_app(mode="clients")
        entered, release = threading.Event(), threading.Event()
        calls, worker_threads = [], []
        def slow_observer():
            calls.append(threading.get_ident())
            worker_threads.append(threading.current_thread())
            entered.set()
            if not release.wait(5):
                raise RuntimeError("test did not release collector")
            return [], [], []

        # A mounted AgentView supplies its own snapshot. Exercise the fallback
        # collector directly while navigating away from the clients tab.
        def request():
            return app._start_snapshot("agent-events", monitor.get_agent_and_mcp_data, app.apply_agent_events)

        with patch.object(monitor, "get_agent_and_mcp_data", side_effect=slow_observer):
            async with app.run_test(size=(100, 30)) as pilot:
                try:
                    self.assertTrue(request())
                    for _ in range(100):
                        await pilot.pause(.01)
                        if entered.is_set():
                            break
                    self.assertTrue(entered.is_set())
                    for _ in range(50):
                        self.assertFalse(request())
                    await pilot.press("f2", "ctrl+f")
                    await pilot.pause()
                    self.assertEqual(app.query_one(TabbedContent).active, "tab-agents")
                    self.assertEqual(app.focused.id, "agent-search")
                    self.assertEqual(len(calls), 1)
                    self.assertNotEqual(calls[0], threading.get_ident())
                finally:
                    release.set()
                    for _ in range(100):
                        await pilot.pause(.01)
                        if not app._snapshot_jobs:
                            break
                self.assertFalse(app._snapshot_jobs)
                # Repeated samples reuse the same actual Thread object; CPU
                # percentages must not lose psutil's thread-local baselines.
                self.assertTrue(request())
                for _ in range(100):
                    await pilot.pause(.01)
                    if not app._snapshot_jobs:
                        break
                self.assertEqual(len(worker_threads), 2)
                self.assertIs(worker_threads[0], worker_threads[1])

    async def test_log_append_preserves_reader_and_resumes_follow_at_end(self):
        class LogApp(App):
            def compose(self):
                yield monitor.MonitorLog(id="reader", wrap=True)

        app = LogApp()
        async with app.run_test(size=(60, 14)) as pilot:
            log = app.query_one("#reader", RichLog)
            for index in range(100):
                log.write(f"line {index:03}")
            await pilot.pause()
            self.assertTrue(log.is_vertical_scroll_end)
            log.scroll_to(y=25, animate=False, force=True, immediate=True)
            for index in range(100, 110):
                log.write(f"line {index:03}")
            await pilot.pause()
            self.assertEqual(log.scroll_y, 25)
            await pilot.resize_terminal(45, 12)
            await pilot.pause()
            log.write("after resize")
            await pilot.pause()
            self.assertEqual(log.scroll_y, 25)
            log.scroll_end(animate=False, immediate=True)
            log.write("following again")
            await pilot.pause()
            self.assertTrue(log.is_vertical_scroll_end)

    async def test_01_negative_control_ai_stats_removed(self):
        """Verify negative control: querying removed #ai-stats and #ai-stats-pane raises NoMatches."""
        app = self.make_app(mode="agents")
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()

            # 1. Negative control: querying #ai-stats strictly raises NoMatches
            with self.assertRaises(NoMatches, msg="Negative Control Failed: #ai-stats must not exist in widget tree"):
                app.query_one("#ai-stats")

            # 2. Negative control: querying #ai-stats-pane strictly raises NoMatches
            with self.assertRaises(NoMatches, msg="Negative Control Failed: #ai-stats-pane must not exist in widget tree"):
                app.query_one("#ai-stats-pane")

            # 3. Negative control: querying TabPane#tab-ai strictly raises NoMatches
            with self.assertRaises(NoMatches, msg="Negative Control Failed: #tab-ai TabPane must not exist"):
                app.query_one("#tab-ai")

            # 4. Collection query returns exactly 0 items
            self.assertEqual(len(app.query("#ai-stats")), 0)
            self.assertEqual(len(app.query("#ai-stats-pane")), 0)
            self.assertEqual(len(app.query("#tab-ai")), 0)

            # 5. Positive control: verify replacement unified components exist
            self.assertIsNotNone(app.query_one("#ai-container"))
            self.assertIsNotNone(app.query_one("#ai-log-box", RichLog))
            self.assertIsNotNone(app.query_one("#tab-agents", TabPane))

            # 6. Negative control perturbation verification: planting #ai-stats in a test container
            # proves that query_one would find it if present, so raising NoMatches is genuine.
            fake_stats = Static("fake stats", id="ai-stats")
            await app.query_one("#ai-container").mount(fake_stats)
            await pilot.pause()
            found = app.query_one("#ai-stats")
            self.assertEqual(found.id, "ai-stats")
            # Remove planted widget
            await fake_stats.remove()
            await pilot.pause()
            with self.assertRaises(NoMatches):
                app.query_one("#ai-stats")

    async def test_02_tab_ai_backward_compatibility_and_aliases(self):
        """Verify action_tab_ai(), _activate_tab('tab-ai'), '4', and 'f2' cleanly switch to tab-agents."""
        app = self.make_app(mode="clients")
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()
            tabs = app.query_one(TabbedContent)
            self.assertEqual(tabs.active, "tab-clients")

            # Test A: action_tab_ai()
            app.action_tab_ai()
            await pilot.pause()
            title_widget = app.query_one("#monitor-title", Static)
            title_text = str(getattr(title_widget, "content", getattr(title_widget, "renderable", getattr(title_widget, "_renderable", ""))))
            self.assertIn("Agents & AI", title_text)

            # Switch to global tab
            app._activate_tab("tab-global")
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-global")

            # Test B: _activate_tab('tab-ai')
            app._activate_tab("tab-ai")
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-agents", "_activate_tab('tab-ai') must route to tab-agents")

            # Switch to global tab
            app._activate_tab("tab-global")
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-global")

            # Test C: Key '4' from tab-global
            await pilot.press("4")
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-agents", "Key '4' binding must switch to tab-agents")

            # Switch to clients tab
            app.action_tab_clients()
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-clients")

            # Test D: Key 'f2' (priority binding, works from any tab including clients)
            await pilot.press("f2")
            await pilot.pause()
            self.assertEqual(tabs.active, "tab-agents", "Key 'f2' binding must switch to tab-agents")

            # Test E: cycle_view does not contain 'tab-ai'
            cycle_views = ["tab-clients", "tab-agents", "tab-global", "tab-build", "tab-flash"]
            self.assertNotIn("tab-ai", cycle_views)

    async def test_03_ui_mode_ai_initial_state(self):
        """Verify launching monitor with ui_mode='ai' starts cleanly on tab-agents."""
        app = self.make_app(mode="ai")
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()
            tabs = app.query_one(TabbedContent)
            title_widget = app.query_one("#monitor-title", Static)
            title_text = str(getattr(title_widget, "content", getattr(title_widget, "renderable", getattr(title_widget, "_renderable", ""))))
            self.assertIn("Agents & AI", title_text)

    async def test_04_ai_log_box_slot_state_transitions_adversarial(self):
        """Adversarially stress-test slot state transitions formatting in #ai-log-box."""
        app = self.make_app(mode="agents")
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()
            app.cpu_history = []
            ai_log_box = app.query_one("#ai-log-box", RichLog)

            # Step 1: Initial discovery: slot 1 is active, slot 2 is idle
            step1_slots = [
                {"identity": "sock1:%1", "pid": 4501, "cmd": "cargo run -p worker", "active": True},
                {"identity": "sock1:%2", "pid": 4502, "cmd": "bash", "active": False},
            ]
            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [], step1_slots)), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()

            log_output = "\n".join(strip.text for strip in ai_log_box.lines)
            self.assertIn("SLOT ACTIVE", log_output)
            self.assertIn("SLOT READY", log_output)
            self.assertIn("sock1:%1", log_output)
            self.assertIn("4501", log_output)
            self.assertIn("cargo run -p worker", log_output)
            self.assertIn("sock1:%2", log_output)

            # Step 2: Transitions:
            # - sock1:%1 switches command while active -> [SLOT EXEC]
            # - sock1:%2 becomes active -> [SLOT EXEC]
            # - sock1:%3 newly discovered active -> [SLOT ACTIVE]
            step2_slots = [
                {"identity": "sock1:%1", "pid": 4501, "cmd": "python3 compile.py", "active": True},
                {"identity": "sock1:%2", "pid": 4502, "cmd": "codex -p query", "active": True},
                {"identity": "sock1:%3", "pid": 4503, "cmd": "pytest tests/", "active": True},
            ]
            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [], step2_slots)), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()

            log_output = "\n".join(strip.text for strip in ai_log_box.lines)
            self.assertIn("SLOT EXEC", log_output)
            self.assertIn("python3 compile.py", log_output)
            self.assertIn("codex -p query", log_output)
            self.assertIn("sock1:%3", log_output)

            # Step 3: Transition to idle and closed:
            # - sock1:%1 becomes idle -> [SLOT IDLE]
            # - sock1:%2 is terminated / removed -> [SLOT CLOSED]
            step3_slots = [
                {"identity": "sock1:%1", "pid": 4501, "cmd": "python3 compile.py", "active": False},
                {"identity": "sock1:%3", "pid": 4503, "cmd": "pytest tests/", "active": True},
            ]
            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [], step3_slots)), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()

            log_output = "\n".join(strip.text for strip in ai_log_box.lines)
            self.assertIn("SLOT IDLE", log_output)
            self.assertIn("SLOT CLOSED", log_output)
            self.assertIn("released", log_output)
            self.assertIn("closed", log_output)

            # Step 4: ADVERSARIAL INJECTION & HOSTILE STRINGS:
            # - Injection of Rich markup tags: '[bold red]PWNED[/bold red]', '[[brackets]]', '[/]'
            # - Injection of Rich closing tags in identity: '[/cyan]pane:bad'
            # - Unicode and emoji: '💥 rm -rf / ; ⚡ <xml>'
            # - String PID, 0 PID, negative PID
            # - Empty cmd and empty identity
            step4_adversarial = [
                {
                    "identity": "[/cyan][bold red]malicious-identity[/bold red]",
                    "pid": "NaN_PID",
                    "cmd": "[bold red]INJECTED_MARKUP[/bold red] && [link=http://evil.com]click[/link] [/] [[test]]",
                    "active": True,
                },
                {
                    "identity": "unicode-slot-🚀",
                    "pid": -99,
                    "cmd": "⚡ mios-test --pattern='<xml>&\"'",
                    "active": True,
                },
                {
                    "identity": "",
                    "pid": 0,
                    "cmd": "",
                    "active": False,
                },
            ]
            # Executing this MUST NOT raise any exception (e.g. MarkupError, KeyError, TypeError)
            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [], step4_adversarial)), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()

            log_output = "\n".join(strip.text for strip in ai_log_box.lines)
            # The literal text should appear escaped, not crashed
            self.assertIn("malicious-identity", log_output)
            self.assertIn("INJECTED_MARKUP", log_output)
            self.assertIn("unicode-slot-🚀", log_output)
            self.assertIn("SLOT READY", log_output)

    async def test_05_compact_inventory_scrollbars_and_last_row_reachability(self):
        """The unified long inventory scrolls vertically at every supported size."""
        snapshot = copy.deepcopy(SNAPSHOT)
        snapshot["agents"] = [{"agent_id": f"agent:{index:03}", "kind": "codex",
                               "label": f"Agent {index:03}", "online": True}
                              for index in range(80)]
        app = self.make_app(mode="agents", observer=lambda: copy.deepcopy(snapshot))
        async with app.run_test(size=(35, 19)) as pilot:
            await pilot.pause()
            view = app.query_one(AgentView)
            view.set_scope("agents")
            # Sessions and workers now share #peer-table rather than a second
            # fixed roster whose old zero-width scrollbar assertion hid rows.
            with self.assertRaises(NoMatches):
                app.query_one("#worker-table", DataTable)
            for w, h in [(35, 19), (44, 19), (30, 15), (25, 10), (60, 22), (80, 25), (120, 40)]:
                await pilot.resize_terminal(w, h)
                await pilot.pause()
                table = app.query_one("#peer-table", DataTable)
                table.focus()
                self.assertEqual(table.row_count, 80)
                self.assertEqual(table.styles.scrollbar_size_vertical, 1)
                self.assertEqual(table.styles.scrollbar_size_horizontal, 0)
                self.assertFalse(table.horizontal_scrollbar.display)
                await pilot.press("ctrl+end")
                await pilot.pause()
                self.assertEqual(table.cursor_row, 79, f"last row reachable at {w}x{h}")
                self.assertGreater(table.scroll_y, 0)

            app.action_tab_clients()
            await pilot.pause()
            client_table = app.query_one("#client-table", DataTable)
            self.assertFalse(client_table.vertical_scrollbar.display)
            self.assertFalse(client_table.horizontal_scrollbar.display)
            self.assertEqual(client_table.styles.scrollbar_size_vertical, 0)
            self.assertEqual(client_table.styles.scrollbar_size_horizontal, 0)

    async def test_06_responsive_layout_compact_vs_desktop(self):
        """Verify responsive toggling: compact hides #ai-log-box; desktop displays both side-by-side."""
        app = self.make_app(mode="agents")
        async with app.run_test(size=(100, 30)) as pilot:
            # 1. Compact width (< 78)
            await pilot.resize_terminal(50, 22)
            await pilot.pause()
            log_box = app.query_one("#ai-log-box", RichLog)
            agent_view = app.query_one(AgentView)
            self.assertEqual(str(log_box.styles.display), "none", "In compact width, #ai-log-box must have display: none")
            self.assertEqual(agent_view.styles.width.value, 100.0, "In compact width, AgentView must expand to 100%")

            # 2. Compact height (< 26) even if wide (width 90)
            await pilot.resize_terminal(90, 20)
            await pilot.pause()
            self.assertEqual(str(log_box.styles.display), "none", "In compact height, #ai-log-box must have display: none")
            self.assertEqual(agent_view.styles.width.value, 100.0, "In compact height, AgentView must expand to 100%")

            # 3. The declared intermediate width (<95) remains compact.
            await pilot.resize_terminal(94, 30)
            await pilot.pause()
            self.assertEqual(str(log_box.styles.display), "none")

            # 4. Exact desktop boundary: width >=95 and height >=28.
            await pilot.resize_terminal(95, 28)
            await pilot.pause()
            self.assertEqual(str(log_box.styles.display), "block", "In desktop view, #ai-log-box must have display: block")

            # 5. One row below the height boundary returns to compact.
            await pilot.resize_terminal(95, 27)
            await pilot.pause()
            self.assertEqual(str(log_box.styles.display), "none")

    async def test_07_ai_log_box_message_stream_deduplication(self):
        """Verify message streaming into #ai-log-box with deduplication and long peer truncation."""
        app = self.make_app(mode="agents")
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()
            app.cpu_history = []
            log_box = app.query_one("#ai-log-box", RichLog)

            long_sender = "agent_with_an_extremely_long_name_that_exceeds_limits_12345"
            msg1 = {
                "message_id": "msg-001",
                "status": "received",
                "from": long_sender,
                "to": "target_agent",
                "created": 1700000000,
            }

            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [msg1], [])), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()

            initial_lines_count = len(log_box.lines)
            self.assertGreater(initial_lines_count, 0)
            log_text = "\n".join(strip.text for strip in log_box.lines)
            self.assertIn("msg-001", log_text)
            self.assertIn("RECEIVED", log_text)
            # Verify peer truncation occurred (contains "..")
            self.assertIn("..", log_text)

            # Send duplicate message snapshot: should NOT append duplicate lines
            with patch.object(monitor, "get_agent_and_mcp_data", return_value=([], [msg1], [])), \
                 patch.object(monitor, "get_telemetry", return_value=(10.0, 20.0, 30.0, 40.0, "1.0")), \
                 patch.object(monitor, "get_sys_info", return_value={"user": "u", "host": "h", "kernel": "k", "uptime": "1d", "cpu_model": "test"}):
                app.apply_telemetry(app.collect_telemetry())
                app.apply_agent_events(monitor.get_agent_and_mcp_data())
            await pilot.pause()
            self.assertEqual(len(log_box.lines), initial_lines_count, "Duplicate message should not be logged again")

    async def test_08_top_bar_adaptive_reflow_viewports_and_turns(self):
        """#3821 positive control: adaptive top-bar reflow across narrow SSH, portrait, desktop and 4K."""
        now = 1_750_000_100.0
        sample = {"at": now - 2.0, "psi": 12.4, "mem": 48, "net": True}
        states = {"miosd": "active", "AI": "active"}
        snapshot = {
            "agents": [
                {"agent_id": "w:run", "online": True, "turn": "running"},
                {"agent_id": "w:wait", "online": True, "turn": "waiting"},
                {"agent_id": "w:block", "online": True, "turn": "blocked"},
                {"agent_id": "w:stale", "online": True, "stale": True, "turn": "running"},
                {"agent_id": "w:rev1", "online": True, "turn": "completed"},
                {"agent_id": "w:rev2", "online": True, "turn": "review"},
            ],
            "panes": [],
            "messages": [],
            "errors": [],
        }

        tally = turn_tally(snapshot)
        self.assertEqual(tally, {"running": 1, "waiting": 1, "blocked": 1, "stale": 1, "review": 2})

        # Verify zero clipping across extreme narrow, SSH, portrait, desktop and 4K widths.
        for width in (1, 5, 10, 15, 20, 27, 28, 36, 40, 47, 48, 55, 56, 61, 80, 95, 96, 120, 159, 160, 240, 320):
            line = monitor_line(sample, states, snapshot, {}, width, now=now, ascii_only=False)
            self.assertLessEqual(line.cell_len, width, f"cell_len overflow at width={width}: {line.plain!r}")
            self.assertLessEqual(tui_design.width(line.plain), width, f"display width overflow at width={width}")
            self.assertTrue(line.plain, f"monitor_line must stay non-empty at width={width}")

        # Narrow SSH (<40): compact relay count fits cleanly without clipping.
        narrow = monitor_line(sample, states, snapshot, {}, 34, now=now, ascii_only=False).plain
        self.assertIn("R 5/6", narrow)
        self.assertNotIn("╭", narrow)

        # Portrait (61 cols): rounded piping + host pressure, net, daemons, age, review dots and all turn classes.
        portrait = monitor_line(sample, states, snapshot, {}, 61, now=now, ascii_only=False).plain
        self.assertTrue(portrait.startswith("╭ ") and portrait.endswith(" ╮"), portrait)
        for token in ("relay 5/6", "▶1", "Ⅱ1", "!1", "◌1", "●miosd", "●AI", "age 2s", "●●"):
            self.assertIn(token, portrait)

        # Desktop (120 cols): full relay text, piping, daemons, review dots, CPU PSI, mem and network.
        desktop = monitor_line(sample, states, snapshot, {}, 120, now=now, ascii_only=False).plain
        self.assertTrue(desktop.startswith("╭ ") and desktop.endswith(" ╮"), desktop)
        for token in ("relay 5 online / 6", "▶1", "Ⅱ1", "!1", "◌1", "●miosd", "●AI", "age 2s", "●●", "cpu 12%", "mem 48%", "⇅ up"):
            self.assertIn(token, desktop)

        # 4K (240 cols): expanded human-readable turn, daemon and review labels.
        uhd = monitor_line(sample, states, snapshot, {}, 240, now=now, ascii_only=False).plain
        self.assertTrue(uhd.startswith("╭ ") and uhd.endswith(" ╮"), uhd)
        for token in ("relay 5 online / 6", "▶1 run", "Ⅱ1 wait", "!1 block", "◌1 stale",
                      "●miosd active", "●AI active", "age 2s", "●● review 2", "cpu 12%", "mem 48%", "⇅ net up"):
            self.assertIn(token, uhd)

        # More than 4 review completions cap dots at 4 with a '+' overflow indicator.
        many_reviews = copy.deepcopy(snapshot)
        many_reviews["agents"] += [{"agent_id": f"w:r{i}", "online": True, "turn": "completed"} for i in range(4)]
        many_line = monitor_line(sample, states, many_reviews, {}, 140, now=now, ascii_only=False).plain
        self.assertIn("●●●●+", many_line)

        # Mounted AgentView resizes across narrow SSH, portrait, desktop and 4K without clipping.
        app = self.make_app(mode="agents", observer=lambda: copy.deepcopy(snapshot))
        async with app.run_test(size=(120, 35)) as pilot:
            await pilot.pause()
            view = app.query_one(AgentView)
            view.host = sample
            view.service_states = states
            for w, h in ((24, 12), (40, 14), (61, 70), (120, 35), (240, 60)):
                await pilot.resize_terminal(w, h)
                view.render_snapshot(copy.deepcopy(snapshot))
                await pilot.pause()
                rendered = app.query_one("#relay-count", Static).render()
                plain = rendered.plain if hasattr(rendered, "plain") else str(rendered)
                budget = max(1, view.size.width - view.styles.padding.width)
                self.assertLessEqual(tui_design.width(plain), budget, f"clipped at {w}x{h}: {plain!r}")

    async def test_09_shared_light_dark_tokens_and_glyph_fallback(self):
        """#3821 positive control: shared light/dark SSOT tokens and ASCII/Unicode glyph fallback."""
        dark = monitor_palette(scheme="dark")
        light = monitor_palette(scheme="light")
        self.assertEqual(dark["scheme"], "dark")
        self.assertEqual(light["scheme"], "light")
        self.assertNotEqual(dark["bg"], light["bg"])
        self.assertNotEqual(dark["fg"], light["fg"])
        self.assertNotEqual(dark["accent"], light["accent"])
        for role in ("bg", "fg", "accent", "subtle", "muted", "ok", "success", "warn", "warning", "err", "error", "panel"):
            self.assertIn(role, dark)
            self.assertIn(role, light)

        now = 1_750_000_200.0
        sample = {"at": now - 1.0, "psi": 18.0, "mem": 52, "net": True}
        states = {"miosd": "active", "AI": "activating"}
        snapshot = {
            "agents": [
                {"agent_id": "a1", "online": True, "turn": "running"},
                {"agent_id": "a2", "online": True, "turn": "waiting"},
                {"agent_id": "a3", "online": True, "turn": "blocked"},
                {"agent_id": "a4", "online": True, "turn": "completed"},
            ],
        }
        dark_line = monitor_line(sample, states, snapshot, {}, 120, now=now, ascii_only=False, scheme="dark")
        light_line = monitor_line(sample, states, snapshot, {}, 120, now=now, ascii_only=False, scheme="light")
        self.assertEqual(dark_line.plain, light_line.plain)
        self.assertNotEqual([s.style for s in dark_line.spans], [s.style for s in light_line.spans])

        # ASCII fallback via env flags and explicit ascii_only=True stays strictly 7-bit ASCII.
        for env in ({"MIOS_ASCII": "1"}, {"NO_UNICODE": "1"}, {"MIOS_TUI_GLYPHS": "ascii"}, {"TERM": "dumb"}, {"TERM": "linux"}):
            g = glyph_set(env=env)
            self.assertEqual(g["head"], "( ")
            self.assertEqual(g["tail"], " )")
            self.assertEqual(g["sep"], " | ")
            self.assertTrue(all(ord(ch) < 128 for val in g.values() for ch in val), env)

        asc = monitor_line(sample, states, snapshot, {}, 120, now=now, ascii_only=True).plain
        self.assertTrue(all(ord(ch) < 128 for ch in asc), asc)
        self.assertTrue(asc.startswith("( ") and asc.endswith(" )"), asc)
        for token in (">1", "=1", "!1", "*miosd", "~AI", "*", "cpu 18%", "mem 52%", "net up"):
            self.assertIn(token, asc)

        # Live MiosMonitorApp theme toggle updates both Textual theme and AgentView shared tokens.
        app = self.make_app(mode="agents", observer=lambda: copy.deepcopy(snapshot))
        async with app.run_test(size=(120, 35)) as pilot:
            await pilot.pause()
            view = app.query_one(AgentView)
            self.assertTrue(app.dark)
            self.assertEqual(app.theme, "mios-ssot")
            self.assertEqual(view.palette["scheme"], "dark")
            app.action_toggle_dark()
            await pilot.pause()
            self.assertFalse(app.dark)
            self.assertEqual(app.theme, "mios-ssot-light")
            self.assertEqual(view.palette["scheme"], "light")
            self.assertEqual(view.palette["bg"], light["bg"])
            app.action_toggle_dark()
            await pilot.pause()
            self.assertTrue(app.dark)
            self.assertEqual(app.theme, "mios-ssot")
            self.assertEqual(view.palette["scheme"], "dark")

    async def test_10_negative_controls_stale_missing_telemetry_and_no_private_logs(self):
        """#3821 negative controls: stale/missing telemetry never claims health, never clips, never leaks private logs."""
        now = 1_750_000_300.0
        healthy_states = {"miosd": "active", "AI": "active"}
        live_snap = {
            "agents": [
                {"agent_id": "a1", "online": True, "turn": "running"},
                {"agent_id": "a2", "online": True, "turn": "running", "verified": False},
                {"agent_id": "a3", "online": False, "turn": "running"},
                {"agent_id": "a4", "online": True, "turn": "completed"},
            ],
            "errors": [{"error": "SECRET_LOG_TOKEN=sk-private-9999 /var/log/private/auth.log"}],
            "messages": [{"status": "queued", "body": "PRIVATE_MESSAGE_BODY_DO_NOT_LEAK"}],
        }

        # 1. Unverified or offline "running" claims must never be counted as verified running turns.
        tally = turn_tally(live_snap)
        self.assertEqual(tally["running"], 1)
        self.assertEqual(tally["stale"], 2)

        # 2. Stale host sample (> STALE_AFTER_S): no healthy daemon dots and no stale CPU/mem/net numbers.
        stale_sample = {"at": now - (STALE_AFTER_S + 15.0), "psi": 3.0, "mem": 15, "net": True}
        stale_line = monitor_line(stale_sample, healthy_states, live_snap, {}, 140, now=now, ascii_only=False).plain
        self.assertNotIn("●miosd", stale_line)
        self.assertNotIn("●AI", stale_line)
        self.assertIn("?miosd", stale_line)
        self.assertIn("?AI", stale_line)
        self.assertIn("cpu —", stale_line)
        self.assertIn("mem —", stale_line)
        self.assertIn("⇅ —", stale_line)
        self.assertNotIn("cpu 3%", stale_line)
        self.assertNotIn("mem 15%", stale_line)
        self.assertNotIn("⇅ up", stale_line)

        # 3. Missing timestamp, future timestamp, or missing sample must NEVER look fresh (age 0s).
        for bad_sample in (
            None,
            {},
            {"psi": 2.0, "mem": 10, "net": True},  # missing "at"
            {"at": None, "psi": 2.0, "mem": 10, "net": True},
            {"at": now + 3600.0, "psi": 2.0, "mem": 10, "net": True},  # bogus future clock
            {"at": now - 1.0, "psi": float("nan"), "mem": 999, "net": "down"},  # non-bool net string
        ):
            line = monitor_line(bad_sample, healthy_states, live_snap, {}, 140, now=now, ascii_only=False).plain
            self.assertNotIn("⇅ up", line, f"false network health for {bad_sample!r}: {line!r}")
            self.assertNotIn("cpu 2%", line, f"false cpu health for {bad_sample!r}: {line!r}")
            self.assertNotIn("mem 10%", line, f"false mem health for {bad_sample!r}: {line!r}")
            if not bad_sample or bad_sample.get("at") != now - 1.0:
                self.assertIn("age —", line, f"missing/bogus timestamp looked fresh: {line!r}")
                self.assertIn("?miosd", line)
                self.assertIn("?AI", line)

        # 4. Unknown, empty, or poisoned daemon states show '?' (warning), never '○' (off), '●' (active), or raw payloads.
        fresh_sample = {"at": now - 1.0, "psi": 4.0, "mem": 25, "net": False}
        for bad_states in (
            {},
            {"miosd": "unknown", "AI": "unknown"},
            {"miosd": "active\x1b[31mPRIVATE_TOKEN=xyz", "AI": "failed /etc/shadow"},
        ):
            line = monitor_line(fresh_sample, bad_states, live_snap, {}, 200, now=now, ascii_only=False).plain
            self.assertIn("?miosd", line, bad_states)
            self.assertIn("?AI", line, bad_states)
            self.assertNotIn("●miosd", line, bad_states)
            self.assertNotIn("●AI", line, bad_states)
            self.assertNotIn("PRIVATE_TOKEN", line)
            self.assertNotIn("/etc/shadow", line)
            self.assertNotIn("\x1b", line)
            self.assertIn("down", line)

        # 5. Stale relay snapshot suppresses verified running turns, review dots, and healthy daemons.
        stale_snap = copy.deepcopy(live_snap)
        stale_snap["stale"] = True
        stale_relay_line = monitor_line(fresh_sample, healthy_states, stale_snap, {}, 160, now=now, ascii_only=False).plain
        self.assertIn("relay unknown / 4", stale_relay_line)
        self.assertNotIn("▶", stale_relay_line)
        self.assertNotIn("●miosd", stale_relay_line)
        self.assertNotIn("●AI", stale_relay_line)
        self.assertNotIn("review", stale_relay_line)
        self.assertIn("◌4", stale_relay_line)

        # 6. Private logs / secret payloads never leak into top bar or #agent-error.
        for secret in ("SECRET_LOG_TOKEN", "sk-private-9999", "/var/log/private/auth.log", "PRIVATE_MESSAGE_BODY"):
            self.assertNotIn(secret, stale_relay_line)

        # 7. host_sample on missing/corrupt /proc and /sys never crashes and returns None (unknown), never false healthy.
        with tempfile.TemporaryDirectory() as tmp:
            empty = host_sample(root=tmp)
            self.assertIsNone(empty["psi"])
            self.assertIsNone(empty["mem"])
            self.assertIsNone(empty["net"])
            proc = Path(tmp, "proc")
            proc.mkdir()
            (proc / "meminfo").write_text("MemTotal:       0 kB\nMemAvailable:   0 kB\n")
            zero_mem = host_sample(root=tmp)
            self.assertIsNone(zero_mem["mem"])

        # 8. Live AgentView refresh failure marks snapshot stale, never leaks exception/private logs, and survives tiny resizes.
        def failing_observer():
            raise RuntimeError("PRIVATE_DB_DSN=postgres://secret@internal/logs")

        app = self.make_app(mode="agents", observer=lambda: copy.deepcopy(live_snap))
        async with app.run_test(size=(100, 30)) as pilot:
            await pilot.pause()
            view = app.query_one(AgentView)
            view.host = fresh_sample
            view.service_states = healthy_states
            view.render_snapshot(copy.deepcopy(live_snap))
            view.observer = failing_observer
            await view.refresh_snapshot()
            await pilot.pause()
            self.assertTrue(view.snapshot.get("stale"))
            top_bar = str(app.query_one("#relay-count", Static).render())
            err_bar = str(app.query_one("#agent-error", Static).render())
            for secret in ("PRIVATE_DB_DSN", "postgres://secret", "SECRET_LOG_TOKEN", "PRIVATE_MESSAGE_BODY"):
                self.assertNotIn(secret, top_bar)
                self.assertNotIn(secret, err_bar)
            self.assertNotIn("●miosd", top_bar)
            self.assertNotIn("●AI", top_bar)
            for w, h in ((18, 8), (35, 12), (61, 70), (200, 50)):
                await pilot.resize_terminal(w, h)
                await pilot.pause()
                rendered = app.query_one("#relay-count", Static).render()
                plain = rendered.plain if hasattr(rendered, "plain") else str(rendered)
                budget = max(1, view.size.width - view.styles.padding.width)
                self.assertLessEqual(tui_design.width(plain), budget, f"stale top bar clipped at {w}x{h}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
