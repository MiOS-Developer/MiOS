#!/usr/bin/env python3
"""Unit tests for MiOS Open WebUI live tool fixes:
- _broker_send fail-closed behavior on socket.timeout and empty reply
  (both mios_verbs.py and mios_computer_use.py)
- list_windows / screen_layout structured --json dispatch & unwrapping
- mios-system-status WSL_DISTRO_NAME fallback
- mios-apps syntax, JSONL escaping, and --category filtering
"""
from __future__ import annotations

import asyncio
import importlib.machinery
import importlib.util
import json
import os
import socket
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]


def _load_mod(rel_path: str, name: str):
    path = REPO / rel_path
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


VERBS = _load_mod("usr/share/mios/owui/tools/mios_verbs.py", "mios_verbs_testmod")
CU_TOOL = _load_mod(
    "usr/share/mios/openwebui/tools/mios_computer_use.py", "mios_cu_tool_testmod"
)
SYS_STATUS = _load_mod(
    "usr/libexec/mios/mios-system-status", "mios_system_status_testmod"
)


class _UnixFakeBroker:
    """Minimal AF_UNIX server to test _broker_send edge cases deterministically."""

    def __init__(self, handler):
        self._handler = handler
        self._dir = tempfile.TemporaryDirectory(prefix="mios-broker-test-")
        self.sock_path = os.path.join(self._dir.name, "launcher.sock")
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(self.sock_path)
        self._srv.listen(4)
        self._stop = threading.Event()
        self._thread = threading.Thread(target=self._loop, daemon=True)
        self._thread.start()

    def _loop(self):
        self._srv.settimeout(0.1)
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            try:
                req = conn.recv(4096)
                self._handler(conn, req)
            finally:
                try:
                    conn.close()
                except OSError:
                    pass

    def close(self):
        self._stop.set()
        try:
            self._srv.close()
        except OSError:
            pass
        self._thread.join(timeout=1.0)
        self._dir.cleanup()


class BrokerSendTests(unittest.TestCase):
    def _assert_both(self, handler, *, capture: bool, timeout: float, check):
        for label, mod in (("mios_verbs", VERBS), ("mios_computer_use", CU_TOOL)):
            with self.subTest(module=label):
                broker = _UnixFakeBroker(handler)
                try:
                    with mock.patch.object(mod, "LAUNCHER_SOCKET", broker.sock_path):
                        res = mod._broker_send("echo hi", timeout=timeout, capture=capture)
                    check(res)
                finally:
                    broker.close()

    def test_timeout_empty_reply_fails_closed(self):
        def stall(conn, _req):
            time.sleep(0.4)

        def check(res):
            self.assertFalse(res["success"])
            self.assertEqual(res["exit_code"], -1)
            self.assertIn("timed out", res["stderr"])

        self._assert_both(stall, capture=True, timeout=0.08, check=check)

    def test_timeout_partial_reply_fails_closed(self):
        def partial(conn, _req):
            conn.sendall(b'{"exit_code": 0, "stdout": "trunc')
            time.sleep(0.4)

        def check(res):
            self.assertFalse(res["success"])
            self.assertEqual(res["exit_code"], -1)
            self.assertIn("timed out", res["stderr"])

        self._assert_both(partial, capture=True, timeout=0.08, check=check)

    def test_immediate_empty_eof_fails_closed(self):
        def eof(_conn, _req):
            pass

        def check(res):
            self.assertFalse(res["success"])
            self.assertEqual(res["exit_code"], -1)
            self.assertIn("empty reply", res["stderr"])

        self._assert_both(eof, capture=True, timeout=1.0, check=check)

    def test_capture_json_success_and_failure(self):
        def ok(conn, _req):
            conn.sendall(json.dumps({"exit_code": 0, "stdout": "hello", "stderr": ""}).encode())

        self._assert_both(
            ok,
            capture=True,
            timeout=1.0,
            check=lambda r: (
                self.assertTrue(r["success"]),
                self.assertEqual(r["exit_code"], 0),
                self.assertEqual(r["stdout"], "hello"),
            ),
        )

        def fail(conn, _req):
            conn.sendall(json.dumps({"exit_code": 2, "stdout": "", "stderr": "bad"}).encode())

        self._assert_both(
            fail,
            capture=True,
            timeout=1.0,
            check=lambda r: (
                self.assertFalse(r["success"]),
                self.assertEqual(r["exit_code"], 2),
                self.assertEqual(r["stderr"], "bad"),
            ),
        )

    def test_non_capture_timeout_fails_closed(self):
        def stall(conn, _req):
            time.sleep(0.4)

        def check(res):
            self.assertFalse(res["success"])
            self.assertIn("timed out", res["stderr"])

        self._assert_both(stall, capture=False, timeout=0.08, check=check)


class VerbsStructuredDesktopTests(unittest.TestCase):
    def test_list_windows_requests_json_and_unwraps_windows(self):
        tools = VERBS.Tools()
        sample = {
            "host": "MIOS",
            "ok": True,
            "count": 1,
            "windows": [{"hwnd": 1234, "pid": 5678, "title": "Notepad"}],
        }
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": json.dumps(sample), "stderr": ""},
        ) as m_send:
            out = json.loads(asyncio.run(tools.list_windows()))
        m_send.assert_called_once()
        self.assertEqual(m_send.call_args[0][0], "mios-pc-control window-list --json")
        self.assertTrue(out["success"])
        self.assertEqual(out["count"], 1)
        self.assertIsInstance(out["windows"], list)
        self.assertEqual(out["windows"][0]["pid"], 5678)

    def test_screen_layout_requests_json(self):
        tools = VERBS.Tools()
        sample = {"ok": True, "count": 1, "screens": [{"primary": True, "bounds": {"width": 1920, "height": 1080}}]}
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": json.dumps(sample), "stderr": ""},
        ) as m_send:
            out = json.loads(asyncio.run(tools.screen_layout()))
        m_send.assert_called_once()
        self.assertEqual(m_send.call_args[0][0], "mios-pc-control screen-layout --json")
        self.assertTrue(out["success"])
        self.assertEqual(out["screens"][0]["bounds"]["width"], 1920)


class SystemStatusTests(unittest.TestCase):
    def test_wsl_distro_env_fallback(self):
        with mock.patch.dict(os.environ, {"WSL_DISTRO_NAME": "podman-MiOS-DEV"}, clear=False):
            with mock.patch.object(SYS_STATUS, "_resolve_bin", return_value=None):
                with mock.patch.object(SYS_STATUS, "_run", return_value=(0, "6.18.0-WSL2 x86_64", "")):
                    real_open = open

                    def fake_open(path, *a, **kw):
                        if str(path) == "/proc/version":
                            return mock.mock_open(read_data="Linux version 6.18-microsoft-standard-WSL2")()
                        if str(path) == "/etc/wsl.conf":
                            return mock.mock_open(read_data="[boot]\nsystemd=true\n")()
                        if str(path) == "/etc/os-release":
                            return mock.mock_open(read_data='PRETTY_NAME="MiOS 0.3.0"\n')()
                        return real_open(path, *a, **kw)

                    with mock.patch("builtins.open", side_effect=fake_open):
                        info = SYS_STATUS._probe_os()
        self.assertTrue(info["is_wsl"])
        self.assertEqual(info["wsl_distro"], "podman-MiOS-DEV")


class MiosAppsScriptTests(unittest.TestCase):
    def test_bash_syntax_and_service_url_jsonl(self):
        script = REPO / "usr/libexec/mios/mios-apps"
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        r = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        r2 = subprocess.run(
            ["bash", str(script), "--json", "--category", "service-url"],
            capture_output=True,
            text=True,
            timeout=15,
        )
        self.assertEqual(r2.returncode, 0, r2.stderr)
        rows = [json.loads(line) for line in r2.stdout.splitlines() if line.strip()]
        self.assertGreaterEqual(len(rows), 5)
        self.assertTrue(all(row["category"] == "service-url" for row in rows))


class WinScanAndBrokerTests(unittest.TestCase):
    def test_win_scan_uwp_interop_fallback_filters_autogenerated_generically(self):
        ws = _load_mod("usr/libexec/mios/mios-win-scan", "mios_win_scan_testmod")
        emitted = []
        fake_stdout = "\n".join([
            "Contoso Studio|Contoso.Studio_abc123!App",
            "Sample App (AnyDistro)|Microsoft.AutoGenerated.{11111111-2222-3333-4444-555555555555}",
            "Bare Win32 Entry|C:\\Tools\\demo.exe",
            "Fabrikam Player|Fabrikam.Player_xyz789!Fabrikam.Main",
        ])
        fake_cp = mock.Mock(returncode=0, stdout=fake_stdout)
        with mock.patch.object(ws, "_emit", side_effect=lambda n, t, c: emitted.append((n, t, c))):
            with mock.patch.object(ws, "_interop_pwsh_argv", return_value=["/bin/pwsh"]):
                with mock.patch("subprocess.run", return_value=fake_cp):
                    ws._scan_startapps_interop("/mnt/c")
        self.assertEqual(
            emitted,
            [
                ("Contoso Studio", r"shell:AppsFolder\Contoso.Studio_abc123!App", "windows-app"),
                ("Fabrikam Player", r"shell:AppsFolder\Fabrikam.Player_xyz789!Fabrikam.Main", "windows-app"),
            ],
        )

    def test_win_scan_startmenu_discovers_all_users_and_skips_wslg_lnks(self):
        ws = _load_mod("usr/libexec/mios/mios-win-scan", "mios_win_scan_sm_testmod")
        emitted = []
        with tempfile.TemporaryDirectory() as td:
            sm1 = Path(td) / "Users/alice/AppData/Roaming/Microsoft/Windows/Start Menu/Programs"
            sm2 = Path(td) / "Users/bob/AppData/Roaming/Microsoft/Windows/Start Menu/Programs"
            sm1.mkdir(parents=True)
            sm2.mkdir(parents=True)
            (sm1 / "NativeApp.lnk").write_bytes(b"LNK\x00C:\\Program Files\\NativeApp\\app.exe")
            (sm1 / "ExportedLinuxApp.lnk").write_bytes("C:\\Windows\\System32\\wslg.exe".encode("utf-16le"))
            (sm2 / "SecondUserTool.lnk").write_bytes(b"LNK\x00C:\\Tools\\second.exe")
            with mock.patch.object(ws, "_emit", side_effect=lambda n, t, c: emitted.append((n, t, c))):
                ws._scan_startmenu(td)
        names = [row[0] for row in emitted]
        self.assertIn("NativeApp", names)
        self.assertIn("SecondUserTool", names)
        self.assertNotIn("ExportedLinuxApp", names)

    def test_launcher_daemon_avoids_login_profile_replay(self):
        src = (REPO / "usr/libexec/mios/mios-launcher-daemon").read_text(encoding="utf-8")
        self.assertNotIn('["bash", "-lc"', src)
        self.assertIn('["bash", "--noprofile", "--norc", "-c"', src)
        self.assertIn('env.pop("BASH_ENV", None)', src)


if __name__ == "__main__":
    unittest.main()
