#!/usr/bin/env python3
# AI-hint: Focused stdlib unittest for usr/libexec/mios/mios-lane-view -- transcript matching, rendering, clipping, partial-line tolerance, session switching, read-only behaviour.
# AI-related: usr/libexec/mios/mios-lane-view
# AI-functions: LaneViewTests
"""Run: python3 tests/test-lane-view.py"""
import json
import os
import re
import signal
import subprocess
import tempfile
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = [os.path.join(ROOT, "tools", "lib", "miosd.sh"), "mios-lane-view"]


def setUpModule():
    r = subprocess.run([*TOOL, "--help"], capture_output=True, text=True, timeout=30)
    if r.returncode == 127:
        raise unittest.SkipTest(r.stderr.strip())


def jl(*recs, tail=""):
    return "".join(json.dumps(r) + "\n" for r in recs) + tail


def claude_recs():
    return [
        {"type": "user", "message": {"role": "user", "content": "do the thing"}},
        {"type": "assistant", "message": {"model": "claude-x-1", "content": [
            {"type": "thinking", "thinking": "hmm"},
            {"type": "text", "text": "Starting now"},
            {"type": "tool_use", "name": "Bash", "input": {"command": "ls -la /very/long/path/" + "x" * 80}}]}},
        {"type": "user", "message": {"content": [
            {"type": "tool_result", "content": "line1\nline2\nline3", "is_error": False}]}},
        {"type": "assistant", "message": {"model": "claude-x-1", "stop_reason": "end_turn",
                                           "content": [{"type": "text", "text": "done"}]}},
    ]


class LaneViewTests(unittest.TestCase):
    def setUp(self):
        self.td = tempfile.TemporaryDirectory()
        self.home = os.path.join(self.td.name, "home")
        self.root = os.path.join(self.td.name, "repo")
        self.wt = os.path.join(self.root, ".devloop", "worktrees", "claude-lane-a")
        os.makedirs(self.wt)
        self.pdir = self.project(self.wt)

    def tearDown(self):
        self.td.cleanup()

    def project(self, wt):
        slug = re.sub(r"[^A-Za-z0-9]", "-", os.path.realpath(wt))
        path = os.path.join(self.home, ".claude", "projects", slug)
        os.makedirs(path)
        return path

    def write(self, name, text, mtime=None):
        p = os.path.join(self.pdir, name)
        with open(p, "w") as f:
            f.write(text)
        if mtime:
            os.utime(p, (mtime, mtime))
        return p

    def run_once(self, *extra, lane="lane-a"):
        return subprocess.run(
            [*TOOL, "--once", "--no-color", "--home", self.home, "--root", self.root,
             "--width", "28", *extra, lane], capture_output=True, text=True, timeout=30)

    def snapshot(self):
        return sorted((os.path.join(d, f), os.path.getmtime(os.path.join(d, f)))
                      for d, _, fs in os.walk(self.td.name) for f in fs)

    def test_once_renders_clipped_and_pinned(self):
        self.write("s1.jsonl", jl(*claude_recs(), tail='{"type": "assistant", "mess'))
        before = self.snapshot()
        r = self.run_once()
        self.assertEqual(r.returncode, 0, r.stderr)
        lines = r.stdout.splitlines()
        self.assertTrue(lines[0].startswith("lane-a"), lines[0])
        self.assertIn("1 tools", lines[0])
        self.assertLessEqual(max(len(l) for l in lines), 27)
        out = r.stdout
        self.assertIn("✻ hmm", out)
        self.assertIn("● Bash ls -la", out)
        self.assertIn("⎿ line2", out)
        self.assertNotIn("line3", out)           # only first lines of a result
        self.assertEqual(before, self.snapshot())  # read-only

    def test_missing_dir_and_garbage_do_not_crash(self):
        os.rmdir(self.pdir)
        r = self.run_once()
        self.assertEqual(r.returncode, 0)
        self.assertIn("wait", r.stdout.splitlines()[0])
        os.makedirs(self.pdir)
        self.write("s.jsonl", "not json\n{broken\n\x00\xff\n[1,2]\n")
        self.assertEqual(self.run_once().returncode, 0)

    def test_newest_session_wins_and_codex_matches_cwd(self):
        now = time.time()
        self.write("old.jsonl", jl(*claude_recs()), now - 100)
        cdir = os.path.join(self.home, ".codex", "sessions", "2026", "12", "17")
        os.makedirs(cdir)
        mk = lambda name, cwd, mt: self._codex(cdir, name, cwd, mt)
        mk("rollout-a.jsonl", os.path.realpath(self.wt), now)
        mk("rollout-b.jsonl", "/somewhere/else", now + 50)
        out = self.run_once("--width", "80").stdout
        self.assertIn("── codex ollout-a\n", out)   # the banner ends with the last 8 characters of the file stem
        self.assertIn("● exec ls", out)
        self.assertIn("gpt-x", out.splitlines()[0])

    def _codex(self, d, name, cwd, mt):
        p = os.path.join(d, name)
        with open(p, "w") as f:
            f.write(jl(
                {"type": "session_meta", "payload": {"cwd": cwd}},
                {"type": "turn_context", "payload": {"cwd": cwd, "model": "gpt-x"}},
                {"type": "response_item", "payload": {"type": "function_call", "name": "exec",
                                                      "arguments": json.dumps({"cmd": "ls"})}},
                {"type": "response_item", "payload": {"type": "function_call_output", "output": "ok"}}))
        os.utime(p, (mt, mt))

    def test_follow_switches_to_newer_session_and_survives_rotation(self):
        now = time.time()
        a = self.write("a.jsonl", jl(*claude_recs()[:2]), now - 5)
        log = os.path.join(self.td.name, "view.log")

        def shown(text):
            deadline = time.time() + 15
            while time.time() < deadline:
                with open(log) as f:
                    if text in f.read():
                        return True
                time.sleep(0.05)
            return False

        with open(log, "w") as out:
            view = subprocess.Popen([*TOOL, "--no-color", "--home", self.home, "--root", self.root,
                                     "--width", "28", "--tail", "0", "lane-a"], stdout=out,
                                    # A background job inherits an ignored SIGINT, which the viewer respects.
                                    preexec_fn=lambda: signal.signal(signal.SIGINT, signal.SIG_DFL))
        try:
            self.assertTrue(shown("Bash ls"))
            with open(a, "a") as f:
                f.write('{"type": "user", "message": {"content": "mid')
                f.flush()
                time.sleep(1.2)                       # longer than one refresh: the viewer sees the partial line
                f.write('dle"}}\n')
            self.assertTrue(shown("middle"))          # partial line completed later
            b = self.write("b.jsonl", jl(claude_recs()[0], {"type": "user", "message": {"content": "NEWSESSION"}}),
                           time.time() + 5)
            self.assertTrue(shown("NEWSESSION"))      # switched
            with open(b, "w") as f:                   # rotation in place: file shrinks
                f.write(jl({"type": "user", "message": {"content": "AFTERROTATE"}}))
            self.assertTrue(shown("AFTERROTATE"))     # re-read after truncation
            view.send_signal(signal.SIGINT)
            self.assertEqual(view.wait(timeout=10), 0)
        finally:
            view.kill()
            view.wait()

    def test_header_variants_and_sanitising(self):
        def recs(**last):
            calls = [{"type": "tool_use", "name": "Bash", "input": {"command": "\x1b[31mred\x07"}}] * 12
            return jl({"type": "assistant", "message": {"model": "claude-opus-5-5", "content": calls, **last}})

        self.write("s.jsonl", recs(), time.time() - 40)
        wide = self.run_once("--width", "61").stdout
        self.assertRegex(wide.splitlines()[0], r"idle for 4\ds")
        self.assertIn("12 tools", wide.splitlines()[0])
        self.assertIn("● Bash [31mred\n", wide)
        self.assertNotIn("\x1b", wide)
        self.assertNotIn("\x07", wide)
        self.write("s.jsonl", recs(stop_reason="end_turn"), time.time() - 100)
        self.assertIn("finished", self.run_once("--width", "61").stdout.splitlines()[0])
        long = os.path.join(self.td.name, "a-very-long-lane-identifier-x")
        os.mkdir(long)
        self.pdir = self.project(long)
        self.write("s.jsonl", recs())
        narrow = self.run_once(lane=long).stdout.splitlines()[0]
        self.assertLessEqual(len(narrow), 27)
        self.assertIn("12t", narrow)

    def test_unknown_lane_waits_exit_zero(self):
        r = subprocess.run([*TOOL, "--once", "--no-color", "--home", self.home,
                            "--root", self.root, "no-such-lane"], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0)
        self.assertIn("waiting", r.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
