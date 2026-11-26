# AI-hint: Isolated coderun lifecycle checks for per-user paths, generated Quadlets, snapshots and broker socket contexts.
# AI-related: /usr/libexec/mios/mios-coderun-session, /usr/libexec/mios/mios-coderun-broker, /usr/libexec/mios/mios-coderun-codemode
# AI-functions: TestCoderunLifecycle, TestBrokerContext
from __future__ import annotations

import importlib.machinery
import importlib.util
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[4]
SESSION = ROOT / "usr/libexec/mios/mios-coderun-session"
TEMPLATE = ROOT / "usr/share/containers/systemd/users/mios-coderun-sandbox@.container"


def load(name, relative):
    loader = importlib.machinery.SourceFileLoader(name, str(ROOT / relative))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


class TestCoderunLifecycle(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-coderun-test-")
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.home = self.root / "operator-home"
        self.runtime = self.root / "runtime"
        self.bin = self.root / "bin"
        for p in (self.home, self.runtime, self.bin):
            p.mkdir(mode=0o700)
        self.env = dict(os.environ, HOME=str(self.home), XDG_RUNTIME_DIR=str(self.runtime),
                        GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1",
                        MIOS_TOML_ROOT=str(ROOT), MIOS_VENDOR_TOML=str(ROOT / "usr/share/mios/mios.toml"),
                        MIOS_HOST_TOML=str(self.root / "absent-host.toml"),
                        MIOS_USER_TOML=str(self.root / "absent-user.toml"),
                        MIOS_VENDOR_TOML_D=str(self.root / "no-vendor-d"),
                        MIOS_HOST_TOML_D=str(self.root / "no-host-d"),
                        MIOS_USER_TOML_D=str(self.root / "no-user-d"),
                        PATH=str(self.bin) + os.pathsep + os.environ["PATH"],
                        MIOS_TEST_CALLS=str(self.root / "calls"))
        for key in ("MIOS_CODERUN_WORKSPACE_ROOT", "MIOS_CODERUN_SNAPSHOTS_ROOT",
                    "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"):
            self.env.pop(key, None)
        stub = """#!/usr/bin/python3
import json,os,pathlib,socket,sys
name=pathlib.Path(sys.argv[0]).name
with open(os.environ['MIOS_TEST_CALLS'],'a') as f:f.write(json.dumps([name]+sys.argv[1:])+'\\n')
if name=='systemctl' and 'is-active' in sys.argv:raise SystemExit(0 if os.environ.get('MIOS_TEST_ACTIVE') else 3)
if name=='systemctl' and 'stop' in sys.argv and os.environ.get('MIOS_TEST_STOP_FAIL'):raise SystemExit(1)
if name=='systemd-run':
    sid=sys.argv[sys.argv.index('--session')+1]
    s=socket.socket(socket.AF_UNIX);s.bind(os.environ['XDG_RUNTIME_DIR']+'/mios-coderun-'+sid+'.sock');s.close()
if name=='podman' and os.environ.get('MIOS_TEST_EXEC_FAIL'):raise SystemExit(1)
"""
        for name in ("systemctl", "systemd-run", "podman"):
            (self.bin / name).write_text(stub)
            (self.bin / name).chmod(0o755)

    def run_helper(self, action, sid="proof"):
        return subprocess.run(["bash", str(SESSION), action, sid], env=self.env,
                              capture_output=True, text=True, timeout=15)

    def check_ok(self, result):
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def git(self, directory, *args):
        return subprocess.check_output(["git", "-C", str(directory), *args],
                                       env=self.env, text=True).strip()

    def test_default_paths_follow_operator_and_service_account_home(self):
        for name in ("operator-home", "service-home"):
            with self.subTest(home=name):
                home = self.root / name
                home.mkdir(mode=0o700, exist_ok=True)
                self.env["HOME"] = str(home)
                self.check_ok(self.run_helper("start", name))
                project = home / "coderuns" / name
                self.assertTrue((project / ".git").is_dir())
                self.assertTrue((home / ".coderun-snapshots" / name).is_dir())
                self.assertEqual(project.stat().st_mode & 0o777, 0o700)
                self.assertFalse((home / ".gitconfig").exists())
                self.assertEqual(self.git(project, "log", "-1", "--format=%an"), "MiOS Snapshot")
                self.check_ok(self.run_helper("stop", name))
                self.assertFalse((self.runtime / f"containers/systemd/mios-coderun-sandbox@{name}.container.d").exists())

    @unittest.skipUnless(Path("/usr/libexec/podman/quadlet").exists(), "native Quadlet generator unavailable")
    def test_custom_path_survives_native_quadlet_projection(self):
        project_root = self.home / 'custom projects % "quoted"'
        self.env["MIOS_CODERUN_WORKSPACE_ROOT"] = str(project_root)
        self.check_ok(self.run_helper("start"))
        unitdir = self.runtime / "containers/systemd"
        shutil.copyfile(TEMPLATE, unitdir / TEMPLATE.name)
        r = subprocess.run(["/usr/libexec/podman/quadlet", "--user", "--dryrun"],
                           env=dict(self.env, QUADLET_UNIT_DIRS=str(unitdir)),
                           capture_output=True, text=True, timeout=10)
        self.check_ok(r)
        generated = r.stdout + r.stderr
        self.assertIn("mios-coderun-sandbox@proof.service", generated)
        self.assertIn("custom projects %%", generated)
        self.assertIn('quoted', generated)
        self.assertNotIn("--userns=keep-id", generated)
        self.assertIn("--read-only", generated)
        self.assertIn("--security-opt=no-new-privileges", generated)
        self.check_ok(self.run_helper("stop"))
        self.assertTrue((unitdir / TEMPLATE.name).exists(), "vendor template must not be removed")

    def test_active_session_rejects_workspace_switch(self):
        self.check_ok(self.run_helper("start"))
        override = self.runtime / "containers/systemd/mios-coderun-sandbox@proof.container.d/50-mios-session.conf"
        before = override.read_bytes()
        self.env["MIOS_TEST_ACTIVE"] = "1"
        self.env["MIOS_CODERUN_WORKSPACE_ROOT"] = str(self.home / "different")
        result = self.run_helper("start")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("stop the running session", result.stderr)
        self.assertEqual(override.read_bytes(), before)
        self.assertTrue((self.runtime / "mios-coderun-proof.sock").exists())

    def test_failed_exec_init_cleans_own_projection_and_broker_socket(self):
        self.env["MIOS_TEST_EXEC_FAIL"] = "1"
        self.assertNotEqual(self.run_helper("start").returncode, 0)
        self.assertFalse((self.runtime / "mios-coderun-proof.sock").exists())
        self.assertFalse((self.runtime / "containers/systemd/mios-coderun-sandbox@proof.container.d").exists())

    def test_failed_stop_does_not_report_success_or_delete_running_socket(self):
        self.check_ok(self.run_helper("start"))
        self.env["MIOS_TEST_STOP_FAIL"] = "1"
        result = self.run_helper("stop")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("sandbox unit stopped", result.stdout)
        self.assertTrue((self.runtime / "mios-coderun-proof.sock").exists())

    def test_invalid_ids_and_paths_fail_before_units_or_files(self):
        for sid in ("../escape", "a/b", "-option", "two words", "", "a" * 65):
            self.assertEqual(self.run_helper("start", sid).returncode, 64)
        for path in ("relative", "/tmp/bad\npath", "/tmp/bad\rpath", "/tmp/volume:option"):
            self.env["MIOS_CODERUN_WORKSPACE_ROOT"] = path
            self.assertEqual(self.run_helper("start").returncode, 64)
        self.assertFalse((self.root / "calls").exists())

    def test_snapshot_preserves_dirty_tree_and_ignores_old_stash(self):
        project = self.home / "coderuns/proof"
        project.mkdir(parents=True)
        (project / "data").write_text("initial")
        self.check_ok(self.run_helper("snap"))
        (project / "old").write_text("older unrelated data")
        self.git(project, "-c", "user.name=Fixture", "-c", "user.email=fixture@localhost",
                 "stash", "push", "--include-untracked", "-m", "older")
        old = self.git(project, "rev-parse", "refs/stash")
        self.check_ok(self.run_helper("snap"))
        self.assertFalse((project / "old").exists())
        self.assertEqual(self.git(project, "rev-parse", "refs/stash"), old)
        (project / "data").write_text("changed")
        (project / "new").write_text("untracked")
        before = self.git(project, "status", "--porcelain")
        self.check_ok(self.run_helper("snap"))
        self.assertEqual(self.git(project, "status", "--porcelain"), before)
        self.assertEqual((project / "data").read_text(), "changed")
        self.assertEqual((project / "new").read_text(), "untracked")
        self.assertNotEqual(self.git(project, "rev-parse", "refs/stash"), old)
        self.assertFalse((self.home / ".gitconfig").exists())


class TestBrokerContext(unittest.TestCase):
    def setUp(self):
        self.module = load("mios_broker_test", "usr/libexec/mios/mios-coderun-broker")
        self.state = {"context": None}
        self.socket = types.SimpleNamespace(close=lambda: self.state.update(closed=True))
        self.fake = types.SimpleNamespace(
            is_selinux_enabled=lambda: 1,
            getcon=lambda: (0, "unconfined_u:unconfined_r:unconfined_t:s0"),
            getsockcreatecon=lambda: (0, None),
            setsockcreatecon=self.setcon)

    def setcon(self, value):
        if self.state.get("fail_select") and value:
            return -1
        if self.state.get("fail_restore") and value is None:
            return -1
        self.state["context"] = value
        return 0

    def test_dedicated_type_and_restore(self):
        def create(*args):
            self.assertEqual(self.state["context"], "unconfined_u:object_r:mios_coderun_broker_socket_t:s0")
            return self.socket
        with patch.dict(sys.modules, {"selinux": self.fake}), patch.object(self.module.socket, "socket", side_effect=create):
            self.assertIs(self.module.create_broker_socket(), self.socket)
        self.assertIsNone(self.state["context"])

    def test_missing_policy_fails_before_socket(self):
        self.state["fail_select"] = True
        with patch.dict(sys.modules, {"selinux": self.fake}), patch.object(self.module.socket, "socket") as create:
            with self.assertRaises(RuntimeError):
                self.module.create_broker_socket()
            create.assert_not_called()

    def test_constructor_failure_restores_context(self):
        with patch.dict(sys.modules, {"selinux": self.fake}), patch.object(self.module.socket, "socket", side_effect=OSError):
            with self.assertRaises(OSError):
                self.module.create_broker_socket()
        self.assertIsNone(self.state["context"])

    def test_restore_failure_closes_socket(self):
        self.state["fail_restore"] = True
        with patch.dict(sys.modules, {"selinux": self.fake}), patch.object(self.module.socket, "socket", return_value=self.socket):
            with self.assertRaises(RuntimeError):
                self.module.create_broker_socket()
        self.assertTrue(self.state["closed"])


if __name__ == "__main__":
    unittest.main()
