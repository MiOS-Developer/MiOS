#!/usr/bin/env python3
# AI-hint: Verifies that every open MiOS monitor dashboard shares one git/observer probe per interval instead of each spawning its own (CPU and battery regression guard).
# AI-related: /usr/libexec/mios/mios-mon.py, usr/share/mios/mios.toml, mios.toml [terminal.monitor].git_poll_s agent_poll_s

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

INTERVALS = {"terminal": {"monitor": {"git_poll_s": 60, "agent_poll_s": 60}}}


def _expire(path):
    old = time.time() - 120
    os.utime(path, (old, old))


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
        good = {"terminal": {"monitor": {"git_poll_s": 45, "agent_poll_s": 7}}}
        with patch.object(monitor, "monitor_config", return_value=good):
            self.assertEqual(monitor._monitor_interval("git_poll_s", 30), 45.0)
            self.assertEqual(monitor._monitor_interval("agent_poll_s", 5), 7.0)
        for bad in (0, -1, float("inf")):
            with self.subTest(bad=bad), patch.object(
                    monitor, "monitor_config", return_value={"terminal": {"monitor": {"git_poll_s": bad}}}):
                with self.assertRaises(ValueError):
                    monitor._monitor_interval("git_poll_s", 30)
        shipped = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text(encoding="utf-8"))
        self.assertGreater(shipped["terminal"]["monitor"]["git_poll_s"], 0)
        self.assertGreater(shipped["terminal"]["monitor"]["agent_poll_s"], 0)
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
