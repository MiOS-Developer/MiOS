#!/usr/bin/env python3
# AI-hint: Verifies that every open MiOS monitor dashboard shares one git/observer probe per interval instead of each spawning its own (CPU and battery regression guard).
# AI-related: /usr/libexec/mios/mios-mon.py, usr/share/mios/mios.toml, mios.toml [terminal.desktop.views]

import ast
import io
import types
import fcntl
import importlib.machinery
import importlib.util
import os
import sys
import tempfile
import time
import tomllib
import unittest
from pathlib import Path
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "usr/lib/mios"))


def _load_source(loader):
    """Execute a SourceFileLoader's file as a module: Python 3.15 removed load_module()."""
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    sys.modules[loader.name] = module
    loader.exec_module(module)
    return module


monitor = _load_source(importlib.machinery.SourceFileLoader(
    "mios_mon_shared_probe", str(ROOT / "usr/libexec/mios/mios-mon.py")))

INTERVALS = {"terminal": {"desktop": {"views": {"logs": {"poll_s": 60}, "agents": {"poll_s": 60}}}}}


def _expire(path):
    old = time.time() - 120
    os.utime(path, (old, old))


class MonitorLauncher(unittest.TestCase):
    def test_only_unsupported_native_options_select_textual(self):
        probe = types.SimpleNamespace(stdout='{"observation_command":["probe"],"observation_request":{"config":{}}}')
        for status, expected in ((0, 0), (64, None), (1, 1)):
            with (
                self.subTest(status=status),
                patch.object(sys, "argv", ["mios-mon.py", "--monitor"]),
                patch.dict(os.environ, {"TMUX_PANE": "%17", "MIOS_COMPACT": "0", "MIOS_DASH_SERVICES": "0"}),
                patch.object(sys.stdout, "isatty", return_value=True),
                patch.object(monitor, "TEXTUAL_AVAILABLE", True),
                patch.object(monitor, "monitor_config", return_value={}),
                patch.object(monitor.os, "access", return_value=True),
                patch.object(monitor.subprocess, "run", return_value=probe),
                patch.object(monitor, "run_workspace_monitor", return_value=status) as native,
                patch.object(monitor, "_run_monitor_app", return_value=None) as fallback,
            ):
                self.assertEqual(monitor.main(), expected)
                native.assert_awaited_once()
                self.assertEqual(fallback.call_count, int(status == 64))

    def test_failed_client_can_retry_without_redirecting_login(self):
        child = types.SimpleNamespace(returncode=1)
        success = types.SimpleNamespace(returncode=0)
        display = {"BROWSER": "/fixture/open-link", "DISPLAY": ":9", "WAYLAND_DISPLAY": "wayland-8"}
        for windows in (False, True):
            with (
                self.subTest(windows=windows),
                patch.object(monitor, "IS_WINDOWS", windows),
                patch.dict(os.environ, display, clear=True),
                patch.object(monitor.subprocess, "run", side_effect=[child, success]) as launch,
                patch.object(sys.stdin, "isatty", return_value=True),
                patch.object(sys.stdout, "isatty", return_value=True),
                patch.object(sys, "stderr", io.StringIO()) as errors,
                patch("builtins.input", return_value="R") as prompt,
            ):
                monitor._launch_workspace_head("fixture")
                self.assertEqual(launch.call_count, 2)
                prompt.assert_called_once()
                self.assertIn("status 1", errors.getvalue())
                for call in launch.call_args_list:
                    self.assertEqual(call.args[0][-3:], ["/usr/bin/mios", "agent", "fixture"])
                    if windows:
                        self.assertIn("MIOS_AGENT_ROLE=head", call.args[0])
                    self.assertEqual(call.kwargs, {"check": False, "env": dict(display, MIOS_AGENT_ROLE="head")})
                self.assertNotIn("MIOS_AGENT_ROLE", os.environ)

    def test_head_failure_never_reads_piped_input_or_replays_output(self):
        for tty_in, tty_out in ((False, False), (False, True), (True, False)):
            with (
                self.subTest(tty_in=tty_in, tty_out=tty_out),
                patch.object(sys.stdin, "isatty", return_value=tty_in),
                patch.object(sys.stdout, "isatty", return_value=tty_out),
                patch.object(sys, "stderr", io.StringIO()) as errors,
                patch.object(monitor.subprocess, "run", side_effect=OSError("private-value")),
                patch("builtins.input") as prompt,
            ):
                monitor._launch_workspace_head("fixture")
                prompt.assert_not_called()
                self.assertIn("Could not start fixture", errors.getvalue())
                self.assertNotIn("private-value", errors.getvalue())

    def test_interrupt_success_and_eof_do_not_relaunch(self):
        for result, pause in ((0, False), (130, False), (-2, False), (KeyboardInterrupt(), False),
                              (69, EOFError()), (-9, KeyboardInterrupt()), (1, "")):
            with (
                self.subTest(result=result),
                patch.object(sys.stdin, "isatty", return_value=True),
                patch.object(sys.stdout, "isatty", return_value=True),
                patch.object(sys, "stderr", io.StringIO()),
                patch.object(monitor.subprocess, "run", side_effect=[
                    result if isinstance(result, BaseException) else types.SimpleNamespace(returncode=result)
                ]) as launch,
                patch("builtins.input", side_effect=[pause]) as prompt,
            ):
                monitor._launch_workspace_head("fixture")
                self.assertEqual(launch.call_count, 1)
                self.assertEqual(prompt.call_count, int(pause is not False))

    def test_head_failure_returns_to_chooser_after_acknowledgement(self):
        request = {"agents": [{"name": "fixture", "installed": True}]}
        events = []

        def choose(**kwargs):
            events.append("chooser")
            return "fixture" if len(events) == 1 else None

        def acknowledge(prompt):
            events.append("acknowledged")
            return ""

        with (
            patch.object(sys, "argv", ["mios-mon.py", "--client-chooser"]),
            patch.object(sys.stdin, "isatty", return_value=True),
            patch.object(sys.stdout, "isatty", return_value=True),
            patch.object(sys, "stderr", io.StringIO()) as errors,
            patch.object(monitor, "TEXTUAL_AVAILABLE", True),
            patch.object(monitor, "_monitor_request", return_value=request),
            patch.object(monitor, "_run_monitor_app", side_effect=choose),
            patch.object(monitor.subprocess, "run", return_value=types.SimpleNamespace(returncode=69)),
            patch("builtins.input", side_effect=acknowledge),
        ):
            self.assertIsNone(monitor.main())
            self.assertEqual(events, ["chooser", "acknowledged", "chooser"])
            self.assertIn("status 69", errors.getvalue())


class WorkspaceTurns(unittest.TestCase):
    def test_shared_turn_takes_precedence_over_local_pane(self):
        row = dict(agent_id="worker", online=True, workspace_role="worker",
                   task_id="task_1", turn="waiting", node="blade")
        pane = {"worker": dict(state="running", pane="%3", task="old")}
        for local, receipts in ((True, pane), (True, {}), (False, pane)):
            row["workspace_local"] = local
            view = monitor.workspace_frame({"agents": [row]}, receipts, {"task_1": "Build"})
            self.assertEqual((view["workers"], view["running"]), (1, 0))
            item, = view["rows"]
            self.assertEqual(item["state"], "waiting")
            self.assertEqual(item["remote"], not local)
            self.assertEqual("pane" in item, bool(receipts) and local)
            self.assertIn("Build", item["name"])


class AgentStripCollectorTests(unittest.TestCase):
    def test_agent_view_collects_visible_telemetry_and_services_but_paused_does_not(self):
        # Exercise the actual methods without requiring a display or optional TUI imports.
        tree = ast.parse((ROOT / "usr/libexec/mios/mios-mon.py").read_text())
        app = next(n for n in ast.walk(tree) if isinstance(n, ast.ClassDef) and n.name == "MiosMonitorApp")
        methods = [n for n in app.body if isinstance(n, ast.FunctionDef) and n.name in
                   {"start_collectors", "update_telemetry", "async_update_services"}]
        namespace = {"get_services": lambda: []}
        exec(compile(ast.Module(body=methods, type_ignores=[]), "monitor-collectors", "exec"), namespace)
        calls = []
        fake = types.SimpleNamespace(collectors_enabled=True, desktop_panel=False, client_chooser=False,
            _titles_initialized=True, _collection_paused=False, _current_active_tab=lambda: "tab-agents",
            _ensure_agent_events_collector=lambda: calls.append("agents"),
            _ensure_telemetry_collector=lambda: calls.append("telemetry"),
            _ensure_services_collector=lambda: calls.append("services"),
            _start_snapshot=lambda name, collect, apply: calls.append(name) or True,
            collect_telemetry=lambda: {}, apply_telemetry=lambda data: None, apply_services=lambda data: None)
        for name in ("logs", "build", "flash", "telemetry", "services", "agent_events"):
            setattr(fake, "_" + name + "_started", False)
        namespace["start_collectors"](fake)
        self.assertEqual(calls, ["agents", "telemetry", "services"])
        self.assertTrue(namespace["update_telemetry"](fake))
        self.assertTrue(namespace["async_update_services"](fake))
        calls.clear()
        fake._collection_paused = True
        self.assertFalse(namespace["update_telemetry"](fake))
        self.assertFalse(namespace["async_update_services"](fake))
        self.assertEqual(calls, [])


class BuildDiscoveryTests(unittest.TestCase):
    def test_variant_glob_and_explicit_override(self):
        with tempfile.TemporaryDirectory(prefix="mios-monitor-build-") as root:
            directory = Path(root, "mios-canary-build")
            directory.mkdir()
            log = directory / "build.log"
            log.write_text("build running")
            excluded = directory / "credentials.txt"
            excluded.write_text("not a build log")
            policy = {"monitor": {"build": {"log_dirs": [root + "/mios-*-build"], "patterns": ["build*.log"]}}}
            self.assertEqual([p for _, p in monitor.discover_build_logs(policy, {})], [str(log)])
            self.assertEqual(monitor.discover_build_logs({"monitor": {"build": {"log_dirs": [], "patterns": []}}}, {}), [])
            override = Path(root, "custom.log")
            override.touch()
            self.assertIn(str(override), [p for _, p in monitor.discover_build_logs(policy, {"MIOS_BUILD_LOG": str(override)})])
            log.unlink()
            (directory / "build-dead.log").symlink_to(log)
            (directory / "build-directory.log").mkdir()
            self.assertEqual(monitor.discover_build_logs(policy, {}), [])


class SharedProbeTests(unittest.TestCase):
    def setUp(self):
        self.runtime = tempfile.TemporaryDirectory()
        self.addCleanup(self.runtime.cleanup)
        env = patch.dict(os.environ, {"XDG_RUNTIME_DIR": self.runtime.name})
        env.start()
        self.addCleanup(env.stop)
        self.calls = 0

    def produce(self):
        self.calls += 1
        return f"value-{self.calls}"

    def cache(self, name="probe"):
        return Path(self.runtime.name, "mios-mon", f"{name}.json")

    def test_dashboards_share_one_probe_per_interval(self):
        # Positive: many dashboards inside one interval cause a single probe.
        for _ in range(12):
            self.assertEqual(monitor._shared_probe("probe", 60, self.produce), "value-1")
        self.assertEqual(self.calls, 1)
        self.assertEqual(self.cache().stat().st_mode & 0o777, 0o600)
        self.assertEqual(Path(self.runtime.name, "mios-mon").stat().st_mode & 0o777, 0o700)

    def test_expired_results_are_probed_again(self):
        monitor._shared_probe("probe", 60, self.produce)
        _expire(self.cache())
        self.assertEqual(monitor._shared_probe("probe", 60, self.produce), "value-2")
        self.assertEqual(self.calls, 2)

    def test_a_busy_probe_is_reused_not_duplicated(self):
        # Negative control: while another dashboard holds the lock, an expired
        # cache is returned as-is and no second probe is spawned.
        monitor._shared_probe("probe", 60, self.produce)
        _expire(self.cache())
        with open(str(self.cache()) + ".lock", "a") as holder:
            fcntl.flock(holder, fcntl.LOCK_EX)
            self.assertEqual(monitor._shared_probe("probe", 60, self.produce), "value-1")
        self.assertEqual(self.calls, 1)

    def test_without_a_runtime_directory_each_call_probes_directly(self):
        for runtime in ("", "relative/runtime", os.path.join(self.runtime.name, "absent")):
            with self.subTest(runtime=runtime), patch.dict(os.environ, {"XDG_RUNTIME_DIR": runtime}):
                before = self.calls
                monitor._shared_probe("probe", 60, self.produce)
                monitor._shared_probe("probe", 60, self.produce)
                self.assertEqual(self.calls, before + 2)

    def test_a_shared_or_redirected_cache_directory_is_never_trusted(self):
        # Negative control: a group/world-accessible or symlinked cache directory
        # is not a private channel, so each dashboard probes for itself.
        directory = Path(self.runtime.name, "mios-mon")
        directory.mkdir(mode=0o700)
        os.chmod(directory, 0o755)
        monitor._shared_probe("probe", 60, self.produce)
        monitor._shared_probe("probe", 60, self.produce)
        self.assertEqual(self.calls, 2)
        self.assertFalse(self.cache().exists())
        directory.rmdir()
        elsewhere = Path(self.runtime.name, "elsewhere")
        elsewhere.mkdir(mode=0o700)
        directory.symlink_to(elsewhere, target_is_directory=True)
        monitor._shared_probe("probe", 60, self.produce)
        self.assertEqual(self.calls, 3)
        self.assertEqual(list(elsewhere.iterdir()), [])

    def test_a_symlinked_cache_entry_is_not_read(self):
        monitor._shared_probe("probe", 60, self.produce)
        planted = Path(self.runtime.name, "planted.json")
        planted.write_text('{"value": "planted"}', encoding="utf-8")
        self.cache().unlink()
        self.cache().symlink_to(planted)
        self.assertEqual(monitor._shared_probe("probe", 60, self.produce), "value-2")
        self.assertEqual(self.calls, 2)

    def test_poll_intervals_come_from_ssot_and_reject_non_positive(self):
        good = {"terminal": {"desktop": {"views": {"logs": {"poll_s": 45}, "agents": {"poll_s": 7}}}}}
        with patch.object(monitor, "monitor_config", return_value=good):
            self.assertEqual(monitor._monitor_interval("git_poll_s", 30), 45.0)
            self.assertEqual(monitor._monitor_interval("agent_poll_s", 5), 7.0)
        for bad in (0, -1, float("inf")):
            with self.subTest(bad=bad), patch.object(
                    monitor, "monitor_config", return_value={"terminal": {"desktop": {"views": {"logs": {"poll_s": bad}}}}}):
                with self.assertRaises(ValueError):
                    monitor._monitor_interval("git_poll_s", 30)
        shipped = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.assertGreater(shipped["terminal"]["desktop"]["views"]["logs"]["poll_s"], 0)
        self.assertGreater(shipped["terminal"]["desktop"]["views"]["agents"]["poll_s"], 0)
        self.assertFalse(hasattr(monitor, "_GIT_STATUS_TTL_S"), "the git cadence is read from the SSOT only")


class DashboardProbeTests(unittest.TestCase):
    """The footer git status and the agent observer each run once per interval for all dashboards."""

    def setUp(self):
        self.runtime = tempfile.TemporaryDirectory()
        self.addCleanup(self.runtime.cleanup)
        self.repo = tempfile.TemporaryDirectory()
        self.addCleanup(self.repo.cleanup)
        for patcher in (patch.dict(os.environ, {"XDG_RUNTIME_DIR": self.runtime.name}),
                        patch.object(monitor, "monitor_config", return_value=INTERVALS),
                        patch.object(monitor, "_resolve_git_dir", return_value=self.repo.name)):
            patcher.start()
            self.addCleanup(patcher.stop)
        self.addCleanup(self.fresh_dashboard)
        self.fresh_dashboard()

    @staticmethod
    def fresh_dashboard():
        """Forget this process's own caches, as a newly opened dashboard would."""
        monitor._GIT_STATUS_CACHE = "[dim]Git state loading...[/]"
        monitor._GIT_STATUS_CACHE_TS = 0.0
        monitor._AGENT_SNAPSHOT_CACHE = None

    def test_git_status_is_one_scan_per_interval_across_dashboards(self):
        status = "## main\nM  staged.txt\n M modified.txt\n?? new.txt\n"
        with patch.object(monitor.subprocess, "check_output", return_value=status) as scan:
            lines = set()
            for _ in range(5):
                self.fresh_dashboard()
                lines.add(monitor._resolve_git_status())
        self.assertEqual(scan.call_count, 1)
        self.assertEqual(lines, {"Branch: main | [green]1 staged[/] | [yellow]1 mod[/] | [dim]1 untracked[/]"})

    def test_a_dashboard_waiting_on_a_peer_keeps_its_last_git_line(self):
        # Negative control: nothing is published yet and a peer holds the lock,
        # so this dashboard neither scans nor replaces its line with nothing.
        directory = Path(self.runtime.name, "mios-mon")
        directory.mkdir(mode=0o700)
        with patch.object(monitor.subprocess, "check_output") as scan:
            locks = []
            try:
                for name in self.git_cache_names():
                    holder = open(directory / f"{name}.json.lock", "a")
                    locks.append(holder)
                    fcntl.flock(holder, fcntl.LOCK_EX)
                self.assertEqual(monitor._resolve_git_status(), "[dim]Git state loading...[/]")
                self.assertEqual(monitor._GIT_STATUS_CACHE_TS, 0.0, "the next pass asks again")
            finally:
                for holder in locks:
                    holder.close()
        scan.assert_not_called()

    def git_cache_names(self):
        import hashlib
        return ["git-status-" + hashlib.sha256(os.path.realpath(self.repo.name).encode()).hexdigest()[:16]]

    def test_agent_observation_is_one_run_per_interval_across_dashboards(self):
        snapshot = ([{"id": "a:1", "agent_id": "a:1"}], [{"text": "hi"}], [{"pane": "s:0:1"}])
        with patch.object(monitor, "_collect_agent_and_mcp_data", return_value=snapshot) as observe:
            seen = []
            for _ in range(5):
                self.fresh_dashboard()
                seen.append(monitor.get_agent_and_mcp_data())
        self.assertEqual(observe.call_count, 1)
        self.assertTrue(all(view == tuple(list(part) for part in snapshot) for view in seen), seen)
        agents, messages, panes = seen[-1]
        self.assertEqual(agents[0]["id"], "a:1")

    def test_a_busy_observer_keeps_the_last_view_and_asks_again_next_frame(self):
        snapshot = ([{"id": "a:1"}], [], [])
        with patch.object(monitor, "_collect_agent_and_mcp_data", return_value=snapshot) as observe:
            first = monitor.get_agent_and_mcp_data()
            # The interval lapsed and the peer that holds the lock has not published yet.
            Path(self.runtime.name, "mios-mon", "agents-observe.json").unlink()
            monitor._AGENT_SNAPSHOT_CACHE = (float("-inf"), first)
            with open(Path(self.runtime.name, "mios-mon", "agents-observe.json.lock"), "a") as holder:
                fcntl.flock(holder, fcntl.LOCK_EX)
                self.assertEqual(monitor.get_agent_and_mcp_data(), first)
                self.assertEqual(monitor._AGENT_SNAPSHOT_CACHE[0], float("-inf"))
            self.assertEqual(observe.call_count, 1)
            self.assertEqual(monitor.get_agent_and_mcp_data(), first)
            self.assertEqual(observe.call_count, 2, "once the peer is gone this dashboard probes")

    def test_a_first_dashboard_waiting_on_a_peer_shows_an_empty_view(self):
        directory = Path(self.runtime.name, "mios-mon")
        directory.mkdir(mode=0o700)
        with patch.object(monitor, "_collect_agent_and_mcp_data") as observe, \
                open(directory / "agents-observe.json.lock", "a") as holder:
            fcntl.flock(holder, fcntl.LOCK_EX)
            self.assertEqual(monitor.get_agent_and_mcp_data(), ([], [], []))
        observe.assert_not_called()

    def test_observer_failures_still_surface(self):
        with patch.object(monitor, "_collect_agent_and_mcp_data",
                          side_effect=RuntimeError("Agent observation unavailable")):
            with self.assertRaises(RuntimeError):
                monitor.get_agent_and_mcp_data()
        self.assertFalse(Path(self.runtime.name, "mios-mon", "agents-observe.json").exists())


if __name__ == "__main__":
    unittest.main()
