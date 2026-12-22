#!/usr/bin/python3
"""Controls for live relay delivery, blocked panes, replay and grid repair, against a private tmux server."""
import copy
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import pathlib
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
import unittest
from unittest.mock import Mock, patch

ROOT = pathlib.Path(__file__).resolve().parents[1]
os.environ.setdefault("MIOS_TOML_ROOT", str(ROOT))
DISPATCH = [str(ROOT/"tools/lib/native.sh"), "mios-agent-relay", "run", "mios-workspace-dispatch"]
cfg = tomllib.loads((ROOT/"usr/share/mios/mios.toml").read_text(encoding="utf-8"))

sys.path.insert(0, str(ROOT/"usr/lib/mios"))
import mios_worker_launch as native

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
SOCKET = "mios-wake-kinds-%d" % os.getpid()
FLAG = "@mios-workspace-undeliverable"
NEVER = 86400

# A stand-in for an agent CLI: one input line, a log of every submitted line.
STUB = r'''
import os, sys, time, tty
shape, mode, marker, log = sys.argv[1:5]
buf = "operator text" if mode == "draft" else ""
def draw():
    shown = buf.upper() if mode == "mangle" else buf
    rows = ["\x1b[H" + "stub client", "last reply line"]
    if mode == "busy" or mode == "trip" and buf:
        rows.append(marker)
        shown = ""
    if mode == "ghost" and not buf:
        # The last prompt offered again as a dim suggestion: on screen, not typed.
        shown = "\u00a0\x1b[2mprevious prompt text\x1b[0m" + " " * 40
    rows.append(("| > " + shown.ljust(60) + " |") if shape == "box" else ("> " + shown))
    sys.stdout.write("\x1b[K\r\n".join(rows) + "\x1b[K\x1b[J")
    sys.stdout.flush()
tty.setcbreak(0)
draw()
while True:
    keys = os.read(0, 4096).decode(errors="ignore")
    if mode == "late" and not buf:
        time.sleep(.5)
    for ch in keys:
        if ch in "\r\n":
            with open(log, "a") as f:
                f.write(buf + "\n")
            buf = ""
        elif ch.isprintable():
            buf += ch
    draw()
'''
# The native workspace helper: logs each request and names the head's workspace.
HELPER = '''#!/bin/sh
cat >> "{0}/requests"; echo >> "{0}/requests"; cat "{0}/workspace.json"
'''
# A tmux in which the operator types between the two looks at a pane.
INTRUDER = '''#!/bin/sh
if [ -e "{0}/intrude" ] && [ "$4" = capture-pane ] && grep -q wake-attempt "{1}"; then
    rm "{0}/intrude"; "{2}" -L "$3" send-keys -t "$6" -l "operator is typing"; sleep .3
fi
exec "{2}" "$@"
'''


def toml(table, name=""):
    """The nested `table` as TOML, enough for a policy overlay."""
    rows = [f"{key} = {json.dumps(value)}" for key, value in table.items() if not isinstance(value, dict)]
    parts = [toml(value, f"{name}.{key}".lstrip(".")) for key, value in table.items() if isinstance(value, dict)]
    return "\n".join(([f"[{name}]"] if rows else []) + rows + parts)


class PrivateWorkspace(unittest.TestCase):
    """The real program beside a private tmux server and stub clients; never a live pane."""

    @classmethod
    def setUpClass(cls):
        ready = subprocess.run([*DISPATCH, "-h"], capture_output=True, text=True)
        if ready.returncode == 127:
            raise unittest.SkipTest(ready.stderr.strip())

    def setUp(self):
        self.tmux_bin = shutil.which("tmux")
        self.assertTrue(self.tmux_bin, "tmux is required for this test")
        self.tmp = pathlib.Path(tempfile.mkdtemp(prefix="mios-wake-kinds-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.assertNotEqual(SOCKET, cfg["keybindings"]["socket_name"])
        self.socket = self.tmp/("tmux-%d" % os.getuid())/SOCKET
        self.assertNotEqual(str(self.socket), LIVE_SOCKET)
        self.bin = self.tmp/"bin"
        self.bin.mkdir()
        self.shell_env = {"PATH": f"{self.bin}:{os.environ['PATH']}", "HOME": str(self.tmp),
                          "TMUX_TMPDIR": str(self.tmp), "XDG_STATE_HOME": str(self.tmp/"xdg"),
                          "MIOS_TOML_ROOT": str(ROOT), "MIOS_HOST_TOML": str(self.tmp/"host.toml")}
        (self.tmp/"stub.py").write_text(STUB)
        self.state_dir = self.tmp/"xdg"/cfg["mcp"]["agents"]["state_directory"]
        self.receipts = self.state_dir/"worker-launches"
        self.state_dir.mkdir(mode=0o700, parents=True)
        self.receipts.mkdir(mode=0o700)
        self.journal = self.state_dir/"workspace-delivery.jsonl"
        self.count, self.daemon = 0, None
        # A foreground server is this test's own child, so the test can reap it:
        # PID 1 of a container may never collect a daemonised one.
        self.server = subprocess.Popen([self.tmux_bin, "-L", SOCKET, "-f", "/dev/null", "-D"],
                                       env=self.shell_env, cwd=self.tmp, stdin=subprocess.DEVNULL,
                                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.addCleanup(self.stop_server)
        self.until(self.socket.exists, "private tmux server did not start")
        self.head = self.client("head", "idle")
        self.tag(self.head, "@mios-agent-role", "head")
        self.tag(self.head, "@mios-agent-kind", HEAD_KIND)
        self.tag(self.head, "@mios-workspace-head", self.head)
        self.window, self.session = self.tmux("display-message", "-pt", self.head,
                                              "#{window_id}|#{session_name}").split("|")
        host = re.sub("[^a-z0-9-]", "-", os.uname().nodename.lower().split(".")[0]) or "node"
        self.key = f'{WORKSPACE["head"]["relay_id_prefix"]}{host}-g1'
        pid, start = self.process(self.head)
        self.agents = {self.key: dict(expires=time.time() + 600, runtime_pid=pid, runtime_start=start)}
        self.messages = []
        (self.bin/"helper").write_text(HELPER.format(self.tmp))
        (self.bin/"helper").chmod(0o700)
        (self.tmp/"workspace.json").write_text(json.dumps(dict(ok=True, result=dict(
            managed=True, head=self.head, window=self.window, generation="g1"))))
        self.policy()

    def policy(self, **changes):
        """Fast polls, and no retry or deadline unless the test asks for one."""
        changes = dict(poll_s=1, head_interval_s=1, worker_interval_s=1, evidence_s=NEVER - 1, deliverable_s=NEVER,
                       wake_retry_s=NEVER) | changes
        (self.tmp/"host.toml").write_text(toml(dict(
            keybindings=dict(socket_name=SOCKET),
            mcp=dict(agents=dict(binary=str(self.bin/"helper")), tmux=dict(workspace=dict(dispatch=changes))))))

    def until(self, done, message, seconds=20):
        deadline = time.monotonic() + seconds
        while not done():
            self.assertLess(time.monotonic(), deadline, message)
            time.sleep(.05)

    def stop_server(self):
        """End the stub clients while the server can still collect them, then collect the server."""
        quiet = dict(env=self.shell_env, capture_output=True, timeout=5)
        subprocess.run([self.tmux_bin, "-L", SOCKET, "kill-session", "-t", "wake-kinds"], **quiet)
        deadline = time.monotonic() + 3
        while time.monotonic() < deadline and subprocess.run(
                ["pgrep", "-P", str(self.server.pid)], capture_output=True).returncode == 0:
            time.sleep(.05)
        subprocess.run([self.tmux_bin, "-L", SOCKET, "kill-server"], **quiet)
        try:
            self.server.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.server.kill()
            self.server.wait()

    def tmux(self, *args):
        return subprocess.run([self.tmux_bin, "-L", SOCKET, *args], env=self.shell_env,
                              capture_output=True, text=True, check=True, timeout=5).stdout.strip()

    def tag(self, pane, key, value):
        self.tmux("set-option", "-p", "-t", pane, key, value)

    def option(self, pane, key):
        return self.tmux("show-options", "-pqv", "-t", pane, key)

    def process(self, pane):
        """Pid and start time of the client in a pane."""
        pid = int(self.tmux("display-message", "-pt", pane, "#{pane_pid}"))
        stat = pathlib.Path(f"/proc/{pid}/stat").read_text()
        return pid, int(stat.rsplit(") ", 1)[1].split()[19])

    def log(self, name):
        path = self.tmp/(name + ".log")
        return path.read_text().splitlines() if path.exists() else []

    def client(self, name, mode, marker=BUSY, split=False):
        """A stub client pane; the prompt shape alternates so both idle patterns are exercised."""
        self.count += 1
        shape = "box" if self.count % 2 else "line"
        command = [sys.executable, str(self.tmp/"stub.py"), shape, mode, marker, str(self.tmp/(name + ".log"))]
        line = " ".join("'" + part + "'" for part in command)
        opened = "-P", "-F", "#{pane_id}", line
        if self.count == 1:
            pane = self.tmux("new-session", "-d", "-s", "wake-kinds", "-x", "120", "-y", "30", *opened)
        elif split:
            pane = self.tmux("split-window", "-dh", "-t", self.head, *opened)
        else:
            pane = self.tmux("new-window", "-d", *opened)
        self.until(lambda: ">" in self.tmux("capture-pane", "-pt", pane), "stub client did not start")
        return pane

    def worker(self, name, kind, mode="idle", mail=True, marker=BUSY, split=False, tags=(), **receipt):
        """A worker pane with the launch receipt and pane tags its launcher leaves."""
        pane = self.client(name, mode, marker, split)
        launch = f"{self.count:064x}"
        pid, start = self.process(pane)
        row = dict(state="cli_started", worker_id=name, task_id="task", launch_id=launch, pane=pane, agent=kind,
                   head_id=self.key, head_pane=self.head, generation="g1", socket=str(self.socket),
                   window=self.window, session=self.session, worktree=str(self.tmp), execution="interactive",
                   bootstrap_pid=pid, bootstrap_start=start, cli_pid=pid) | receipt
        path = self.receipts/f"{launch}.json"
        path.write_text(json.dumps(row))
        path.chmod(0o600)
        for key, value in {"@mios-agent-role": "worker", "@mios-agent-kind": kind, "@mios-workspace-worker": self.head,
                           "@mios-worker-launch-id": launch, "@mios-mcp-owner": launch, **dict(tags)}.items():
            self.tag(pane, key, value)
        if mail:
            self.mail(self.key, name)
        return pane

    def headless(self, name, status="running", agent=(), **changes):
        """A worker whose adapter reads its own mailbox, with every witness of a live binding."""
        self.agents[name] = dict(parent_agent_id=self.key, expires=time.time() + 600) | dict(agent)
        tags = changes.pop("tags", {})
        pane = self.worker(name, TYPED[0], execution="headless", mcp_verified=True, headless_status=status, tags=tags)
        path = self.receipts/f"{self.count:064x}.json"
        row = json.loads(path.read_text())
        path.write_text(json.dumps(row | dict(verified_reviewer_pid=row["cli_pid"]) | changes))
        return pane

    def mail(self, sender, to):
        self.messages.append({"message_id": "m%d" % len(self.messages), "created": int(time.time()),
                              "status": "queued", "to": to, "from": sender})

    def publish(self):
        """Replace the relay state in one step, as the relay does."""
        fresh = self.state_dir/"state.new"
        fresh.write_text(json.dumps(dict(agents=self.agents, messages=self.messages)))
        fresh.replace(self.state_dir/"state.json")

    def requests(self, action):
        path = self.tmp/"requests"
        rows = path.read_text().splitlines() if path.exists() else []
        # The last line may still be half written.
        return [row for row in rows if row.endswith("}") and json.loads(row)["action"] == action]

    def start(self, *args):
        self.output = (self.tmp/"output").open("w+")
        self.addCleanup(self.output.close)
        self.daemon = subprocess.Popen([*DISPATCH, *args], env=self.shell_env, cwd=self.tmp, stdin=subprocess.DEVNULL,
                                       stdout=self.output, stderr=subprocess.STDOUT)
        self.addCleanup(self.stop)
        return self.daemon

    def stop(self):
        if self.daemon.poll() is None:
            self.daemon.send_signal(signal.SIGTERM)
        self.daemon.wait(timeout=5)

    def passes(self, count=1):
        """Publish the relay state, then wait until `count` whole passes have read it."""
        self.publish()
        if not self.daemon:
            self.start()
        # Each pass asks once for the head's workspace: skip the pass under way, and one more request ends the last.
        begun = len(self.requests("launch-context"))
        self.until(lambda: len(self.requests("launch-context")) >= begun + count + 1 + bool(begun),
                   "no delivery pass", 30)

    def check(self):
        self.publish()
        done = subprocess.run([*DISPATCH, "--check"], env=self.shell_env, cwd=self.tmp, capture_output=True,
                              text=True, timeout=30)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def rows(self, recipient):
        if not self.journal.exists():
            return []
        rows = [json.loads(line) for line in self.journal.read_text().splitlines()]
        return [row for row in rows if row["recipient"] == recipient]

    def statuses(self, recipient):
        return [row["status"] for row in self.rows(recipient)]

    def reasons(self, recipient):
        return [(row["status"], row.get("reason")) for row in self.rows(recipient)]


# The head in these tests is a typed kind, so head delivery never needs a client queue.
HEAD_KIND = TYPED[0] if TYPED else ""


class WakeEveryKind(PrivateWorkspace):
    def test_every_interactive_kind_has_a_wake_method(self):
        self.assertTrue(TYPED)
        self.assertEqual([kind for kind in INTERACTIVE if kind not in POLICY["wake"]], [])

    def test_idle_worker_of_each_typed_kind_gets_exactly_one_wake(self):
        for kind in TYPED:
            self.worker("w-" + kind, kind)
        # The receipt names the client of a pane without a kind tag, a client may echo late,
        # and a dim suggestion on the input line is not typed text.
        self.worker("w-untagged", TYPED[0], tags={"@mios-agent-kind": ""})
        self.worker("w-late", TYPED[0], "late")
        for name in ("w-ghost-box", "w-ghost-line"):
            pane = self.worker(name, TYPED[0], "ghost")
            self.assertIn("previous prompt text", self.tmux("capture-pane", "-pt", pane))
        names = [message["to"] for message in self.messages]
        self.worker("adopted", TYPED[0], adopted=True)
        # The same unread mail is not typed again before the retry spacing.
        self.passes(3)
        for name in names:
            with self.subTest(worker=name):
                self.assertEqual(self.log(name), [TEXT], f"{name} was not woken once")
                self.assertEqual(self.statuses(name), ["wake-attempt", "wake-submitted"])
        self.assertEqual((self.log("adopted"), self.rows("adopted")), ([], []))

    def test_no_line_is_submitted_that_is_not_exactly_ours(self):
        kind = TYPED[0]
        panes = {f"busy-{i}": self.worker(f"busy-{i}", kind, "busy", marker=marker)
                 for i, marker in enumerate(POLICY["busy_markers"])}
        reasons = dict.fromkeys(panes, "busy") | dict(draft="input-not-empty", mode="mode")
        panes |= dict(draft=self.worker("draft", kind, "draft"), mode=self.worker("mode", kind),
                      foreign=self.worker("foreign", kind, tags={"@mios-workspace-worker": "%999"}),
                      quiet=self.worker("quiet", kind, mail=False),
                      headless=self.headless("headless"), waiting=self.headless("waiting", "waiting"))
        self.tmux("copy-mode", "-t", panes["mode"])
        screen = lambda pane: self.tmux("capture-pane", "-pt", pane)
        before = {name: screen(pane) for name, pane in panes.items() if name != "mode"}
        mangled = self.worker("mangled", kind, "mangle")
        self.worker("dialog", kind, "trip", marker=DIALOG)
        # A skipped pane is journalled once per reason, not once per poll.
        self.passes(2)
        for name in panes:
            with self.subTest(pane=name):
                self.assertEqual(self.log(name), [])
                self.assertEqual(self.reasons(name), [("wake-skipped", reasons[name])] if name in reasons else [])
        self.assertEqual({name: screen(panes[name]) for name in before}, before)
        # These two change after the text is typed: no Enter, and no second attempt.
        for name in ("mangled", "dialog"):
            with self.subTest(pane=name):
                self.assertEqual(self.log(name), [])
                self.assertEqual(self.statuses(name), ["wake-attempt", "wake-unverified"])
        self.assertIn(TEXT.upper(), screen(mangled))

    def test_text_that_appears_after_the_first_look_stops_the_wake(self):
        (self.bin/"tmux").write_text(INTRUDER.format(self.tmp, self.journal, self.tmux_bin))
        (self.bin/"tmux").chmod(0o700)
        (self.tmp/"intrude").touch()
        pane = self.worker("w", TYPED[0])
        self.passes()
        self.assertFalse((self.tmp/"intrude").exists())
        self.assertEqual(self.log("w"), [])
        self.assertEqual(self.statuses("w"), ["wake-attempt", "wake-skipped"])
        self.assertNotIn(TEXT, self.tmux("capture-pane", "-pt", pane))

    def test_undeliverable_mail_is_reported_to_the_head_once(self):
        attempts = 2
        self.policy(wake_retry_s=1, wake_attempts=attempts, evidence_s=1, deliverable_s=6)
        self.assertNotIn("no-such-kind", POLICY["wake"])
        deaf = self.worker("deaf", TYPED[0])
        panes = [deaf, self.worker("orphan", "no-such-kind"), self.worker("stuck", TYPED[0], "busy", marker=DIALOG)]
        self.passes()
        prefix, suffix = (TEXT + POLICY["undeliverable_text"]).split("{panes}")
        named = lambda: sorted(pane for line in self.log("head")
                               for pane in line.removeprefix(prefix).removesuffix(suffix).split(","))
        self.until(lambda: len(named()) >= len(panes), "the head was not told")
        self.passes(2)
        self.assertEqual(named(), sorted(panes))
        self.assertEqual([self.log(name) for name in ("deaf", "orphan", "stuck")], [[TEXT] * attempts, [], []])
        self.assertEqual(self.reasons("orphan"), [("undeliverable", "no-method")])
        self.assertEqual(self.reasons("stuck"), [("wake-skipped", "busy"), ("undeliverable", "busy")])
        last = self.rows("deaf")[-1]
        self.assertEqual((last["status"], last["reason"], last["attempts"]), ("undeliverable", "unanswered", attempts))
        self.assertEqual(self.option(deaf, FLAG), "unanswered")
        # Read mail clears the mark.
        self.messages.clear()
        self.passes()
        self.assertEqual(self.statuses("deaf")[-1], "wake-cleared")
        self.assertEqual(self.option(deaf, FLAG), "")


class Head(PrivateWorkspace):
    def test_idle_typed_head_gets_one_wake_for_worker_mail(self):
        kinds = TYPED[:2]
        self.worker("w", TYPED[0], mail=False)
        self.start()
        expected = []
        for index, kind in enumerate(kinds):
            self.tag(self.head, "@mios-agent-kind", kind)
            self.mail("w", self.key)
            self.publish()
            expected += ["wake-attempt", "wake-submitted"]
            self.until(lambda: len(self.rows(self.key)) >= len(expected), f"{kind} head was never woken")
            if index + 1 < len(kinds):
                self.messages.clear()
                self.publish()
                expected.append("wake-cleared")
                self.until(lambda: len(self.rows(self.key)) >= len(expected), f"{kind} head kept its wake")
        self.passes()
        self.assertEqual(self.statuses(self.key), expected)
        self.assertEqual(self.log("head"), [TEXT] * len(kinds))

    def test_operator_text_in_the_head_pane_means_no_wake(self):
        self.worker("w", TYPED[0], mail=False)
        self.mail("w", self.key)
        screen = lambda: self.tmux("capture-pane", "-pt", self.head)
        self.tmux("send-keys", "-t", self.head, "-l", "operator is typing")
        self.until(lambda: "operator is typing" in screen(), "the stub did not echo")
        before = screen()
        self.passes()
        self.assertEqual(self.log("head"), [])
        self.assertEqual(screen(), before)
        self.assertEqual(self.reasons(self.key), [("wake-skipped", "input-not-empty")])

    def test_ownership_check_counts_only_slots_of_this_head(self):
        slot = {"@mios-workspace-slot": "1"}
        bound = self.worker("bound", TYPED[0], tags=slot, split=True)
        self.worker("no-slot", TYPED[0], split=True)
        self.worker("other-session", TYPED[0], tags=slot, split=True, session="other")
        self.worker("other-window", TYPED[0], tags=slot, split=True, window="@99")
        out = self.check()
        self.assertIn(f"1/3 worker panes matched [{bound}]", out)
        self.assertIn(f"workspace {self.head} workers 3 checks []", out)
        self.assertIn(f"would wake {bound} 1 type", out)
        self.assertFalse(self.journal.exists())

    def test_missing_role_returns_only_to_a_live_bound_adapter(self):
        bare = {"@mios-agent-role": ""}
        lost = self.headless("lost", tags=bare)
        refused = [self.headless("peer", tags=bare, agent=dict(parent_agent_id="other")),
                   self.headless("expired", tags=bare, agent=dict(expires=1)),
                   self.headless("restarted", tags=bare, verified_reviewer_pid=1),
                   self.headless("replaced", tags=bare, bootstrap_start=1),
                   self.headless("moved", tags={**bare, "@mios-mcp-owner": "0" * 64}),
                   self.worker("typed", TYPED[0], tags=bare)]
        role = lambda pane: self.option(pane, "@mios-agent-role")
        self.assertIn(f"workspace {self.head} workers 1 ", self.check())
        self.assertEqual(role(lost), "")
        self.passes()
        self.assertEqual(role(lost), "worker")
        self.assertEqual([role(pane) for pane in refused], [""] * len(refused))

    def test_grid_is_rebuilt_only_when_the_layout_needs_it(self):
        first, _ = [self.worker(name, TYPED[0], mail=False, split=True) for name in ("one", "two")]
        size = self.tmux("display-message", "-pt", self.head, "#{window_width}x#{window_height}")

        def rebuilt(viewport=size, view="auto", layout="desktop", wanted=False):
            # One command line, so no pass sees half of it.
            self.tmux(*(part for key, value in dict(viewport=viewport, view=view, layout=layout).items()
                        for part in ("set-option", "-w", "-t", self.head, "@mios-workspace-" + key, value, ";")))
            before = len(self.requests("resize"))
            if wanted:
                self.until(lambda: len(self.requests("resize")) > before, f"{layout} was not rebuilt")
            else:
                # Only pane options changed since, and a pass reads those after it asks for the workspace.
                self.passes(0 if self.daemon else 1)
                return len(self.requests("resize")) - before
        self.tmux("select-layout", "-t", self.head, "even-horizontal")
        self.assertEqual(rebuilt(), 0, "an even grid")
        # Off the grid before it is distorted, or a pass between the two would see a desktop to repair.
        self.tmux("set-option", "-w", "-t", self.head, "@mios-workspace-layout", "portrait")
        time.sleep(.3)
        self.tmux("resize-pane", "-t", first, "-x", "10")
        self.assertEqual(rebuilt(layout="portrait"), 0, "no grid")
        self.tmux("resize-pane", "-Z", "-t", first)
        self.assertEqual(rebuilt(), 0, "a zoomed pane")
        self.tmux("resize-pane", "-Z", "-t", first)
        rebuilt(wanted=True)
        self.assertEqual(rebuilt(), 0, "the same distortion again")
        for view in ("compact", "workers"):
            self.assertEqual(rebuilt("59x33", view, "compact"), 0, f"the operator chose {view}")
        for layout in ("portrait", "compact", "workers_expanded"):
            rebuilt("59x33", layout=layout, wanted=True)
        request = json.loads(self.requests("resize")[-1])
        self.assertEqual((request["head"], request["observer_command"]), (self.head, "/usr/bin/mios agents --watch"))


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
            self.assertEqual(argv[-2:], [str(ROOT/"usr/libexec/mios/mios-workspace-dispatch"), "--self-exit"])
            self.assertTrue(spawn.call_args.kwargs["start_new_session"])
            on_exit.assert_called_once()
            # The server stops its child and collects it, so no orphan is left for PID 1.
            child = spawn.return_value
            child.poll.return_value = None
            on_exit.call_args.args[0]()
            child.terminate.assert_called_once()
            child.wait.assert_called_once()

    def test_not_started_under_a_user_manager_or_when_switched_off(self):
        for enabled, manager in ((True, 0), (False, 1)):
            spawn, _ = self.start(enabled, manager)
            spawn.assert_not_called()


class SelfExit(PrivateWorkspace):
    def test_leaves_with_the_last_head_pane_and_logs_privately(self):
        self.policy(busy_interval_s=65, idle_exit_s=1)
        self.start("--self-exit")
        self.passes(3)
        self.assertIsNone(self.daemon.poll(), "left while a head pane was alive")
        self.tmux("set-option", "-pu", "-t", self.head, "@mios-agent-role")
        self.assertEqual(self.daemon.wait(timeout=15), 0)
        log = self.state_dir/"workspace-delivery.log"
        self.assertEqual(log.stat().st_mode & 0o777, 0o600)
        self.assertIn("poll=1s head=1s worker=1s busy=65s", log.read_text())

    def test_second_instance_leaves_at_once(self):
        with (self.state_dir/"workspace-delivery.lock").open("a") as held:
            fcntl.flock(held, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.assertEqual(self.start("--self-exit").wait(timeout=5), 0)
        self.assertEqual(self.requests("launch-context"), [])


class RoutinePrompt(unittest.TestCase):
    def test_only_verified_tool_dialog(self):
        title = "[ ! ] Action Required | Worker"
        prompt = ('Field 1/1 Allow the mios-control MCP server to run tool "system_status"? '
                  '› 1. Allow Run the tool and continue option 1/4 | enter to submit | esc to')
        self.assertEqual(native.routine_prompt(title,prompt),"system_status")
        self.assertIsNone(native.routine_prompt("Worker", prompt))
        for sample in (prompt.replace("system_status","run_in_shell"),
                       prompt.replace("system_status","powershell_run"),
                       prompt.replace("mios-control","foreign"),
                       prompt.replace("› 1.","› 2."), "Log text "+prompt):
            self.assertIsNone(native.routine_prompt(title, sample))


if __name__ == "__main__":
    unittest.main()
