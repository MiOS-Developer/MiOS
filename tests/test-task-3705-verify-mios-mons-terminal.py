#!/usr/bin/env python3
# AI-hint: Drive installed mios-mons in owned PTYs per the [tests.mons_verify] SSOT matrix; check glyphs and terminal restore.
# AI-related: usr/share/mios/mios.toml, tests/test-mios-mons-runtime.py, tools/native/mios-mons/src/capabilities.rs
"""Run as `python3 tests/test-task-3705-verify-mios-mons-terminal.py`.

Every child is a direct, owned PTY/pipe child with a scratch HOME and save; no tmux
server, display or existing pet save is touched. MIOS_MONS_BIN overrides the binary.
"""
import fcntl, os, pty, select, shutil, signal, struct, subprocess, tempfile, termios
import time, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def ssot():
    with (ROOT / "usr/share/mios/mios.toml").open("rb") as f:
        return tomllib.load(f)["tests"]["mons_verify"]


def binary():
    path = shutil.which(os.environ.get("MIOS_MONS_BIN", "mios-mons"))
    if not path:
        raise unittest.SkipTest("mios-mons is not installed; set MIOS_MONS_BIN")
    return path


class Run:
    """One owned PTY child. Context exit always reaps it."""

    def __init__(self, tmp, term, renderer, size):
        self.out = b""
        argv = [binary(), "--sample", "--seed", "513", "--save", str(Path(tmp) / "save.json"),
                "--renderer", renderer, "--dialogs", "inline"]
        env = {"PATH": "/usr/bin:/bin", "HOME": str(tmp), "TERM": term, "LANG": "C.UTF-8"}
        self.pid, self.fd = pty.fork()
        if self.pid == 0:
            try:
                fcntl.ioctl(0, termios.TIOCSWINSZ, struct.pack("HHHH", size[1], size[0], 0, 0))
                os.execve(argv[0], argv, env)
            finally:
                os._exit(127)
        self.status = None

    def pump(self, secs):
        end = time.monotonic() + secs
        while time.monotonic() < end and self.status is None:
            if select.select([self.fd], [], [], 0.05)[0]:
                try:
                    self.out += os.read(self.fd, 65536)
                except OSError:
                    break
            done, st = os.waitpid(self.pid, os.WNOHANG)
            if done:
                self.status = st
        return self

    def alive(self):
        if self.status is None:
            done, st = os.waitpid(self.pid, os.WNOHANG)
            if done:
                self.status = st
        return self.status is None

    def send(self, data):
        os.write(self.fd, data.encode())

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.status is None:
            os.kill(self.pid, signal.SIGKILL)
            os.waitpid(self.pid, 0)
        os.close(self.fd)


def quit_and_text(run, cfg):
    assert run.alive(), run.out
    run.send(cfg["quit_key"])
    run.pump(3)
    return run.out.decode("utf-8", "replace")


class TestMonsTerminal(unittest.TestCase):
    def setUp(self):
        self.cfg = ssot()
        self.tmp = tempfile.mkdtemp(prefix="mios-mons-3705-", dir="/var/tmp")
        self.addCleanup(shutil.rmtree, self.tmp, True)

    def test_profiles_render_and_restore(self):
        for prof in self.cfg["profiles"]:
            with self.subTest(prof["name"]), Run(self.tmp, prof["term"], prof["renderer"],
                                                 prof["size"]) as run:
                run.pump(1.5)
                text = quit_and_text(run, self.cfg)
                self.assertFalse(run.alive())
                self.assertEqual(os.waitstatus_to_exitcode(run.status), 0, text[-200:])
                self.assertTrue(text.startswith(self.cfg["enter_sequence"]))
                self.assertTrue(text.endswith(self.cfg["restore_tail"]), repr(text[-80:]))
                braille = sum(0x2800 <= ord(c) < 0x2900 for c in text)
                half = text.count("▀") + text.count("▄")
                glyph = prof["glyph"]
                self.assertEqual(braille > 0, glyph == "braille")
                self.assertEqual(half > 0, glyph == "half-block")
                if glyph == "ascii":
                    self.assertFalse(any(ord(c) > 0x7E for c in text.replace("\x1b", "")))
                if glyph == "none":
                    self.assertEqual(braille + half, 0)

    def test_key_release_does_not_act(self):
        prof = self.cfg["profiles"][1]
        with Run(self.tmp, prof["term"], prof["renderer"], prof["size"]) as run:
            run.pump(1.5)
            run.send(self.cfg["key_release_sequence"])
            run.pump(1)
            self.assertTrue(run.alive(), "a key release must not trigger the quit action")
            text = quit_and_text(run, self.cfg)
            self.assertEqual(text.count(self.cfg["restore_tail"]), 1)

    def test_redirected_output_is_plain(self):
        for term in ("xterm-256color", self.cfg["dumb_term"]):
            with self.subTest(term):
                p = subprocess.run([binary(), "--sample", "--seed", "513", "--save",
                                    str(Path(self.tmp) / f"{term}.json"), "--renderer", "braille"],
                                   stdin=subprocess.DEVNULL, capture_output=True, timeout=10,
                                   env={"PATH": "/usr/bin:/bin", "HOME": self.tmp, "TERM": term})
                self.assertEqual(p.returncode, 0)
                self.assertNotIn(b"\x1b", p.stdout)
                self.assertTrue(p.stdout.isascii())

    def test_dumb_terminal_never_enters_alternate_screen(self):
        with Run(self.tmp, self.cfg["dumb_term"], "braille", [80, 24]) as run:
            run.pump(1.5)
            self.assertNotIn(self.cfg["enter_sequence"], run.out.decode("utf-8", "replace"))

    def test_matrix_covers_required_cases(self):
        names = {p["name"] for p in self.cfg["profiles"]}
        self.assertTrue({"linux-vt-ascii", "utf8-half-block", "utf8-braille",
                         "short-wide-pane", "zero-size-pane"} <= names)
        self.assertEqual(self.cfg["quit_key"], "q")


if __name__ == "__main__":
    unittest.main()
