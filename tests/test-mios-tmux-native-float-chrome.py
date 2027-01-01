# AI-hint: Exercise actual tmux output over a PTY using a second tmux as the reader.
"""Exercise actual tmux output over a PTY using a second tmux as the reader."""
import os
from pathlib import Path
import shlex
import subprocess as sp
import sys
import tempfile
import time


def verify(candidate, outer, enabled, theme=None):
    with tempfile.TemporaryDirectory(prefix="mios-float-chrome-") as scratch:
        inner_sock = str(Path(scratch) / "inner")
        outer_sock = str(Path(scratch) / "outer")
        env = dict(os.environ, LC_ALL="C.UTF-8")
        env.pop("TMUX", None)
        env.pop("TMUX_PANE", None)

        def tm(binary, sock, *args):
            return sp.check_output(
                [binary, "-u", "-S", sock, *args], text=True, env=env, timeout=10
            ).rstrip("\n")

        def inner(*args):
            return tm(candidate, inner_sock, *args)

        def viewer(*args):
            return tm(outer, outer_sock, *args)

        def frame():
            return viewer("capture-pane", "-p", "-t", "=viewer:0.0").splitlines()

        def wait_for(check):
            until = time.monotonic() + 5
            rows = []
            while time.monotonic() < until:
                rows = frame()
                if check(rows):
                    return rows
                time.sleep(0.15)
            raise AssertionError("\n".join(rows))

        def cell(rows, x, y):
            return rows[y][x] if len(rows) > y and len(rows[y]) > x else " "

        cap_l, cap_r = chr(0xE0B6), chr(0xE0B4)
        try:
            inner("-f", "/dev/null", "new-session", "-d", "-s", "inner", "-x", "80", "-y", "28", "sleep 120")
            inner("set", "-g", "status", "off")
            inner("set", "-gw", "pane-border-status", "top")
            inner("set", "-gw", "pane-border-lines", "single")
            if theme is not None:
                inner("source-file", theme)
                inner("set", "-g", "status", "off")
                assert inner("show-options", "-gwqv", "@mios-float-chrome") == "1"
            else:
                inner("set", "-gw", "pane-border-format", "#{?#{pane_floating_flag},#[fill=blue]" + cap_l + " Terminal#[align=right]" + cap_r + ",Tiled}")
                inner("set", "-gw", "@mios-float-chrome", "1" if enabled else "0")
            inner("split-window", "-d", "-h", "-t", "=inner:", "sleep 120")
            launch = "exec env -u TMUX TERM=xterm-256color " + shlex.join(
                [candidate, "-u", "-S", inner_sock, "attach-session", "-t", "=inner"]
            )
            viewer("-f", "/dev/null", "new-session", "-d", "-s", "viewer", "-x", "80", "-y", "28", launch)
            floating = inner("new-pane", "-d", "-P", "-F", "#{pane_id}", "-x", "28", "-y", "12", "-X", "11", "-Y", "4", "-t", "=inner:", "sleep 120")
            f = "#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}|#{pane_floating_flag}"
            x, y, w, h, flag = map(int, inner("display-message", "-pt", floating, f).split("|"))
            assert flag == 1 and x and y
            expected = {(x - 1, y - 1): cap_l, (x + w, y - 1): cap_r,
                        (x - 1, y + h): chr(0x2570), (x + w, y + h): chr(0x256F)}
            if enabled:
                rows = wait_for(lambda r: all(cell(r, px, py) == ch for (px, py), ch in expected.items()))
            else:
                rows = wait_for(lambda r: cell(r, x - 1, y - 1) == chr(0x250C)
                    and cell(r, x + w, y + h) == chr(0x2518))
            assert any(chr(0x2502) in line[39:42] for line in rows[y + h + 1:]), "tiled piping disappeared behind the float"
            print("PASS", "edge caps and rounded float" if enabled else "legacy chrome without opt-in", "with tiled piping intact")
        finally:
            for binary, sock in ((outer, outer_sock), (candidate, inner_sock)):
                sp.run([binary, "-S", sock, "kill-server"], env=env, capture_output=True, timeout=5)


if __name__ == "__main__":
    for enabled in (True, False):
        verify(str(Path(sys.argv[1]).resolve(strict=True)), sys.argv[2] if len(sys.argv) > 2 else "/usr/bin/tmux", enabled,
               sys.argv[3] if enabled and len(sys.argv) > 3 else None)
