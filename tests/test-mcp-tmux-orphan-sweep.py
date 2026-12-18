#!/usr/bin/env python3
# AI-hint: A killed MiOS-MCP bridge leaves its private tmux server running; the next bridge must stop exactly those.
# AI-related: usr/libexec/mios/mios-mcp-server, usr/share/mios/mios.toml [mcp.tmux]
"""Orphan sweep of the MCP bridge's private tmux servers, on real tmux servers."""
import ast
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SOURCE = ROOT / "usr/libexec/mios/mios-mcp-server"
NAMES = {"_claim_private_directory", "_sweep_orphan_bridges"}


def load():
    """Compile only the two helpers: the server itself needs the MCP SDK."""
    tree = ast.parse(SOURCE.read_text(encoding="utf-8"))
    picked = [n for n in tree.body if isinstance(n, ast.FunctionDef) and n.name in NAMES]
    assert {n.name for n in picked} == NAMES, "orphan sweep helpers are missing"
    space = {"os": os, "shutil": shutil, "subprocess": subprocess}
    exec(compile(ast.Module(picked, []), str(SOURCE), "exec"), space)
    return space


@unittest.skipUnless(os.name == "posix" and shutil.which("tmux"), "needs tmux on Linux")
class OrphanSweep(unittest.TestCase):
    def setUp(self):
        self.mod = load()
        self.base = tempfile.mkdtemp(prefix="sweep-", dir="/tmp")
        self.addCleanup(shutil.rmtree, self.base, True)
        self.pids = []
        self.addCleanup(lambda: [subprocess.run(["kill", "-9", str(p)], capture_output=True) for p in self.pids])

    def bridge(self, name):
        path = os.path.join(self.base, f"uid-{os.getuid()}-{name}")
        os.mkdir(path, 0o700)
        env = {"PATH": os.environ["PATH"], "TMUX_TMPDIR": path, "TERM": "xterm"}
        subprocess.run(["tmux", "-L", "mcp-headless", "-f", os.devnull, "new-session", "-d", "/bin/sh"],
                       env=env, check=True)
        pid = int(subprocess.check_output(["tmux", "-L", "mcp-headless", "display-message", "-p", "#{pid}"], env=env))
        self.pids.append(pid)
        return path, pid

    @staticmethod
    def alive(pid):
        for _ in range(40):
            try:
                if Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1][0] == "Z":
                    return False
            except OSError:
                return False
            time.sleep(0.05)
        return True

    def test_only_the_dead_owners_server_is_stopped(self):
        orphan, orphan_pid = self.bridge("orphan")
        owned, owned_pid = self.bridge("owned")
        unknown, unknown_pid = self.bridge("nolock")
        os.close(self.mod["_claim_private_directory"](orphan))  # its owner died: the kernel dropped the lock
        held = self.mod["_claim_private_directory"](owned)
        self.addCleanup(os.close, held)
        self.assertEqual(self.mod["_sweep_orphan_bridges"](self.base), 1)
        self.assertFalse(self.alive(orphan_pid))
        self.assertFalse(os.path.exists(orphan))
        self.assertTrue(self.alive(owned_pid))
        self.assertTrue(os.path.isdir(owned))
        self.assertTrue(self.alive(unknown_pid), "a folder without a lock has an unknown owner")
        self.assertTrue(os.path.isdir(unknown))

    def test_lock_dies_with_a_killed_owner_and_is_not_inherited(self):
        path, pid = self.bridge("killed")
        code = ("import sys,os,shutil,subprocess,time;sys.path.insert(0,%r);"
                "import importlib.util as u;s=u.spec_from_file_location('t',%r);m=u.module_from_spec(s);"
                "s.loader.exec_module(m);m.load()['_claim_private_directory'](%r);"
                "c=subprocess.Popen(['sleep','30']);print(c.pid,flush=True);time.sleep(30)"
                % (str(ROOT), str(Path(__file__).resolve()), path))
        owner = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE, text=True)
        self.pids.append(int(owner.stdout.readline()))
        self.assertEqual(self.mod["_sweep_orphan_bridges"](self.base), 0)
        owner.kill()
        owner.wait()
        owner.stdout.close()
        self.assertEqual(self.mod["_sweep_orphan_bridges"](self.base), 1)
        self.assertFalse(self.alive(pid))

    def test_links_are_never_followed(self):
        path, pid = self.bridge("target")
        os.close(self.mod["_claim_private_directory"](path))
        other = tempfile.mkdtemp(prefix="sweep-", dir="/tmp")
        self.addCleanup(shutil.rmtree, other, True)
        os.symlink(path, os.path.join(other, f"uid-{os.getuid()}-link"))
        self.assertEqual(self.mod["_sweep_orphan_bridges"](other), 0)
        self.assertTrue(self.alive(pid))


if __name__ == "__main__":
    unittest.main()
