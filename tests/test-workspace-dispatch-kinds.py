#!/usr/bin/python3
# AI-hint: Relay mail wakes an idle worker or head of every catalogued interactive kind exactly once; busy, dialog, typed-text and foreign panes are never typed into. Private tmux server and stub clients only.
# AI-related: usr/libexec/mios/mios-workspace-dispatch, usr/libexec/mios/mios-mcp-server, usr/share/mios/mios.toml
"""Per-kind relay wake of mios-workspace-dispatch against a private tmux server."""
import copy
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import runpy
import shutil
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(ROOT))
sys.path.insert(0, str(ROOT/"usr/lib/mios"))
DISPATCH = ROOT/"usr/libexec/mios/mios-workspace-dispatch"
mod = runpy.run_path(str(DISPATCH))
env = mod["dispatch"].__globals__
cfg = tomllib.loads((ROOT/"usr/share/mios/mios.toml").read_text(encoding="utf-8"))
mod["configure"](cfg)

WORKSPACE = cfg["mcp"]["tmux"]["workspace"]
POLICY = WORKSPACE["dispatch"]
TEXT = POLICY["wake_text"]
BUSY, DIALOG = POLICY["busy_markers"][0], POLICY["busy_markers"][-2]
TEMPLATES = {**WORKSPACE["head"].get("prompt_args", {}), **WORKSPACE.get("worker_prompt_args", {})}
# Every catalogued CLI that can run as an interactive worker or head.
INTERACTIVE = sorted(row["name"] for row in cfg["agent_cli"]["tools"]
                     if row.get("mcp") and row.get("kind") != "cloud" and row["name"] in TEMPLATES)
TYPED = [kind for kind in INTERACTIVE if POLICY["wake"].get(kind) == "type"]
LIVE_SOCKET = os.environ.get("TMUX", "").rsplit(",", 2)[0]

# A stand-in for an agent CLI: one input line, a log of every submitted line.
STUB = r'''
import os, sys, termios, tty
shape, mode, marker, log = sys.argv[1:5]
buf = "operator text" if mode == "draft" else ""
def draw():
    shown = buf.upper() if mode == "mangle" else buf
    rows = ["\x1b[2J\x1b[H" + "stub client", "last reply line"]
    if mode in ("busy", "dialog"):
        rows.append(marker)
    rows.append(("| > " + shown.ljust(60) + " |") if shape == "box" else ("> " + shown))
    sys.stdout.write("\r\n".join(rows))
    sys.stdout.flush()
tty.setcbreak(0)
draw()
while True:
    ch = os.read(0, 1).decode(errors="ignore")
    if ch in "\r\n":
        with open(log, "a") as f:
            f.write(buf + "\n")
        buf = ""
    elif ch.isprintable():
        buf += ch
    draw()
'''


class PrivateWorkspace(unittest.TestCase):
    def setUp(self):
        self.tmux_bin = shutil.which("tmux")
        self.assertTrue(self.tmux_bin, "tmux is required for this test")
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="mios-wake-kinds-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.socket = "mios-wake-kinds-%d" % os.getpid()
        self.assertNotEqual(self.socket, cfg["keybindings"]["socket_name"])
        self.shell_env = {"PATH": os.environ["PATH"], "HOME": str(self.tmp), "TMUX_TMPDIR": str(self.tmp)}
        self.assertNotEqual(str(self.tmp/("tmux-%d" % os.getuid())/self.socket), LIVE_SOCKET)
        (self.tmp/"stub.py").write_text(STUB)
        self.state_dir = self.tmp/"state"
        self.state_dir.mkdir(mode=0o700)
        self.journal = self.state_dir/"workspace-delivery.jsonl"
        self.count = 0
        self.head = self.client("head", POLICY_HEAD_KIND, "idle", first=True)
        self.tag(self.head, "@mios-agent-role", "head")
        self.tag(self.head, "@mios-workspace-head", self.head)
        self.addCleanup(subprocess.run, [self.tmux_bin, "-L", self.socket, "kill-server"],
                        env=self.shell_env, capture_output=True, timeout=5)
        patches = patch.dict(env, SOCKET=self.socket, STATE=self.state_dir, JOURNAL=self.journal,
                             API={"mios_worker_launch": None}, blockers=Mock(return_value=[]),
                             deadlines=Mock(return_value=[]), refresh_review=Mock(return_value=None),
                             wake_stalled=Mock())
        patches.start()
        self.addCleanup(patches.stop)
        scoped = patch.dict(os.environ, self.shell_env, clear=True)
        scoped.start()
        self.addCleanup(scoped.stop)
        self.workers = mod["Roster"]()
        self.messages = []
        self.seen, self.last = set(), {}
        self.now = 1_000_000

    def tmux(self, *args):
        return subprocess.run([self.tmux_bin, "-L", self.socket, *args], env=self.shell_env,
                              capture_output=True, text=True, check=True, timeout=5).stdout.strip()

    def tag(self, pane, key, value):
        self.tmux("set-option", "-p", "-t", pane, key, value)

    def log(self, name):
        path = self.tmp/(name + ".log")
        return path.read_text().splitlines() if path.exists() else []

    def client(self, name, kind, mode, first=False):
        """A stub client pane; the prompt shape alternates so both idle patterns are exercised."""
        self.count += 1
        shape = "box" if self.count % 2 else "line"
        marker = DIALOG if mode == "dialog" else BUSY
        command = [sys.executable, str(self.tmp/"stub.py"), shape, mode, marker, str(self.tmp/(name + ".log"))]
        line = " ".join("'" + part + "'" for part in command)
        if first:
            self.tmux("-f", "/dev/null", "new-session", "-d", "-s", "wake-kinds", "-x", "120", "-y", "30", line)
            pane = self.tmux("display-message", "-p", "#{pane_id}")
        else:
            pane = self.tmux("new-window", "-d", "-P", "-F", "#{pane_id}", line)
        deadline = time.monotonic() + 10
        while "stub client" not in self.tmux("capture-pane", "-pt", pane):
            self.assertLess(time.monotonic(), deadline, "stub client did not start")
            time.sleep(.05)
        return pane

    def worker(self, name, kind, mode="idle", owner=None, mail=True):
        pane = self.client(name, kind, mode)
        self.tag(pane, "@mios-agent-role", "worker")
        self.tag(pane, "@mios-workspace-worker", owner or self.head)
        self.workers[name] = (pane, kind, 1, "/wt", "task")
        if mail:
            self.mail("h", name)
        return pane

    def mail(self, sender, to):
        self.messages.append({"message_id": "m%d" % len(self.messages), "created": 1,
                              "status": "queued", "to": to, "from": sender})

    def dispatch(self, advance=0):
        self.now += advance
        state = {"agents": {"h": {}}, "messages": list(self.messages)}
        group = [("h", self.workers, (self.head, POLICY_HEAD_KIND, 1, "/head", "head"))]
        with patch.dict(env, recipients=Mock(return_value=group)), \
                patch.object(env["time"], "time", return_value=self.now):
            mod["dispatch"](state, self.seen, self.last)

    def settle(self, name, lines):
        """Wait for a stub to log what was submitted to it."""
        deadline = time.monotonic() + 5
        while len(self.log(name)) < lines and time.monotonic() < deadline:
            time.sleep(.05)
        return self.log(name)

    def rows(self, recipient=None):
        if not self.journal.exists():
            return []
        rows = [json.loads(line) for line in self.journal.read_text().splitlines()]
        return [row for row in rows if recipient in (None, row["recipient"])]

    def statuses(self, recipient):
        return [row["status"] for row in self.rows(recipient)]


# The head in these tests is a typed kind, so head delivery never needs a client queue.
POLICY_HEAD_KIND = TYPED[0] if TYPED else ""


class WakeEveryKind(PrivateWorkspace):
    def test_every_interactive_kind_has_a_wake_method(self):
        self.assertTrue(TYPED)
        self.assertEqual([kind for kind in INTERACTIVE if kind not in POLICY["wake"]], [])

    def test_idle_worker_of_each_typed_kind_gets_exactly_one_wake(self):
        for kind in TYPED:
            self.worker("w-" + kind, kind)
        self.dispatch()
        for kind in TYPED:
            with self.subTest(kind=kind):
                self.assertEqual(self.settle("w-" + kind, 1), [TEXT], f"{kind} worker was never woken")
                self.assertEqual(self.statuses("w-" + kind), ["wake-attempt", "wake-submitted"], kind)
        # The same unread mail is not typed again before the retry spacing.
        self.dispatch(advance=POLICY["worker_interval_s"])
        time.sleep(.5)
        for kind in TYPED:
            self.assertEqual(self.log("w-" + kind), [TEXT], kind)

    def test_idle_worker_without_mail_is_left_alone(self):
        self.worker("quiet", TYPED[0], mail=False)
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("quiet"), [])
        self.assertEqual(self.rows("quiet"), [])

    def test_busy_dialog_typed_text_mode_and_foreign_panes_get_nothing(self):
        kind = TYPED[0]
        panes = {
            "busy": self.worker("busy", kind, "busy"),
            "dialog": self.worker("dialog", kind, "dialog"),
            "draft": self.worker("draft", kind, "draft"),
            "foreign": self.worker("foreign", kind, owner="%999"),
            "mode": self.worker("mode", kind),
        }
        self.tmux("copy-mode", "-t", panes["mode"])
        before = {name: self.tmux("capture-pane", "-pt", pane) for name, pane in panes.items() if name != "mode"}
        self.dispatch()
        time.sleep(.5)
        reasons = {"busy": "busy", "dialog": "busy", "draft": "input-not-empty",
                   "foreign": "not-owned", "mode": "mode"}
        for name, reason in reasons.items():
            self.assertEqual(self.log(name), [], name)
            self.assertEqual([(row["status"], row["reason"]) for row in self.rows(name)],
                             [("wake-skipped", reason)], name)
        for name, screen in before.items():
            self.assertEqual(self.tmux("capture-pane", "-pt", panes[name]), screen, name)
        # A skipped pane is journalled once per reason, not once per poll.
        self.dispatch(advance=POLICY["poll_s"])
        self.assertEqual(len(self.rows("busy")), 1)

    def test_enter_is_not_pressed_when_the_line_is_not_exactly_ours(self):
        pane = self.worker("mangle", TYPED[0], "mangle")
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("mangle"), [])
        self.assertEqual(self.statuses("mangle"), ["wake-attempt", "wake-unverified"])
        self.assertIn(TEXT.upper(), self.tmux("capture-pane", "-pt", pane))

    def test_unanswered_wakes_stop_and_the_head_is_told(self):
        pane = self.worker("deaf", TYPED[0])
        for attempt in range(POLICY["wake_attempts"]):
            self.dispatch(advance=POLICY["wake_retry_s"])
            self.assertEqual(self.settle("deaf", attempt + 1), [TEXT] * (attempt + 1))
        self.dispatch(advance=POLICY["wake_retry_s"])
        time.sleep(.5)
        self.assertEqual(self.log("deaf"), [TEXT] * POLICY["wake_attempts"])
        last = self.rows("deaf")[-1]
        self.assertEqual((last["status"], last["reason"], last["attempts"]),
                         ("undeliverable", "unanswered", POLICY["wake_attempts"]))
        self.assertEqual(self.tmux("show-options", "-pqv", "-t", pane, "@mios-workspace-undeliverable"), "unanswered")
        # The head's next wake names the pane, once.
        report = TEXT + POLICY["undeliverable_text"].format(panes=pane)
        self.dispatch(advance=POLICY["head_interval_s"])
        self.assertEqual(self.settle("head", 1), [report])
        self.dispatch(advance=POLICY["wake_retry_s"])
        time.sleep(.5)
        self.assertEqual(self.log("head"), [report])
        # Read mail clears the mark.
        self.messages.clear()
        self.dispatch(advance=POLICY["poll_s"])
        self.assertEqual(self.statuses("deaf")[-1], "wake-cleared")
        self.assertEqual(self.tmux("show-options", "-pqv", "-t", pane, "@mios-workspace-undeliverable"), "")

    def test_kind_without_a_wake_entry_is_reported_not_woken(self):
        self.assertNotIn("no-such-kind", POLICY["wake"])
        pane = self.worker("orphan", "no-such-kind")
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("orphan"), [])
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("orphan")],
                         [("undeliverable", "no-method")])
        self.dispatch(advance=POLICY["head_interval_s"])
        self.assertEqual(self.settle("head", 1), [TEXT + POLICY["undeliverable_text"].format(panes=pane)])

    def test_pane_that_stays_blocked_is_reported_after_the_delivery_deadline(self):
        self.worker("stuck", TYPED[0], "dialog")
        self.dispatch()
        self.dispatch(advance=POLICY["deliverable_s"])
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("stuck")],
                         [("wake-skipped", "busy"), ("undeliverable", "busy")])
        self.assertEqual(self.log("stuck"), [])


class WakeHead(PrivateWorkspace):
    def test_idle_head_with_worker_mail_gets_one_wake(self):
        self.workers["w"] = ("%998", TYPED[0], 1, "/wt", "task")
        self.mail("w", "h")
        self.dispatch()
        self.assertEqual(self.settle("head", 1), [TEXT], f"{POLICY_HEAD_KIND} head was never woken")
        self.assertEqual(self.statuses("h"), ["wake-attempt", "wake-submitted"])

    def test_operator_text_in_the_head_pane_means_no_wake(self):
        self.workers["w"] = ("%998", TYPED[0], 1, "/wt", "task")
        self.mail("w", "h")
        self.tmux("send-keys", "-t", self.head, "-l", "operator is typing")
        deadline = time.monotonic() + 5
        while "operator is typing" not in self.tmux("capture-pane", "-pt", self.head):
            self.assertLess(time.monotonic(), deadline)
            time.sleep(.05)
        before = self.tmux("capture-pane", "-pt", self.head)
        self.dispatch()
        time.sleep(.5)
        self.assertEqual(self.log("head"), [])
        self.assertEqual(self.tmux("capture-pane", "-pt", self.head), before)
        self.assertEqual([(row["status"], row["reason"]) for row in self.rows("h")],
                         [("wake-skipped", "input-not-empty")])


class SelfStart(unittest.TestCase):
    """Without a systemd user manager the head's own server starts delivery."""

    @classmethod
    def setUpClass(cls):
        loader = importlib.machinery.SourceFileLoader(
            "mios_mcp_server_wake_kinds", str(ROOT/"usr/libexec/mios/mios-mcp-server"))
        cls.server = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(cls.server)

    def start(self, enabled, manager):
        server = self.server
        merged = copy.deepcopy(cfg)
        merged["mcp"]["tmux"]["workspace"]["dispatch"]["self_start"] = enabled
        answer = manager if isinstance(manager, Exception) else Mock(returncode=manager)
        with patch.object(server.mios_toml, "load_merged", return_value=merged), \
                patch.object(server.subprocess, "run", side_effect=[answer]), \
                patch.object(server.subprocess, "Popen") as spawn, \
                patch("atexit.register") as on_exit:
            server._start_workspace_delivery()
        return spawn, on_exit

    def test_starts_once_when_no_user_manager_answers(self):
        for manager in (1, FileNotFoundError()):
            spawn, on_exit = self.start(True, manager)
            spawn.assert_called_once()
            argv = spawn.call_args.args[0]
            self.assertEqual(argv[-2:], [str(DISPATCH), "--self-exit"])
            self.assertTrue(spawn.call_args.kwargs["start_new_session"])
            on_exit.assert_called_once()

    def test_not_started_under_a_user_manager_or_when_switched_off(self):
        for enabled, manager in ((True, 0), (False, 1)):
            spawn, _ = self.start(enabled, manager)
            spawn.assert_not_called()


class SelfExit(PrivateWorkspace):
    def run_main(self):
        merged = copy.deepcopy(cfg)
        merged["keybindings"]["socket_name"] = self.socket
        merged["mcp"]["tmux"]["workspace"]["dispatch"].update(idle_exit_s=1, poll_s=1)
        api = {"mios_toml": Mock(load_merged=Mock(return_value=merged))}
        relay = self.state_dir.parent/"xdg"/merged["mcp"]["agents"]["state_directory"]
        self.addCleanup(mod["configure"], cfg)
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(self.state_dir.parent/"xdg")}), \
                patch.object(env["runpy"], "run_path", return_value=api), \
                patch.object(sys, "argv", ["mios-workspace-dispatch", "--self-exit"]), \
                patch.object(env["os"], "dup2"), patch("signal.signal"), \
                patch.dict(env, dispatch=Mock()):
            started = time.monotonic()
            mod["main"]()
        return time.monotonic() - started, relay

    def test_head_pane_is_seen_only_while_it_is_tagged_and_alive(self):
        self.assertTrue(mod["head_alive"]())
        self.tmux("set-option", "-pu", "-t", self.head, "@mios-agent-role")
        self.assertFalse(mod["head_alive"]())

    def test_leaves_when_no_head_pane_is_left_and_logs_privately(self):
        self.tmux("set-option", "-pu", "-t", self.head, "@mios-agent-role")
        elapsed, relay = self.run_main()
        self.assertLess(elapsed, 15)
        self.assertEqual((relay/"workspace-delivery.log").stat().st_mode & 0o777, 0o600)

    def test_second_instance_leaves_at_once(self):
        relay = self.state_dir.parent/"xdg"/cfg["mcp"]["agents"]["state_directory"]
        relay.mkdir(mode=0o700, parents=True)
        with (relay/"workspace-delivery.lock").open("a") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            elapsed, _ = self.run_main()
        self.assertLess(elapsed, 1)


if __name__ == "__main__":
    unittest.main()
