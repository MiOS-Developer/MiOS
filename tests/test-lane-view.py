#!/usr/bin/env python3
# AI-hint: Focused stdlib unittest for usr/libexec/mios/mios-lane-view -- transcript matching, rendering, clipping, partial-line tolerance, session switching, read-only behaviour.
# AI-related: usr/libexec/mios/mios-lane-view
# AI-functions: LaneViewTests
"""Run: python3 tests/test-lane-view.py"""
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import time
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(ROOT, "usr", "libexec", "mios", "mios-lane-view")

loader = importlib.machinery.SourceFileLoader("mios_lane_view", TOOL)
spec = importlib.util.spec_from_loader("mios_lane_view", loader)
lv = importlib.util.module_from_spec(spec)
loader.exec_module(lv)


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
        self.pdir = os.path.join(self.home, ".claude", "projects", lv.slug(os.path.realpath(self.wt)))
        os.makedirs(self.pdir)
        lv._cwd_cache.clear()

    def tearDown(self):
        self.td.cleanup()

    def write(self, name, text, mtime=None):
        p = os.path.join(self.pdir, name)
        with open(p, "w") as f:
            f.write(text)
        if mtime:
            os.utime(p, (mtime, mtime))
        return p

    def run_once(self, *extra):
        return subprocess.run(
            [sys.executable, TOOL, "--once", "--no-color", "--home", self.home, "--root", self.root,
             "--width", "28", *extra, "lane-a"], capture_output=True, text=True, timeout=30)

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
        cand = lv.newest_candidate(self.home, os.path.realpath(self.wt))
        self.assertEqual((cand[2], os.path.basename(cand[1])), ("codex", "rollout-a.jsonl"))
        out = self.run_once("--width", "80").stdout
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
        buf = []

        class S(lv.Screen):
            def __init__(s):
                super().__init__(sys.stdout, False, 28)
            def header(s, t): buf.append(("H", t))
            def lines(s, ls): buf.extend(("L", l) for l in ls)
            def close(s): pass

        step = {"n": 0}

        def fake_sleep(_):
            step["n"] += 1
            if step["n"] == 1:   # partial line then completion, then a newer session
                with open(a, "a") as f:
                    f.write('{"type": "user", "message": {"content": "mid')
            elif step["n"] == 2:
                with open(a, "a") as f:
                    f.write('dle"}}\n')
            elif step["n"] == 3:
                self.write("b.jsonl", jl(claude_recs()[0], {"type": "user", "message": {"content": "NEWSESSION"}}),
                           time.time() + 5)
            elif step["n"] == 4:   # rotation in place: file shrinks
                with open(os.path.join(self.pdir, "b.jsonl"), "w") as f:
                    f.write(jl({"type": "user", "message": {"content": "AFTERROTATE"}}))

        lv.RESCAN_EVERY = 0
        lv.follow(os.path.realpath(self.wt), self.home, False, S(), 0, False, sleep=fake_sleep, max_loops=7)
        text = "\n".join(l for k, l in buf if k == "L")
        self.assertIn("middle", text)        # partial line completed later
        self.assertIn("NEWSESSION", text)    # switched
        self.assertIn("AFTERROTATE", text)   # re-read after truncation

    def test_header_variants_and_sanitising(self):
        tr = lv.Tracker()
        tr.model, tr.tools = "claude-opus-5-5", 12
        now = time.time()
        wide = lv.header_text("lane-a", tr, now - 40, True, 60, now)
        self.assertIn("idle for 40s", wide)
        self.assertIn("12 tools", wide)
        narrow = lv.header_text("a-very-long-lane-identifier-x", tr, now, True, 27, now)
        self.assertLessEqual(len(narrow), 27)
        self.assertIn("12t", narrow)
        tr.final = True
        self.assertIn("finished", lv.header_text("l", tr, now - 100, True, 60, now))
        line = lv.render_events([("tool", "Bash \x1b[31mred\x07")], 40, False)[0]
        self.assertNotIn("\x1b", line)
        self.assertNotIn("\x07", line)

    def test_unknown_lane_waits_exit_zero(self):
        r = subprocess.run([sys.executable, TOOL, "--once", "--no-color", "--home", self.home,
                            "--root", self.root, "no-such-lane"], capture_output=True, text=True, timeout=30)
        self.assertEqual(r.returncode, 0)
        self.assertIn("waiting", r.stdout)


if __name__ == "__main__":
    unittest.main()
