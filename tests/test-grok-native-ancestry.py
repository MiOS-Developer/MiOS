"""Verify a stripped stdio witness can only recover an existing native head."""
import ast
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
tree = ast.parse((ROOT / "usr/libexec/mios/mios-mcp-server").read_text())
function = next(x for x in tree.body if isinstance(x, ast.FunctionDef) and x.name == "_native_ancestry_head_context")
code = compile(ast.Module([function], []), "native-ancestry", "exec")
uid = os.getuid()
SOCKET = f"/tmp/tmux-{uid}/mios-human"
ROW = "%8|400|%8|head|200|0|grok"
UI = {"socket":SOCKET, "pane":"%8", "window":"@10", "session":"mios", "tmux":f"{SOCKET},200,0"}
GEN = {"managed":True, "head":"%8","window":"@10","visible":True,"generation":"gen-1"}
CHAIN = {600:(500,6000),500:(400,5000),400:(300,4000),300:(200,3000),200:(100,2000),100:(1,1000)}


class SocketPath:
    def __init__(self, path):
        self.path = path

    def __str__(self):
        return self.path

    @property
    def parent(self):
        return SimpleNamespace(lstat=lambda: SimpleNamespace(st_uid=uid,st_mode=stat.S_IFDIR|0o700))

    def lstat(self):
        if self.path != SOCKET:
            raise FileNotFoundError(self.path)
        return SimpleNamespace(st_uid=uid,st_mode=stat.S_IFSOCK|0o600)

    def resolve(self):
        return self


class NativeAncestryTests(unittest.TestCase):
    def execute(self, *, env=None, enabled=True, chain=None, rows=ROW, current=ROW,
                launch=None, changed_pid=None, actor=True):
        count = {}
        chain = dict(CHAIN) if chain is None else chain
        receipts = iter(launch or [GEN, GEN])
        def identity(pid):
            count[pid] = count.get(pid, 0) + 1
            if pid == changed_pid and count[pid] > 1:
                return (chain[pid][0], chain[pid][1] + 1)
            if pid not in chain:
                raise RuntimeError("not same UID")
            return chain[pid]
        def tmux(args, **kw):
            self.assertEqual(args[3], SOCKET)
            return rows if "list-panes" in args else current
        ns = dict(os=os,re=re,stat=stat,subprocess=SimpleNamespace(
            check_output=tmux, SubprocessError=subprocess.SubprocessError),
            Path=SocketPath,mios_worker_launch=SimpleNamespace(process_identity=identity),
            mios_toml=SimpleNamespace(load_merged=lambda:{"keybindings":{"socket_name":"mios-human"}}),
            _ANCESTRY_STDIO_ENABLED=enabled,
            _native_ancestry_head_actor=lambda kind,chain,pane_pid: (500,chain[500],"worktree", "revision") if actor else None,
            _human_tmux_context=lambda path,pane: UI,
            _workspace_call=lambda action,ui: next(receipts))
        exec(code,ns)
        with patch.dict(os.environ,env or {},clear=True),patch.object(os,"getpid",return_value=600):
            return ns["_native_ancestry_head_context"]()

    def test_native_same_uid_unique_head(self):
        self.assertEqual(self.execute(),UI)

    def test_no_fallback_for_http_or_supplied_ambient(self):
        self.assertIsNone(self.execute(enabled=False))
        for env in ({"TMUX_PANE":"%8"},{"TMUX":"bad"},{"TMUX":""},{"TMUX_PANE":""},
                    {"MIOS_TMUX_UI_SOCKET":SOCKET},{"MIOS_TMUX_UI_PANE":""},
                    {"MIOS_TMUX_UI_PANE":"%8"},{"TMUXOS_HELPER":"1"},
                    {"MIOS_WORKER_LAUNCH_ID":"worker"},{"MIOS_AGENT_ROLE":"worker"}):
            with self.subTest(env=env):
                self.assertIsNone(self.execute(env=env))

    def test_detached_or_foreign_uid_no_head(self):
        self.assertIsNone(self.execute(chain={600:(500,6000),500:(1,5000)}))
        self.assertIsNone(self.execute(chain={600:(500,6000),500:(400,5000)}))

    def test_wrong_role_dead_pane_or_ambiguous(self):
        self.assertIsNone(self.execute(rows=ROW.replace("|head|","|worker|")))
        self.assertIsNone(self.execute(rows=ROW.replace("|0|grok","|1|grok")))
        self.assertIsNone(self.execute(rows=ROW+"\n"+ROW))
        self.assertIsNone(self.execute(actor=False))

    def test_pid_reuse_pane_or_generation_changes(self):
        self.assertIsNone(self.execute(changed_pid=400))
        self.assertIsNone(self.execute(current=ROW.replace("|head|","|worker|")))
        self.assertIsNone(self.execute(launch=[GEN,dict(GEN,generation="gen-2")]))
        self.assertIsNone(self.execute(launch=[dict(GEN,visible=False)]))


    def test_real_same_uid_kernel_process_identity(self):
        source = ast.parse((ROOT / "usr/lib/mios/mios_worker_launch.py").read_text())
        identity = next(f for f in source.body if isinstance(f, ast.FunctionDef) and f.name == "process_identity")
        ns = dict(Path=Path, os=os, Blocked=RuntimeError)
        exec(compile(ast.Module([identity], []), "process-identity", "exec"), ns)
        with subprocess.Popen(["sleep", "2"]) as child:
            try:
                parent, started = ns["process_identity"](child.pid)
                self.assertEqual(parent, os.getpid())
                self.assertGreater(started, 0)
            finally:
                child.terminate()

    def test_real_catalogued_actor_requires_exact_worktree(self):
        actor = next(f for f in tree.body if isinstance(f, ast.FunctionDef) and f.name == "_native_ancestry_head_actor")
        with tempfile.TemporaryDirectory() as temporary:
            prefix = Path(temporary)
            (prefix / "native").mkdir()
            executable = prefix / "native/grok"
            executable.touch()
            cfg = {"linux_prefix": str(prefix), "tools":[{"name":"grok","kind":"native"}]}
            ns = dict(Path=Path,os=os,_agent_cli_config=lambda:cfg,
                      mios_worker_launch=SimpleNamespace(worktree_identity=lambda cwd:("revision","root")))
            exec(compile(ast.Module([actor], []), "head-actor", "exec"),ns)
            caller = str(Path.cwd())
            for same in (True,False):
                def readlink(path):
                    return str(executable) if str(path).endswith("/exe") else caller if same else "/different/repo"
                with patch.object(os,"readlink",side_effect=readlink):
                    # Path.resolve may itself call readlink. Resolve the fixture
                    # before running the actor and stub only its canonical result.
                    with patch.object(Path,"resolve",return_value=executable):
                        result=ns["_native_ancestry_head_actor"]("grok",CHAIN,400)
                self.assertEqual(result is not None,same)


if __name__ == "__main__":
    unittest.main()
