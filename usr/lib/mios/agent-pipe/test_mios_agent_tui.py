# AI-hint: Checks of the monitor's Python widgets that no screen can show; the program itself is tested from Rust.
# AI-related: /usr/lib/mios/mios_agent_tui.py, /usr/libexec/mios/mios-mon.py, src/mios-rs/mios-tests/src/terminal_tmux/agent_tui.rs
# AI-functions: TestAgentTui

import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))
from mios_agent_tui import peer_name, service_strip, sync_rows
from textual.app import App
from textual.events import MouseScrollDown
from textual.widgets import DataTable, TabbedContent

spec = importlib.util.spec_from_file_location("mios_monitor_test", ROOT / "usr/libexec/mios/mios-mon.py")
monitor = sys.modules[spec.name] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(monitor)


class TestAgentTui(unittest.IsolatedAsyncioTestCase):
    def test_registry_published_without_a_host_socket(self):
        with tempfile.NamedTemporaryFile() as f, \
             patch.object(monitor, "registry_responding", return_value=True) as probe:
            lines = monitor.listener_rows([("registry", 8420, False), ("other", 8650, False)], [f.name])
            probe.assert_called_once_with(8420)
        self.assertIn("registry API", lines[0])
        self.assertIn("no local TCP", lines[1])
        with patch("http.client.HTTPConnection") as conn:
            response = conn.return_value.getresponse.return_value
            response.status = 200
            response.getheader.return_value = None
            self.assertFalse(monitor.registry_responding(8420))
            response.getheader.return_value = "registry/2.0"
            self.assertTrue(monitor.registry_responding(8420))

    def test_service_strip_shows_only_whole_labels(self):
        palette = {"success": "green", "muted": "grey50", "error": "red", "warning": "yellow"}
        states = {"miosd": "active", "AI": "failed"}
        self.assertIn("× AI failed", service_strip(states, 100, palette).plain)
        self.assertEqual(service_strip(states, 17, palette).plain, "  ● miosd active")
        self.assertEqual(service_strip(states, 3, palette).plain, "")

    def test_a_peer_with_a_role_is_named_after_it(self):
        self.assertEqual(peer_name({"kind": "agy", "label": "Any · Active Orchestrator"}), "Agy Orchestrator")

    async def test_user_wheel_between_refresh_and_layout_wins_over_saved_anchor(self):
        class TableApp(App):
            def compose(self):
                yield DataTable(id="anchor", cursor_type="row")
            def on_mount(self):
                self.query_one(DataTable).add_column("Wide values", width=100)

        app = TableApp()
        async with app.run_test(size=(34, 12)) as pilot:
            table = app.query_one(DataTable)
            rows = [(f"row-{i:02}", (f"Value {i}",)) for i in range(70)]
            sync_rows(table, rows, ordered=True)
            await pilot.pause()
            table.move_cursor(row=45, scroll=False)
            table.scroll_to(x=13, y=30, animate=False, force=True, immediate=True)
            await pilot.pause()
            with patch.object(table, "clear", wraps=table.clear) as clear, \
                 patch.object(table, "update_cell", wraps=table.update_cell) as update:
                sync_rows(table, rows, ordered=True)
                clear.assert_not_called()
                update.assert_not_called()
            await pilot.pause()
            callbacks = []
            reordered = rows[55:56] + rows[:55] + rows[56:]
            # Delay just this refresh's final-layout callback so actual wheel
            # dispatch deterministically arrives in the vulnerable interval.
            with patch.object(table, "call_after_refresh", side_effect=lambda callback: callbacks.append(callback)):
                sync_rows(table, reordered, ordered=True)
            self.assertEqual(len(callbacks), 1)
            self.assertEqual(table.ordered_rows[int(table.scroll_y)].key.value, "row-30")
            self.assertEqual(table.scroll_x, 13)
            before = table.scroll_y
            table.post_message(MouseScrollDown(table, 2, 2, 0, 1, 0, False, False, False))
            await pilot.pause()
            self.assertGreater(table.scroll_y, before, "dispatch the real widget wheel handler")
            wheel_position = (table.scroll_x, table.scroll_y)
            for callback in callbacks:
                callback()
            await pilot.pause()
            self.assertEqual((table.scroll_x, table.scroll_y), wheel_position)
            self.assertEqual(table.coordinate_to_cell_key(table.cursor_coordinate).row_key.value, "row-45")

    async def test_hidden_monitor_logs_bound_pending_and_rendered_history(self):
        # Most log views have never received a nonzero size while another tab
        # is selected. RichLog's max_lines alone does not bound their queue.
        with patch.object(monitor, "monitor_sources_config", return_value={"scrollback_rows": 100}):
            app = monitor.MiosMonitorApp(ui_mode="clients", collectors=False, observer=lambda: {
                "agents": [], "panes": [], "messages": [], "errors": []})
            async with app.run_test(size=(140, 40)) as pilot:
                logs = list(app.query(monitor.MonitorLog))
                self.assertEqual({log.id for log in logs},
                                 {"ai-log-box", "log-box", "flash-log-box"})
                for log in logs:
                    self.assertEqual(log.max_lines, 100)
                    for index in range(500):
                        log.write(f"retained-{index:04}")
                    self.assertLessEqual(len(log._deferred_renders), 100, log.id)
                    self.assertLessEqual(len(log.lines), 100, log.id)
                for tab, log_id in (("tab-agents", "ai-log-box"), ("tab-global", "log-box"),
                                    ("tab-flash", "flash-log-box")):
                    app.query_one(TabbedContent).active = tab
                    await pilot.pause()
                    log = app.query_one("#" + log_id, monitor.MonitorLog)
                    self.assertTrue(log.lines, log_id)
                    self.assertLessEqual(len(log.lines), 100, log_id)
                    self.assertFalse(log._deferred_renders, log_id)
                    text = "".join(segment.text for segment in log.lines[-1])
                    self.assertIn("retained-0499", text, log_id)


if __name__ == "__main__":
    unittest.main(verbosity=2)
