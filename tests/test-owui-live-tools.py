#!/usr/bin/env python3
# AI-hint: Hermetic tests for the Open WebUI live tool fixes: the agent-pipe dispatch client, structured desktop dispatch, Windows launch resolution and app listing.
# AI-related: usr/libexec/mios/mios-launch, usr/libexec/mios/mios-windows, usr/libexec/mios/mios-apps, usr/libexec/mios/mios-win-scan, usr/libexec/mios/mios-launcher-daemon, usr/libexec/mios/mios-knowledge-search, usr/libexec/mios/mios-os-recipe, usr/libexec/mios/mios-web-search, tools/lib/miosd.sh
"""Unit tests for MiOS Open WebUI live tool fixes:
- the agent-pipe /v1/dispatch client of both Open WebUI tools (mios_verbs.py and
  mios_computer_use.py): the signed-in person and chat, refusals, timeouts
- list_windows / screen_layout dispatch & unwrapping
- mios-system-status WSL_DISTRO_NAME fallback
- mios-apps syntax, JSONL escaping, and --category filtering
"""
from __future__ import annotations

import asyncio
import contextlib
import grp
import importlib.machinery
import importlib.util
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
_MIOS_LIB_DIR = str(REPO / "usr/lib/mios")
if _MIOS_LIB_DIR not in sys.path:
    sys.path.insert(0, _MIOS_LIB_DIR)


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
MIOSD = str(REPO / "tools/lib/miosd.sh")


def _run_tool(tool: str, *args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    """Run a tool that is compiled into miosd; skip the test when no build has it."""
    done = subprocess.run([MIOSD, tool, *args], env={**os.environ, **(env or {})},
                          capture_output=True, text=True, timeout=60)
    if done.returncode == 127:
        raise unittest.SkipTest(done.stderr.strip())
    return done


@contextlib.contextmanager
def _json_server(answer):
    """A loopback server: `answer(method, path, body)` gives each JSON reply; yields its address."""
    class _Handler(BaseHTTPRequestHandler):
        def _reply(self):
            sent = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            raw = json.dumps(answer(self.command, self.path, json.loads(sent) if sent else None)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(raw)))
            self.end_headers()
            self.wfile.write(raw)

        do_GET = do_POST = _reply

        def log_message(self, *_args):
            pass

    srv = HTTPServer(("127.0.0.1", 0), _Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        yield f"http://127.0.0.1:{srv.server_address[1]}"
    finally:
        srv.shutdown()
        srv.server_close()


PERSON = {"id": "owui-user-1", "name": "Pat Example", "email": "pat@example.test", "role": "admin"}


def _reply(output: str = "", *, success: bool = True, exit_code: int = 0, stderr: str = "", **extra) -> dict:
    """An agent-pipe /v1/dispatch envelope."""
    return {"success": success, "exit_code": exit_code, "output": output, "stderr": stderr, **extra}


class _FakeAgentPipe:
    """A private HTTP agent-pipe on loopback that records each /v1/dispatch request."""

    def __init__(self, answer):
        self.requests: list = []
        fake = self

        class _Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", "0"))) or b"{}")
                fake.requests.append({"path": self.path, "headers": dict(self.headers), "body": body})
                status, payload = answer(body)
                if isinstance(payload, (int, float)):
                    time.sleep(payload)
                    status, payload = 200, {"success": True, "output": ""}
                raw = payload if isinstance(payload, bytes) else json.dumps(payload).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def log_message(self, *_args):
                pass

        self.srv = HTTPServer(("127.0.0.1", 0), _Handler)
        self.base = f"http://127.0.0.1:{self.srv.server_address[1]}"
        threading.Thread(target=self.srv.serve_forever, daemon=True).start()

    def close(self):
        self.srv.shutdown()
        self.srv.server_close()


# The agent-pipe is a private fake on loopback; no live service is reached.
class DispatchClientTests(unittest.TestCase):
    def _both(self, answer, check, *, user=PERSON, chat="chat-9", timeout=2.0):
        for label, mod in (("mios_verbs", VERBS), ("mios_computer_use", CU_TOOL)):
            with self.subTest(module=label):
                pipe = _FakeAgentPipe(answer)
                try:
                    with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": pipe.base}):
                        res = mod._dispatch_verb("open_app", {"name": "spotify", "drop": None},
                                                 user=user, chat=chat, timeout=timeout)
                    check(res, pipe.requests)
                finally:
                    pipe.close()

    def test_success_names_the_person_and_the_chat(self):
        def check(res, requests):
            self.assertTrue(res["success"])
            self.assertEqual(res["output"], "launched")
            self.assertEqual(len(requests), 1)
            sent = requests[0]
            self.assertEqual(sent["path"], "/v1/dispatch")
            self.assertEqual(sent["body"], {"tool": "open_app", "args": {"name": "spotify"},
                                            "conversation": "openwebui:chat-9"})
            headers = {k.lower(): v for k, v in sent["headers"].items()}
            self.assertEqual(headers["x-openwebui-user-id"], "owui-user-1")
            self.assertEqual(headers["x-openwebui-user-email"], "pat@example.test")
            self.assertEqual(headers["x-openwebui-user-name"], "Pat Example")
            self.assertEqual(headers["x-openwebui-chat-id"], "chat-9")

        self._both(lambda body: (200, _reply("launched")), check)

    def test_nobody_signed_in_is_never_sent(self):
        def check(res, requests):
            self.assertFalse(res["success"])
            self.assertEqual(requests, [])
            self.assertIn("did not say who is signed in", res["stderr"])

        for user in (None, {}, {"name": "no id"}):
            self._both(lambda body: (200, _reply("launched")), check, user=user)

    def test_refusals_and_gates_say_what_failed(self):
        def refused(body):
            return 401, {"error": "this account may not use the MiOS tools here"}

        self._both(refused, lambda res, _r: (
            self.assertFalse(res["success"]),
            self.assertIn("HTTP 401", res["stderr"]),
            self.assertIn("may not use the MiOS tools", res["stderr"]),
        ))

        def front_end_refused(body):
            return 403, _reply(success=False, exit_code=126, stderr="open_app did not run: it did not say who is signed in")

        self._both(front_end_refused, lambda res, _r: (
            self.assertFalse(res["success"]),
            self.assertEqual(res["stderr"], "open_app did not run: it did not say who is signed in"),
        ))

        def held(body):
            return 200, _reply(success=False, exit_code=126, stderr="open_app needs your OK first",
                               hitl_blocked=True)

        self._both(held, lambda res, _r: (
            self.assertFalse(res["success"]),
            self.assertTrue(res["hitl_blocked"]),
            self.assertEqual(res["stderr"], "open_app needs your OK first"),
        ))

        self._both(lambda body: (200, b"not json"), lambda res, _r: self.assertIn("was not JSON", res["stderr"]))
        self._both(lambda body: (200, _reply(success=False, exit_code=3)),
                   lambda res, _r: self.assertIn("exit code 3", res["stderr"]))

    def test_timeout_and_unreachable_say_so(self):
        self._both(lambda body: (200, 0.6), lambda res, _r: (
            self.assertFalse(res["success"]),
            self.assertIn("did not answer within", res["stderr"]),
        ), timeout=0.2)
        for label, mod in (("mios_verbs", VERBS), ("mios_computer_use", CU_TOOL)):
            with self.subTest(module=label):
                probe = socket.socket()
                probe.bind(("127.0.0.1", 0))
                port = probe.getsockname()[1]
                probe.close()
                with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": f"http://127.0.0.1:{port}"}):
                    res = mod._dispatch_verb("open_app", {"name": "x"}, user=PERSON, chat="", timeout=1.0)
                self.assertFalse(res["success"])
                self.assertIn("could not be reached", res["stderr"])
                with mock.patch.dict(os.environ, {"MIOS_AGENT_PIPE_URL": "", "OPENAI_API_BASE_URL": ""}):
                    res = mod._dispatch_verb("open_app", {"name": "x"}, user=PERSON, chat="", timeout=1.0)
                self.assertIn("OPENAI_API_BASE_URL is not set", res["stderr"])


class VerbsStructuredDesktopTests(unittest.TestCase):
    def test_list_windows_dispatches_the_verb_and_unwraps_windows(self):
        tools = VERBS.Tools()
        sample = {
            "host": "MIOS",
            "ok": True,
            "count": 1,
            "windows": [{"hwnd": 1234, "pid": 5678, "title": "Notepad"}],
        }
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(json.dumps(sample))) as m_send:
            out = json.loads(asyncio.run(tools.list_windows(__user__=PERSON)))
        m_send.assert_called_once()
        self.assertEqual(m_send.call_args[0][:2], ("list_windows", {}))
        self.assertEqual(m_send.call_args.kwargs["user"], PERSON)
        self.assertTrue(out["success"])
        self.assertEqual(out["count"], 1)
        self.assertIsInstance(out["windows"], list)
        self.assertEqual(out["windows"][0]["pid"], 5678)

    def test_screen_layout_dispatches_the_verb(self):
        tools = VERBS.Tools()
        sample = {"ok": True, "count": 1, "screens": [{"primary": True, "bounds": {"width": 1920, "height": 1080}}]}
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(json.dumps(sample))) as m_send:
            out = json.loads(asyncio.run(tools.screen_layout()))
        m_send.assert_called_once()
        self.assertEqual(m_send.call_args[0][:2], ("screen_layout", {}))
        self.assertTrue(out["success"])
        self.assertEqual(out["screens"][0]["bounds"]["width"], 1920)


class SystemStatusTests(unittest.TestCase):
    def test_wsl_distro_env_fallback(self):
        def read(path):
            try:
                return Path(path).read_text(encoding="utf-8")
            except OSError:
                return ""

        kernel = read("/proc/version").lower()
        is_wsl = "microsoft" in kernel or "wsl" in kernel
        named = [line.split("=", 1)[1].strip() for line in read("/etc/wsl.conf").splitlines()
                 if line.strip().startswith("hostname") and "=" in line]
        # The variable names a distribution only on a WSL kernel, and /etc/wsl.conf goes before it.
        expected = ((named and named[0]) or "podman-MiOS-DEV") if is_wsl else None
        with tempfile.TemporaryDirectory() as td:
            done = _run_tool("mios-system-status",
                             env={"WSL_DISTRO_NAME": "podman-MiOS-DEV", "MIOS_PORTS_LLM_LIGHT": "1", "HOME": td})
        self.assertEqual(done.returncode, 0, done.stderr)
        info = json.loads(done.stdout)["os"]
        self.assertEqual((info["is_wsl"], info["wsl_distro"]), (is_wsl, expected))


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

    def test_startapps_cache_exempts_protocol_uris_and_paths(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        if not os.path.isdir("/mnt/c/Windows"):
            self.skipTest("WSL /mnt/c/Windows not present")
        script = REPO / "usr/libexec/mios/mios-apps"
        with tempfile.TemporaryDirectory() as td:
            env_dir = Path(td) / "agent-env"
            env_dir.mkdir()
            (env_dir / "windows-apps.cache").write_text(
                "\n".join([
                    "Proto App|proto://launch/42",
                    "Scheme App|scheme:action",
                    "Scheme Plus App|scheme+v2:open",
                    "Drive App|C:\\Tools\\demo.exe",
                    "Prefixed App|shell:AppsFolder\\Vendor.One_abc!App",
                    "Colon Title App|App: Subtitle",
                    "Store App|Vendor.Store_abc123!App",
                ]) + "\n",
                encoding="utf-8",
            )
            bindir = Path(td) / "bin"
            bindir.mkdir()
            fake_win = bindir / "mios-windows"
            fake_win.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            fake_win.chmod(0o755)
            fake_scan = Path(td) / "no-win-scan"
            fake_scan.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            fake_scan.chmod(0o755)
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_AGENT_ENV_DIR": str(env_dir),
                "MIOS_WIN_SCAN": str(fake_scan),
                "MIOS_WINDOWS_PWSH": str(Path(td) / "no-pwsh"),
                "WINDOWS_POWERSHELL": str(Path(td) / "no-win-pwsh"),
            }
            r = subprocess.run(
                ["bash", str(script), "--json", "--category", "windows-app"],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            rows = [json.loads(line) for line in r.stdout.splitlines() if line.strip()]
            launches = {row["description"]: row["launch"] for row in rows}
            self.assertEqual(launches["Proto App (proto://launch/42)"], 'mios-windows launch "proto://launch/42"')
            self.assertEqual(launches["Scheme App (scheme:action)"], 'mios-windows launch "scheme:action"')
            self.assertEqual(launches["Scheme Plus App (scheme+v2:open)"], 'mios-windows launch "scheme+v2:open"')
            self.assertEqual(launches["Drive App (C:\\Tools\\demo.exe)"], 'mios-windows launch "C:\\Tools\\demo.exe"')
            self.assertEqual(
                launches["Prefixed App (shell:AppsFolder\\Vendor.One_abc!App)"],
                'mios-windows launch "shell:AppsFolder\\Vendor.One_abc!App"',
            )
            self.assertEqual(
                launches["Colon Title App (App: Subtitle)"],
                'mios-windows launch "shell:AppsFolder\\App: Subtitle"',
            )
            self.assertEqual(
                launches["Store App (Vendor.Store_abc123!App)"],
                'mios-windows launch "shell:AppsFolder\\Vendor.Store_abc123!App"',
            )

    def test_service_url_cold_cache_skips_windows_and_honors_pwsh_override(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        script = REPO / "usr/libexec/mios/mios-apps"
        with tempfile.TemporaryDirectory(prefix="mios-apps-cold-") as td:
            base = Path(td)
            env_dir = base / "empty-agent-env"
            env_dir.mkdir()
            bindir = base / "bin"
            bindir.mkdir()
            calls = base / "calls.log"
            fake_win = bindir / "mios-windows"
            fake_win.write_text(f"#!/bin/sh\necho mios-windows >> '{calls}'\nexit 0\n", encoding="utf-8")
            fake_win.chmod(0o755)
            fake_scan = base / "win-scan"
            fake_scan.write_text(f"#!/bin/sh\necho win-scan >> '{calls}'\nexit 1\n", encoding="utf-8")
            fake_scan.chmod(0o755)
            fake_pwsh = base / "fake-pwsh"
            fake_pwsh.write_text(
                f"#!/bin/sh\necho mios-pwsh >> '{calls}'\nprintf '%s\\n' 'Demo Start Menu App'\n",
                encoding="utf-8",
            )
            fake_pwsh.chmod(0o755)
            trap_pwsh = base / "trap-pwsh"
            trap_pwsh.write_text(f"#!/bin/sh\necho trap-pwsh >> '{calls}'\nexit 1\n", encoding="utf-8")
            trap_pwsh.chmod(0o755)

            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_AGENT_ENV_DIR": str(env_dir),
                "MIOS_WIN_SCAN": str(fake_scan),
                "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
                "WINDOWS_POWERSHELL": str(base / "no-win-pwsh"),
            }
            t0 = time.monotonic()
            r = subprocess.run(
                ["bash", str(script), "--json", "--category", "service-url"],
                env=env, capture_output=True, text=True, timeout=10,
            )
            elapsed = time.monotonic() - t0
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertLess(elapsed, 2.0, f"cold --category service-url took {elapsed:.2f}s")
            self.assertFalse(calls.exists(), f"unexpected Windows call(s): {calls.read_text() if calls.exists() else ''}")
            rows = [json.loads(line) for line in r.stdout.splitlines() if line.strip()]
            self.assertGreaterEqual(len(rows), 5)
            self.assertTrue(all(row["category"] == "service-url" for row in rows))

            if os.path.isdir("/mnt/c/Windows"):
                # Negative/alignment check: when --category windows-gui IS requested, MIOS_WINDOWS_PWSH overrides WINDOWS_POWERSHELL
                env_win = {
                    **env,
                    "MIOS_WINDOWS_PWSH": str(fake_pwsh),
                    "WINDOWS_POWERSHELL": str(trap_pwsh),
                }
                r_win = subprocess.run(
                    ["bash", str(script), "--json", "--category", "windows-gui"],
                    env=env_win, capture_output=True, text=True, timeout=30,
                )
                self.assertEqual(r_win.returncode, 0, r_win.stderr)
                recorded_calls = calls.read_text(encoding="utf-8").splitlines()
                self.assertIn("mios-pwsh", recorded_calls)
                self.assertNotIn("trap-pwsh", recorded_calls)
                win_rows = [json.loads(line) for line in r_win.stdout.splitlines() if line.strip()]
                self.assertTrue(any(row.get("name") == "Demo Start Menu App" for row in win_rows))


class WinScanAndBrokerTests(unittest.TestCase):
    def _win_scan(self, drive, **env):
        """What mios-win-scan lists of the Windows drive mounted at `drive`."""
        (drive / "Windows").mkdir(parents=True, exist_ok=True)
        done = _run_tool("mios-win-scan", env={"MIOS_WIN_C": str(drive), "MIOS_WIN_USER": "",
                                               "MIOS_WINDOWS_PWSH": str(drive / "no-pwsh"), **env})
        self.assertEqual((done.returncode, done.stderr), (0, ""))
        return [tuple(line.split("|")) for line in done.stdout.splitlines()]

    def test_win_scan_uwp_interop_fallback_filters_autogenerated_generically(self):
        listed = "\n".join([
            "Contoso Studio|Contoso.Studio_abc123!App",
            "Sample App (AnyDistro)|Microsoft.AutoGenerated.{11111111-2222-3333-4444-555555555555}",
            "Bare Win32 Entry|C:\\Tools\\demo.exe",
            "Proto Tool|proto://launch/42!x",
            "Scheme Tool|scheme:action!1",
            "Drive Tool|C:\\Tools\\demo!1.exe",
            "Already Prefixed|shell:AppsFolder\\Vendor.One_abc!App",
            "Fabrikam Player|Fabrikam.Player_xyz789!Fabrikam.Main",
        ])
        with tempfile.TemporaryDirectory() as td:
            pwsh = Path(td) / "pwsh"
            pwsh.write_text(f"#!/bin/sh\ncat <<'EOF'\n{listed}\nEOF\n", encoding="utf-8")
            pwsh.chmod(0o755)
            found = self._win_scan(Path(td) / "c", MIOS_WINDOWS_PWSH=str(pwsh))
        self.assertEqual(
            found,
            [
                ("Contoso Studio", r"shell:AppsFolder\Contoso.Studio_abc123!App", "windows-app"),
                ("Proto Tool", "proto://launch/42!x", "windows-app"),
                ("Scheme Tool", "scheme:action!1", "windows-app"),
                ("Drive Tool", r"C:\Tools\demo!1.exe", "windows-app"),
                ("Already Prefixed", r"shell:AppsFolder\Vendor.One_abc!App", "windows-app"),
                ("Fabrikam Player", r"shell:AppsFolder\Fabrikam.Player_xyz789!Fabrikam.Main", "windows-app"),
            ],
        )

    def test_win_scan_startmenu_discovers_all_users_and_skips_wslg_lnks(self):
        with tempfile.TemporaryDirectory() as td:
            sm1 = Path(td) / "Users/alice/AppData/Roaming/Microsoft/Windows/Start Menu/Programs"
            sm2 = Path(td) / "Users/bob/AppData/Roaming/Microsoft/Windows/Start Menu/Programs"
            sm1.mkdir(parents=True)
            sm2.mkdir(parents=True)
            (sm1 / "NativeApp.lnk").write_bytes(b"LNK\x00C:\\Program Files\\NativeApp\\app.exe")
            (sm1 / "ExportedLinuxApp.lnk").write_bytes("C:\\Windows\\System32\\wslg.exe".encode("utf-16le"))
            (sm2 / "SecondUserTool.lnk").write_bytes(b"LNK\x00C:\\Tools\\second.exe")
            names = [row[0] for row in self._win_scan(Path(td))]
        self.assertIn("NativeApp", names)
        self.assertIn("SecondUserTool", names)
        self.assertNotIn("ExportedLinuxApp", names)

    def test_launcher_daemon_avoids_login_profile_replay(self):
        with tempfile.TemporaryDirectory(prefix="mios-broker-") as td:
            base = Path(td)
            systemctl = base / "systemctl"
            systemctl.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            systemctl.chmod(0o755)
            (base / "profile").write_text("echo REPLAYED\n", encoding="utf-8")
            broker = subprocess.Popen(
                [MIOSD, "mios-launcher-daemon"],
                env={**os.environ, "PATH": f"{td}:{os.environ['PATH']}", "BASH_ENV": str(base / "profile"),
                     "MIOS_LAUNCHER_SOCK": str(base / "sock"), "MIOS_LAUNCHER_LOG_DIR": str(base / "log"),
                     "MIOS_LAUNCHER_GROUP": grp.getgrgid(os.getgid()).gr_name,
                     "XDG_RUNTIME_DIR": td},
                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True,
            )
            try:
                # It says that it listens, or ends.
                said = broker.stderr.readline()
                if broker.poll() == 127 or "needs miosd" in said:
                    self.skipTest(said.strip())
                self.assertIn("listening on", said)
                with socket.socket(socket.AF_UNIX) as client:
                    client.settimeout(30)
                    client.connect(str(base / "sock"))
                    client.sendall(b"CAPTURE: shopt -q login_shell && echo login || echo plain; echo env=${BASH_ENV-}\n")
                    answer = b"".join(iter(lambda: client.recv(4096), b"")).decode()
            finally:
                broker.kill()
                broker.wait()
                broker.stderr.close()
        self.assertEqual(answer, "plain\nenv=\n")

    def test_verbs_launch_timeout_and_json_receipt_parsing(self):
        tools = VERBS.Tools()
        self.assertGreaterEqual(tools.valves.DISPATCH_TIMEOUT_S, 60.0)
        receipt = {
            "target": "steam://rungameid/284160",
            "launched": True,
            "fired": True,
            "verdict": {"launched": True, "title": "BeamNG.drive", "pid": 4242},
        }
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(json.dumps(receipt))) as m_send:
            out_launch = json.loads(asyncio.run(tools.launch_app("beamng")))
            out_open = json.loads(asyncio.run(tools.open_app("beamng")))
        self.assertEqual(m_send.call_args_list[0][0][:2], ("open_app", {"name": "beamng"}))
        self.assertEqual(m_send.call_args_list[1][0][:2],
                         ("open_app", {"name": "beamng", "position": "default", "monitor": 0}))
        self.assertTrue(out_launch["success"])
        self.assertEqual(out_launch["target"], "steam://rungameid/284160")
        self.assertEqual(out_launch["verdict"]["title"], "BeamNG.drive")
        self.assertTrue(out_open["success"])
        self.assertEqual(out_open["target"], "steam://rungameid/284160")

    def test_verbs_dispatched_unconfirmed_does_not_fail_or_trigger_retry(self):
        tools = VERBS.Tools()
        receipt = {
            "target": "steam://rungameid/284160",
            "fired": True,
            "launched": False,
            "dispatched": True,
            "confirmed": False,
            "status": "dispatched_unconfirmed",
        }
        with mock.patch.object(
            VERBS,
            "_dispatch_verb",
            return_value=_reply(json.dumps(receipt), success=False, exit_code=69,
                                stderr="Mios-launch: Windows launch outcome is not confirmed"),
        ):
            out = json.loads(asyncio.run(tools.launch_app("beamng")))
        self.assertTrue(out["success"])
        self.assertTrue(out["dispatched"])
        self.assertFalse(out["confirmed"])
        self.assertEqual(out["status"], "dispatched_unconfirmed")
        self.assertIn("Do NOT call launch_app", out["note"])

        # Negative control: not_dispatched stays fail-closed
        fail_receipt = {
            "target": "missing-app",
            "fired": False,
            "launched": False,
            "dispatched": False,
            "confirmed": False,
            "status": "not_dispatched",
        }
        with mock.patch.object(
            VERBS,
            "_dispatch_verb",
            return_value=_reply(json.dumps(fail_receipt), success=False, exit_code=69),
        ):
            out_fail = json.loads(asyncio.run(tools.launch_app("missing-app")))
        self.assertFalse(out_fail["success"])
        self.assertFalse(out_fail["dispatched"])

    def test_oscontrol_client_request_launch_preserves_unconfirmed_dispatch(self):
        client = _load_mod("usr/lib/mios/mios_oscontrol_client.py", "mios_oscontrol_client_testmod")
        unconfirmed = {"fired": True, "launched": False, "target": "steam://rungameid/284160"}
        with mock.patch.object(client, "_request_json", return_value=unconfirmed):
            res = client.request_launch("http://127.0.0.1:8950/launch", {"app": "steam://rungameid/284160"})
        self.assertTrue(res["dispatched"])
        self.assertFalse(res["confirmed"])
        self.assertEqual(res["status"], "dispatched_unconfirmed")

        # Contradictory verdict still rejected
        with mock.patch.object(client, "_request_json", return_value={"fired": False, "launched": True}):
            with self.assertRaises(ValueError):
                client.request_launch("http://127.0.0.1:8950/launch", {"app": "demo"})

    def test_mios_windows_syntax_and_mnt_path_conversion(self):
        script = REPO / "usr/libexec/mios/mios-windows"
        src = script.read_text(encoding="utf-8")
        self.assertIn("/mnt/[a-zA-Z]/*", src)
        self.assertIn("wslpath -w", src)
        self.assertIn("request_launch", src)
        if os.name != "nt":
            r = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)

    def test_owui_system_prompt_is_concise_and_date_first(self):
        prompt = (REPO / "usr/share/mios/open-webui/system-prompts/mios-agent.md").read_text(encoding="utf-8")
        self.assertIn("MiOS-managed", prompt)
        self.assertIn("{{CURRENT_DATE}}", prompt[:250])
        self.assertLess(len(prompt), 3000)
        self.assertNotIn("skill_view", prompt)
        self.assertNotIn("delegate_task", prompt)
        self.assertIn("PID", VERBS.Tools.list_windows.__doc__)
        self.assertIn("resolution", VERBS.Tools.screen_layout.__doc__.lower())
        self.assertIn("Windows", VERBS.Tools.system_status.__doc__)

    def test_mios_apps_multi_term_filter_and_truncation(self):
        tools = VERBS.Tools()
        inventory = "\n".join([
            "== windows-app ==",
            "  alpha    Alpha Tool",
            "  beta     Beta Browser",
            "  gamma    Gamma Studio",
        ])
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(inventory)):
            out = json.loads(asyncio.run(tools.mios_apps(filter="alpha,beta")))
        self.assertTrue(out["success"])
        self.assertIn("Alpha Tool", out["output"])
        self.assertIn("Beta Browser", out["output"])
        self.assertNotIn("Gamma Studio", out["output"])

        big = "\n".join(f"  app{i}    Sample App {i}" for i in range(500))
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(big)):
            out_big = json.loads(asyncio.run(tools.mios_apps(filter="")))
        self.assertTrue(out_big["truncated"])
        self.assertLessEqual(len(out_big["output"]), 3500)

    def test_mios_open_url_preserves_http_urls_and_handles_dispatched_receipt(self):
        script = REPO / "usr/libexec/mios/mios-open-url"
        src = script.read_text(encoding="utf-8")
        self.assertIn("_to_windows_url", src)
        self.assertIn("http://*|https://*", src)
        if os.name != "nt":
            r = subprocess.run(["bash", "-n", str(script)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            r2 = subprocess.run(
                ["bash", "-c", f'eval "$(sed -n "/^_to_windows_url()/,/^}}/p" "{script}")"; _to_windows_url "https://example.com/a?b=1"'],
                capture_output=True, text=True,
            )
            self.assertEqual(r2.returncode, 0, r2.stderr)
            self.assertEqual(r2.stdout.strip(), "https://example.com/a?b=1")

        tools = VERBS.Tools()
        receipt = {
            "success": False,
            "target": "mios-portal",
            "url": "https://example.com",
            "summary": "navigation-unverified",
            "launch_rc": 0,
            "navigation_verified": False,
        }
        with mock.patch.object(VERBS, "_dispatch_verb",
                               return_value=_reply(json.dumps(receipt), success=False, exit_code=3)):
            out = json.loads(asyncio.run(tools.open_url("https://example.com")))
        self.assertTrue(out["success"])
        self.assertTrue(out["dispatched"])
        self.assertFalse(out["navigation_verified"])

    def test_web_search_adds_grounding_rule_and_mios_apps_derives_searxng_port(self):
        tools = VERBS.Tools()
        sample = {"success": True, "query": "test", "count": 1, "results": [{"title": "Demo", "url": "https://example.com", "content": "hi"}]}
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(json.dumps(sample))):
            out = json.loads(asyncio.run(tools.web_search("test")))
        self.assertIn("grounding_rule", out)
        self.assertIn("results[]", out["grounding_rule"])

        if os.name != "nt":
            script = REPO / "usr/libexec/mios/mios-apps"
            r = subprocess.run(
                ["bash", str(script), "--json", "--category", "service-url"],
                env={**os.environ, "MIOS_URLS_SEARXNG": "", "MIOS_PORTS_SEARXNG": "8800"},
                capture_output=True, text=True, timeout=15,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertNotIn("MIOS_URLS_SEARXNG is unresolved", r.stderr)
            rows = [json.loads(line) for line in r.stdout.splitlines() if line.strip()]
            self.assertTrue(any(row.get("name") == "searxng" and "8800" in row.get("launch", "") for row in rows))

        prompt = (REPO / "usr/share/mios/open-webui/system-prompts/mios-agent.md").read_text(encoding="utf-8")
        self.assertIn("run_command", prompt)
        self.assertIn("verbatim", prompt.lower())
        self.assertIn("fetch_page", prompt)
        self.assertIn("knowledge_search", prompt)

    def test_fetch_page_extract_and_crawl4ai_fallback_and_zero_hardcoded_ports(self):
        tools = VERBS.Tools()
        # Invalid URL rejected cleanly
        bad = json.loads(asyncio.run(tools.fetch_page("not-a-url")))
        self.assertFalse(bad["success"])

        # Fast-path web_extract succeeds
        rich = {"success": True, "title": "Demo Page", "published_date": "2026-11-20",
                "article_text": "Detailed verified article content " * 20}
        with mock.patch.object(VERBS, "_dispatch_verb", return_value=_reply(json.dumps(rich))) as m_send:
            out = json.loads(asyncio.run(tools.fetch_page("https://news.example/article")))
        self.assertTrue(out["success"])
        self.assertEqual(out["engine"], "text")
        self.assertEqual(out["title"], "Demo Page")
        self.assertEqual(m_send.call_count, 1)
        self.assertEqual(m_send.call_args[0][:2],
                         ("fetch_page", {"url": "https://news.example/article", "format": "text"}))

        # Thin extract cascades to Crawl4AI (mios-crawl) and strips navbar markdown chrome
        thin = {"success": True, "title": "", "content": "loading..."}
        nav_chrome = "\n".join([
            "* [Login](https://spa.example/login)",
            "* [English](https://spa.example/en)",
            "* [Español](https://spa.example/es)",
            "Store",
            "Community",
            "Full rendered article body with release v0.35 details. " * 15,
        ])
        crawled = {"success": True, "engine": "chrome-cdp", "title": "JS Rendered",
                   "markdown": nav_chrome}
        with mock.patch.object(
            VERBS, "_dispatch_verb",
            side_effect=[_reply(json.dumps(thin)), _reply(json.dumps(crawled))],
        ) as m_send2:
            out2 = json.loads(asyncio.run(tools.fetch_page("https://spa.example/page")))
        self.assertTrue(out2["success"])
        self.assertEqual(out2["engine"], "chrome-cdp")
        self.assertEqual(out2["title"], "JS Rendered")
        self.assertNotIn("Login", out2["content"])
        self.assertIn("v0.35", out2["content"])
        self.assertEqual(m_send2.call_count, 2)

        # Neither engine has a container port of its own: only the configured one is asked
        asked = []

        def firecrawl(method, path, body):
            asked.append((method, path, body["url"]))
            return {"success": True, "data": {"markdown": "configured engine", "metadata": {}}}

        with _json_server(firecrawl) as base:
            done = _run_tool("mios-firecrawl", "https://spa.example/page",
                             env={"MIOS_FIRECRAWL_URL": "", "MIOS_PORTS_FIRECRAWL": base.rsplit(":", 1)[1]})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(json.loads(done.stdout)["markdown"], "configured engine")
        self.assertEqual(asked, [("POST", "/v1/scrape", "https://spa.example/page")])
        with _json_server(firecrawl) as base, tempfile.TemporaryDirectory() as td:
            for tool, does in (("mios-crawl", """echo '{"success": true, "markdown": "crawled"}'"""),
                               ("mios-web-extract", "exit 1")):
                (Path(td) / tool).write_text(f"#!/bin/sh\n{does}\n", encoding="utf-8")
                (Path(td) / tool).chmod(0o755)
            done = _run_tool("mios-firecrawl", "https://spa.example/page",
                             env={"MIOS_FIRECRAWL_URL": "http://127.0.0.1:1", "MIOS_CRAWL_SERVICE_URL": "",
                                  "MIOS_PORTS_CRAWL4AI": base.rsplit(":", 1)[1],
                                  "PATH": f"{td}:{os.environ['PATH']}"})
        self.assertEqual(done.returncode, 0, done.stdout)
        self.assertEqual(json.loads(done.stdout)["markdown"], "crawled")
        wr_src = (REPO / "usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py").read_text(encoding="utf-8")
        self.assertNotIn("_is_port_open(3002)", wr_src)
        self.assertNotIn("_is_port_open(11235)", wr_src)

        # Bash syntax check on modified shell utilities
        if os.name != "nt":
            for rel in ("usr/libexec/mios/mios-winget", "usr/libexec/mios/mios-doctor"):
                r = subprocess.run(["bash", "-n", str(REPO / rel)], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, f"{rel}: {r.stderr}")


def _start_fake_oscontrol_server():
    recorded = []

    class _Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path == "/health":
                body = json.dumps({"ok": True}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)
            elif self.path == "/windows":
                wins = recorded[-1].get("windows", []) if recorded else []
                body = json.dumps({
                    "ok": True,
                    "windows": wins,
                    "execution_target": {
                        "id": "win-test",
                        "platform": "windows",
                        "session_id": "s1",
                        "backend": "oscontrol",
                    },
                }).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)
            else:
                self.send_response(404)
                self.end_headers()

        def do_POST(self):
            if self.path == "/launch":
                length = int(self.headers.get("Content-Length", "0"))
                payload = json.loads(self.rfile.read(length).decode("utf-8") or "{}")
                recorded.append({"payload": payload, "windows": [{"hwnd": 9001, "title": "Launched"}]})
                body = json.dumps({
                    "ok": True,
                    "fired": True,
                    "launched": True,
                    "target": payload.get("app", ""),
                    "execution_target": {
                        "id": "win-test",
                        "platform": "windows",
                        "session_id": "s1",
                        "backend": "oscontrol",
                    },
                }).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)
            else:
                self.send_response(404)
                self.end_headers()

        def log_message(self, *_args):
            pass

    srv = HTTPServer(("127.0.0.1", 0), _Handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, recorded


class WindowsUriLaunchTests(unittest.TestCase):
    """F1: Global protocol URI handling, unwrapping, and Store AUMID control in mios-windows."""

    def setUp(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        self.srv, self.recorded = _start_fake_oscontrol_server()
        self.port = self.srv.server_address[1]
        self.tmp = tempfile.TemporaryDirectory(prefix="mios-win-uri-")
        self.base = Path(self.tmp.name)
        self.pwsh = self.base / "fake-pwsh"
        self.pwsh.write_text(
            "#!/bin/sh\n"
            "if [ -n \"${FAKE_STARTAPPS_OUT:-}\" ]; then printf '%s\\n' \"$FAKE_STARTAPPS_OUT\"; fi\n",
            encoding="utf-8",
        )
        self.pwsh.chmod(0o755)
        http_toml = self.base / "oscontrol-http.toml"
        http_toml.write_text('[os_control]\nexecutor_transport = "http"\n', encoding="utf-8")
        self.env = {
            **os.environ,
            "MIOS_VENDOR_TOML": str(http_toml),
            "MIOS_HOST_TOML": str(self.base / "absent-host.toml"),
            "MIOS_USER_TOML": str(self.base / "absent-user.toml"),
            "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{self.port}",
            "MIOS_WINDOWS_PWSH": str(self.pwsh),
            "MIOS_WIN_NATIVE_CACHE": str(self.base / "absent-native.cache"),
        }

    def tearDown(self):
        self.srv.shutdown()
        self.srv.server_close()
        self.tmp.cleanup()

    def _run_win(self, *args, extra_env=None):
        env = {**self.env, **(extra_env or {})}
        return subprocess.run(
            ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", *args],
            env=env, capture_output=True, text=True, timeout=90,
        )

    def test_startapps_resolve_protocol_uri_and_store_aumid_control(self):
        r1 = self._run_win("Alpha Synthetic App", extra_env={"FAKE_STARTAPPS_OUT": "proto://launch/99"})
        self.assertEqual(r1.returncode, 0, r1.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "proto://launch/99")

        r2 = self._run_win("Vendor Sample App", extra_env={"FAKE_STARTAPPS_OUT": "shell:appsFolder\\Vendor.Sample_abc123!App"})
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "shell:appsFolder\\Vendor.Sample_abc123!App")

    def test_direct_scheme_uris_and_polluted_unwrapping(self):
        r1 = self._run_win("scheme:open-panel")
        self.assertEqual(r1.returncode, 0, r1.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "scheme:open-panel")
        self.assertEqual(self.recorded[-1]["payload"]["verify"], "")

        r2 = self._run_win("shell:appsFolder\\proto://launch/99")
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "proto://launch/99")

        r3 = self._run_win("shell:AppsFolder\\scheme:open-panel")
        self.assertEqual(r3.returncode, 0, r3.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "scheme:open-panel")

        r4 = self._run_win("shell:AppsFolder\\Vendor.Sample_abc123!App")
        self.assertEqual(r4.returncode, 0, r4.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "shell:AppsFolder\\Vendor.Sample_abc123!App")

    def test_win_cache_resolve_preserves_drive_path_without_appsfolder(self):
        cache = self.base / "windows-native.cache"
        cache.write_text("Demo Tool|C:\\Tools\\demo.exe|windows-gui\n", encoding="utf-8")
        r = self._run_win("Demo Tool", extra_env={"MIOS_WIN_NATIVE_CACHE": str(cache)})
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "C:\\Tools\\demo.exe")

    def test_startapps_resolve_single_backslash_and_uppercase_appsfolder_hint(self):
        cap_file = self.base / "pwsh_cmd.txt"
        cap_pwsh = self.base / "cap-pwsh"
        cap_pwsh.write_text(
            "#!/bin/sh\n"
            f"printf '%s' \"$*\" > '{cap_file}'\n"
            "printf '%s\\n' 'shell:appsFolder\\Vendor.Pkg_hash!App'\n",
            encoding="utf-8",
        )
        cap_pwsh.chmod(0o755)
        r1 = self._run_win("Vendor Sample App", extra_env={"MIOS_WINDOWS_PWSH": str(cap_pwsh)})
        self.assertEqual(r1.returncode, 0, r1.stderr)
        ps_cmd = cap_file.read_text(encoding="utf-8")
        self.assertIn("'shell:appsFolder\\' + $aid", ps_cmd)
        self.assertNotIn("'shell:appsFolder\\\\'", ps_cmd)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "shell:appsFolder\\Vendor.Pkg_hash!App")

        r2 = self._run_win("SHELL:APPSFOLDER\\Vendor.Pkg_hash!App")
        self.assertEqual(r2.returncode, 0, r2.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "SHELL:APPSFOLDER\\Vendor.Pkg_hash!App")
        self.assertEqual(self.recorded[-1]["payload"]["verify"], "Pkg")

        # _build_uri_center_ps escapes single quotes in hint and Start-Process args
        src = (REPO / "usr/libexec/mios/mios-windows").read_text(encoding="utf-8")
        fn_block = "_build_uri_center_ps()" + src.split("_build_uri_center_ps()", 1)[1].split("PSEOF\n        }", 1)[0] + "PSEOF\n        }"
        r_ps = subprocess.run(
            ["bash", "-c", f"{fn_block}\n_build_uri_center_ps \"Start-Process 'proto://a''b'\" \"Tool's Window\""],
            capture_output=True, text=True, timeout=5,
        )
        self.assertEqual(r_ps.returncode, 0, r_ps.stderr)
        self.assertIn("$hint = 'Tool''s Window'", r_ps.stdout)

    def test_forward_slash_appsfolder_verify_hint(self):
        for target in ("shell:appsFolder/SingleName_hash!App", "SHELL:APPSFOLDER/SingleName_hash!App"):
            with self.subTest(target=target):
                r = self._run_win(target)
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(self.recorded[-1]["payload"]["app"], target)
                self.assertEqual(self.recorded[-1]["payload"]["verify"], "SingleName")

    def test_protocol_uri_vs_colon_titles_and_windows_prefix_paths(self):
        # Two-sided _is_protocol_uri verification across mios-launch, mios-windows, and mios-apps
        for rel in ("usr/libexec/mios/mios-launch", "usr/libexec/mios/mios-windows", "usr/libexec/mios/mios-apps"):
            script = REPO / rel
            src = script.read_text(encoding="utf-8")
            fn_block = "_is_protocol_uri()" + src.split("_is_protocol_uri()", 1)[1].split("\n}", 1)[0] + "\n}"
            probe_py = "\n".join([
                'for s in "proto://a/b" "scheme:action" "scheme+v2:open" "App: Subtitle" "windows C:\\\\Apps\\\\tool.exe" "C:\\\\Apps\\\\tool.exe"; do',
                '  if _is_protocol_uri "$s"; then echo "URI:$s"; else echo "NON:$s"; fi',
                'done',
            ])
            r = subprocess.run(
                ["bash", "-c", f"{fn_block}\n{probe_py}"],
                capture_output=True, text=True, timeout=5,
            )
            self.assertEqual(r.returncode, 0, f"{rel}: {r.stderr}")
            self.assertEqual(
                r.stdout.splitlines(),
                [
                    "URI:proto://a/b",
                    "URI:scheme:action",
                    "URI:scheme+v2:open",
                    "NON:App: Subtitle",
                    "NON:windows C:\\Apps\\tool.exe",
                    "NON:C:\\Apps\\tool.exe",
                ],
                f"{rel}: unexpected _is_protocol_uri classification",
            )

        # mios-windows: positive URIs vs negative colon-containing title & drive path
        for uri in ("proto://a/b", "scheme:action", "scheme+v2:open"):
            r_uri = self._run_win(uri)
            self.assertEqual(r_uri.returncode, 0, r_uri.stderr)
            self.assertEqual(self.recorded[-1]["payload"]["app"], uri)
            self.assertEqual(self.recorded[-1]["payload"]["verify"], "")

        cache = self.base / "windows-native.cache"
        cache.write_text("App: Subtitle|C:\\Apps\\Subtitle.exe|windows-gui\n", encoding="utf-8")
        r_colon_win = self._run_win("App: Subtitle", extra_env={"MIOS_WIN_NATIVE_CACHE": str(cache)})
        self.assertEqual(r_colon_win.returncode, 0, r_colon_win.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "C:\\Apps\\Subtitle.exe")
        self.assertEqual(self.recorded[-1]["payload"]["verify"], "App: Subtitle")

        r_drive_win = self._run_win("C:\\Apps\\tool.exe")
        self.assertEqual(r_drive_win.returncode, 0, r_drive_win.stderr)
        self.assertEqual(self.recorded[-1]["payload"]["app"], "C:\\Apps\\tool.exe")
        self.assertEqual(self.recorded[-1]["payload"]["verify"], "tool")

        # mios-launch end-to-end with worktree mios-windows on PATH
        if os.path.exists("/mnt/c/Windows/System32/cmd.exe"):
            launch_env = {
                **self.env,
                "PATH": f"{REPO / 'usr/libexec/mios'}:{self.env['PATH']}",
                "MIOS_LAUNCH_NO_PREFLIGHT": "1",
                "MIOS_WIN_NATIVE_CACHE": str(cache),
            }
            for uri in ("proto://a/b", "scheme:action", "scheme+v2:open"):
                r_luri = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-launch"), uri],
                    env=launch_env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_luri.returncode, 0, r_luri.stderr)
                self.assertEqual(self.recorded[-1]["payload"]["app"], uri)
                self.assertEqual(self.recorded[-1]["payload"]["verify"], "")

            r_win_prefix = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "windows C:\\Apps\\tool.exe"],
                env=launch_env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_win_prefix.returncode, 0, r_win_prefix.stderr)
            self.assertEqual(self.recorded[-1]["payload"]["app"], "C:\\Apps\\tool.exe")
            self.assertEqual(self.recorded[-1]["payload"]["verify"], "tool")

            r_lcolon = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "App: Subtitle"],
                env=launch_env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_lcolon.returncode, 0, r_lcolon.stderr)
            self.assertEqual(self.recorded[-1]["payload"]["app"], "C:\\Apps\\Subtitle.exe")
            self.assertEqual(self.recorded[-1]["payload"]["verify"], "App: Subtitle")


class LauncherBoundaryMatchingTests(unittest.TestCase):
    """F15: Mid-word substring rejection across mios-find, mios-windows, and mios-launch."""

    def test_mios_find_rejects_mid_word_substring_accepts_token_start(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-find-f15-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            inv_only_retool = json.dumps({
                "category": "linux-rpm-gui", "name": "sample-retool", "description": "System Retool", "launch": "BAD"
            })
            inv = "\n".join([
                inv_only_retool,
                json.dumps({"category": "linux-flatpak", "name": "alpha-toolkit", "description": "Alpha Toolkit", "launch": "GOOD"}),
            ])
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv_only_retool}\nEOF\n", encoding="utf-8")
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)

            toml_p = base / "vendor.toml"
            toml_p.write_text("[mios-find.aliases]\n", encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }
            # Negative: genuine mid-word substring "tool" must NOT match "sample-retool" alone
            r_neg = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "tool"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_neg.returncode, 1)

            # Positive: with "alpha-toolkit" present, "tool" matches at token start, not "sample-retool"
            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv}\nEOF\n", encoding="utf-8")
            r_pos = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "tool"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_pos.returncode, 0, r_pos.stderr)
            self.assertEqual(r_pos.stdout.strip(), "GOOD")

    def test_mios_windows_cache_rejects_mid_word_substring(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        srv, recorded = _start_fake_oscontrol_server()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-win-f15-") as td:
                cache = Path(td) / "windows-native.cache"
                cache.write_text(
                    "Sample Retool|C:\\Tools\\retool.exe|windows-gui\n",
                    encoding="utf-8",
                )
                bindir = Path(td) / "bin"
                bindir.mkdir()
                fake_find = bindir / "mios-find"
                fake_find.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
                fake_find.chmod(0o755)
                http_toml = Path(td) / "oscontrol-http.toml"
                http_toml.write_text('[os_control]\nexecutor_transport = "http"\n', encoding="utf-8")
                env = {
                    **os.environ,
                    "PATH": f"{bindir}:{os.environ['PATH']}",
                    "MIOS_VENDOR_TOML": str(http_toml),
                    "MIOS_HOST_TOML": str(Path(td) / "absent-host.toml"),
                    "MIOS_USER_TOML": str(Path(td) / "absent-user.toml"),
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{srv.server_address[1]}",
                    "MIOS_WIN_NATIVE_CACHE": str(cache),
                    "MIOS_WINDOWS_PWSH": str(Path(td) / "no-pwsh"),
                }
                r_neg = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "tool"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_neg.returncode, 1)
                self.assertEqual(len(recorded), 0)

                cache.write_text(
                    "Sample Retool|C:\\Tools\\retool.exe|windows-gui\n"
                    "Alpha Toolkit|C:\\Tools\\alpha.exe|windows-gui\n",
                    encoding="utf-8",
                )
                r_pos = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "tool"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_pos.returncode, 0, r_pos.stderr)
                self.assertEqual(recorded[-1]["payload"]["app"], "C:\\Tools\\alpha.exe")
        finally:
            srv.shutdown()
            srv.server_close()

    def test_mios_launch_desc_chain_rejects_mid_word_substring(self):
        src = (REPO / "usr/libexec/mios/mios-launch").read_text(encoding="utf-8")
        marker = '_DESC_CHAIN="$(python3 - "$(cd "$(dirname "$0")" && pwd)/../../lib/mios" "$NAME" "$_ORIG_NAME" <<\'PYEOF\' 2>/dev/null\n'
        self.assertIn(marker, src)
        code = src.split(marker, 1)[1].split("\nPYEOF", 1)[0]
        with tempfile.TemporaryDirectory(prefix="mios-launch-desc-") as td:
            bindir = Path(td) / "bin"
            bindir.mkdir()
            inv_only_retool = json.dumps({
                "category": "linux-rpm-gui", "name": "sample-retool", "description": "System Retool", "launch": "BAD"
            })
            inv = "\n".join([
                inv_only_retool,
                json.dumps({"category": "linux-flatpak", "name": "alpha-toolkit", "description": "Alpha Toolkit", "launch": "GOOD"}),
            ])
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv_only_retool}\nEOF\n", encoding="utf-8")
            fake_apps.chmod(0o755)
            toml_p = Path(td) / "vendor.toml"
            toml_p.write_text("[os_control]\n", encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(Path(td) / "absent.toml"),
                "MIOS_USER_TOML": str(Path(td) / "absent2.toml"),
            }
            r_neg = subprocess.run(
                [sys.executable, "-c", code, _MIOS_LIB_DIR, "tool", "tool"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_neg.returncode, 0, r_neg.stderr)
            self.assertEqual(r_neg.stdout.strip(), "")

            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv}\nEOF\n", encoding="utf-8")
            r_pos = subprocess.run(
                [sys.executable, "-c", code, _MIOS_LIB_DIR, "tool", "tool"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_pos.returncode, 0, r_pos.stderr)
            self.assertEqual(r_pos.stdout.strip(), "GOOD")

    def test_mios_find_fuzzy_rejects_shim_subtokens_and_description_prose(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-find-fuzzy-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            inv = "\n".join([
                json.dumps({"category": "mios-shim", "name": "mios-text-edit", "description": "AI-hint: robust text primitive", "launch": "mios-text-edit"}),
                json.dumps({"category": "mios-shim", "name": "mios-as-operator", "description": "AI-hint: operator privilege helper", "launch": "mios-as-operator"}),
                json.dumps({"category": "linux-flatpak", "name": "alpha-tool", "description": "Sample prose editing utility", "launch": "GOOD_ALPHA"}),
            ])
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv}\nEOF\n", encoding="utf-8")
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)
            toml_p = base / "vendor.toml"
            toml_p.write_text("[mios-find.aliases]\n", encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }
            for absent_q in ("qedit", "operatr", "operat", "proes"):
                r = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-find"), absent_q],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r.returncode, 1, f"query {absent_q!r} unexpectedly matched: {r.stdout}")

            r_exact_shim = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "operator"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_exact_shim.returncode, 0, r_exact_shim.stderr)
            self.assertEqual(r_exact_shim.stdout.strip(), "mios-as-operator")

            r_typo = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "alpa tool"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_typo.returncode, 0, r_typo.stderr)
            self.assertEqual(r_typo.stdout.strip(), "GOOD_ALPHA")

    def test_mios_launch_preserves_exe_on_drive_and_mnt_paths_and_strips_bare_exe(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-launch-exe-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            cap = base / "win_args.json"
            fake_win = bindir / "mios-windows"
            fake_win.write_text(
                f"#!/usr/bin/env python3\nimport json, sys\nopen({str(cap)!r}, 'w').write(json.dumps(sys.argv[1:]))\n",
                encoding="utf-8",
            )
            fake_win.chmod(0o755)
            toml_p = base / "vendor.toml"
            toml_p.write_text("[os_control]\n", encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_LAUNCH_NO_PREFLIGHT": "1",
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
                "LC_ALL": "C",
            }
            for raw_arg, expected_arg in (
                ("C:\\Apps\\tool.exe", "C:\\Apps\\tool.exe"),
                ("D:/Apps/tool.exe", "D:/Apps/tool.exe"),
                ("/mnt/d/Apps/tool.exe", "/mnt/d/Apps/tool.exe"),
                ("tool.exe", "tool"),
            ):
                r = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-launch"), raw_arg],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(json.loads(cap.read_text(encoding="utf-8")), ["launch", expected_arg])

            # Verify _norm_dashes normalizes UTF-8 non-breaking hyphen even under LC_ALL=C
            r_dash = subprocess.run(
                ["bash", "-c", "LC_ALL=C; source <(sed -n '/^_norm_dashes()/,/^}/p' " + repr(str(REPO / "usr/libexec/mios/mios-launch")) + "); _norm_dashes 'dark\u2011theme'"],
                capture_output=True, text=True, timeout=5,
            )
            self.assertEqual(r_dash.returncode, 0, r_dash.stderr)
            self.assertEqual(r_dash.stdout, "dark-theme")


class UnicodeHyphenAndAliasTests(unittest.TestCase):
    """F16: Unicode dash normalization and installed-app verification for aliases."""

    def test_unicode_hyphen_and_uninstalled_alias_fallback(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-f16-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            appdir = base / "xdg/applications"
            appdir.mkdir(parents=True)
            real_tool = bindir / "installed-tool-bin"
            real_tool.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            real_tool.chmod(0o755)
            (appdir / "installed-tool.desktop").write_text(
                f"[Desktop Entry]\nName=Installed Tool\nExec={real_tool}\nCategories=TextEditor;\n",
                encoding="utf-8",
            )
            inv = "\n".join([
                json.dumps({"category": "linux-rpm-gui", "name": "sample-retool", "description": "Retool", "launch": "BAD"}),
                json.dumps({"category": "linux-rpm-gui", "name": "installed-tool", "description": "Text Editor", "launch": "GOOD"}),
            ])
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(f"#!/bin/sh\ncat <<'EOF'\n{inv}\nEOF\n", encoding="utf-8")
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)

            toml_p = base / "vendor.toml"
            toml_p.write_text(
                '[mios-find.aliases]\n'
                'editor = "absent-editor"\n'
                '[aliases]\n'
                'editor = "installed-tool"\n',
                encoding="utf-8",
            )
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "XDG_DATA_HOME": str(base / "xdg"),
                "XDG_DATA_DIRS": str(base / "empty-xdg"),
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }
            # Unicode non-breaking hyphen \u2011 and en-dash \u2013 resolve cleanly without picking absent-editor or sample-retool
            r1 = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "dark\u2011theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r1.returncode, 0, r1.stderr)
            self.assertEqual(r1.stdout.strip(), "GOOD")

            # When neither alias target is installed, mios-find must fail honestly (exit 1) and never run sample-retool
            toml_p.write_text('[mios-find.aliases]\neditor = "absent-editor"\n', encoding="utf-8")
            (appdir / "installed-tool.desktop").unlink()
            fake_apps.write_text(
                f"#!/bin/sh\nprintf '%s\\n' '{json.dumps({'category': 'linux-rpm-gui', 'name': 'sample-retool', 'description': 'Retool', 'launch': 'BAD'})}'\n",
                encoding="utf-8",
            )
            r2 = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "dark\u2013theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r2.returncode, 1)

    def test_mios_find_alias_matches_multiword_inventory_and_calls_apps_once(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-f16-inv-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            count_file = base / "apps_count"
            inv = "\n".join([
                json.dumps({"category": "linux-rpm-gui", "name": "sample-retool", "description": "Retool", "launch": "BAD"}),
                json.dumps({"category": "windows-gui", "name": "Sample Alpha Insiders", "description": "Windows app", "launch": "GOOD_ALPHA"}),
                json.dumps({"category": "linux-rpm-gui", "name": "sample-fm", "description": "File Manager", "launch": "GOOD_FM"}),
            ])
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(
                f"#!/bin/sh\necho x >> '{count_file}'\ncat <<'EOF'\n{inv}\nEOF\n",
                encoding="utf-8",
            )
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)

            appdir = base / "xdg/applications"
            appdir.mkdir(parents=True)
            real_fm = bindir / "sample-fm-bin"
            real_fm.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            real_fm.chmod(0o755)
            (appdir / "sample-fm.desktop").write_text(
                f"[Desktop Entry]\nName=Sample FM\nExec={real_fm}\nCategories=System;FileManager;\n",
                encoding="utf-8",
            )

            toml_p = base / "vendor.toml"
            toml_p.write_text('[aliases]\neditor = "alpha"\n', encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:/usr/bin:/bin",
                "XDG_DATA_HOME": str(base / "xdg"),
                "XDG_DATA_DIRS": str(base / "empty-xdg"),
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }
            r = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "dark\u2011theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout.strip(), "GOOD_ALPHA")
            calls = len(count_file.read_text(encoding="utf-8").splitlines())
            self.assertEqual(calls, 1, f"expected 1 mios-apps --json call, got {calls}")

            r_files = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "files"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_files.returncode, 0, r_files.stderr)
            self.assertEqual(r_files.stdout.strip(), "GOOD_FM")

    def test_mios_find_json_error_envelope_on_no_match_and_inventory_error(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-f16-json-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            inv = json.dumps({
                "category": "linux-flatpak",
                "name": "sample-alpha",
                "description": "Alpha Tool",
                "launch": "GOOD_ALPHA",
            })
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text(
                f"#!/bin/sh\nif [ \"${{FAIL_APPS:-0}}\" = \"1\" ]; then echo 'inv fail' >&2; exit 1; fi\nprintf '%s\\n' '{inv}'\n",
                encoding="utf-8",
            )
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)

            toml_p = base / "vendor.toml"
            toml_p.write_text("[mios-find.aliases]\n", encoding="utf-8")
            env = {
                **os.environ,
                "PATH": f"{bindir}:/usr/bin:/bin",
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }

            before_err_files = set(Path("/tmp").glob(".mios-find-err.*"))

            # Positive: --json returns structured ok=true envelope
            r_ok = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "--json", "sample-alpha"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
            p_ok = json.loads(r_ok.stdout)
            self.assertTrue(p_ok["ok"])
            self.assertEqual(p_ok["verb"], "mios_find")
            self.assertEqual(p_ok["exit_code"], 0)
            self.assertEqual(p_ok["resolved"]["launch"], "GOOD_ALPHA")

            # Negative (rc=1): --json returns structured no_match error envelope
            r_miss = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "--json", "absent-target"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_miss.returncode, 1, r_miss.stderr)
            p_miss = json.loads(r_miss.stdout)
            self.assertFalse(p_miss["ok"])
            self.assertEqual(p_miss["verb"], "mios_find")
            self.assertEqual(p_miss["query"], "absent-target")
            self.assertEqual(p_miss["exit_code"], 1)
            self.assertEqual(p_miss["error"], "no_match")
            self.assertIn("no match", p_miss.get("stderr_preview", ""))

            # Negative (rc=3): --json returns structured error envelope on inventory failure
            r_inv = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-find"), "--json", "sample-alpha"],
                env={**env, "FAIL_APPS": "1"}, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_inv.returncode, 3, r_inv.stderr)
            p_inv = json.loads(r_inv.stdout)
            self.assertFalse(p_inv["ok"])
            self.assertEqual(p_inv["verb"], "mios_find")
            self.assertEqual(p_inv["exit_code"], 3)
            self.assertEqual(p_inv["error"], "no_match")
            self.assertIn("returned no inventory", p_inv.get("stderr_preview", ""))

            after_err_files = set(Path("/tmp").glob(".mios-find-err.*"))
            self.assertEqual(after_err_files - before_err_files, set())

    def test_mios_launch_resolves_and_launches_xdg_desktop_alias_target(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-f16-xdg-launch-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            xdg_home = base / "xdg-home"
            xdg_dir = base / "xdg-dir"
            (xdg_home / "applications").mkdir(parents=True)
            (xdg_dir / "applications").mkdir(parents=True)

            real_bin = bindir / "sample-editor-bin"
            real_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            real_bin.chmod(0o755)
            desktop_home = xdg_home / "applications" / "sample-editor.desktop"
            desktop_home.write_text(
                f"[Desktop Entry]\nName=Sample Editor\nExec={real_bin}\nCategories=TextEditor;\n",
                encoding="utf-8",
            )
            # No system /usr/share/applications match, and absent from mios-apps; alias points to absent app
            fake_apps = bindir / "mios-apps"
            fake_apps.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_apps.chmod(0o755)
            fake_app_type = bindir / "mios-app-type"
            fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
            fake_app_type.chmod(0o755)
            fake_find = bindir / "mios-find"
            fake_find.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            fake_find.chmod(0o755)
            fake_everything = bindir / "mios-everything"
            fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_everything.chmod(0o755)
            fake_flatpak = bindir / "flatpak"
            fake_flatpak.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
            fake_flatpak.chmod(0o755)

            gui_calls = base / "gui_calls.log"
            fake_gui = bindir / "mios-gui"
            fake_gui.write_text(
                f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{gui_calls}'\nexit 0\n",
                encoding="utf-8",
            )
            fake_gui.chmod(0o755)

            toml_p = base / "vendor.toml"
            toml_p.write_text(
                '[os_control]\nexecutor_transport = "http"\n'
                '[mios-find.aliases]\neditor = "absent-alias-target"\n',
                encoding="utf-8",
            )
            env = {
                **os.environ,
                "PATH": f"{bindir}:{REPO / 'usr/libexec/mios'}:/usr/bin:/bin",
                "XDG_DATA_HOME": str(xdg_home),
                "XDG_DATA_DIRS": str(xdg_dir),
                "MIOS_LAUNCH_NO_PREFLIGHT": "1",
                "MIOS_PORTS_OSCONTROL": "1",
                "MIOS_GAMES_CACHE": str(base / "absent-games.cache"),
                "MIOS_WIN_NATIVE_CACHE": str(base / "absent-win.cache"),
                "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
                "MIOS_VENDOR_TOML": str(toml_p),
                "MIOS_HOST_TOML": str(base / "absent.toml"),
                "MIOS_USER_TOML": str(base / "absent2.toml"),
            }

            # Positive 1: XDG_DATA_HOME .desktop target resolved by _verified_alias_resolve is launched via mios-gui
            r_home = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "dark\u2011theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_home.returncode, 0, r_home.stderr)
            self.assertEqual(gui_calls.read_text(encoding="utf-8").splitlines(), ["sample-editor"])

            # Positive 2: XDG_DATA_DIRS .desktop target is also discovered and launched via mios-gui
            gui_calls.unlink()
            desktop_home.unlink()
            desktop_dir = xdg_dir / "applications" / "sample-dir-editor.desktop"
            desktop_dir.write_text(
                f"[Desktop Entry]\nName=Sample Dir Editor\nExec={real_bin}\nCategories=TextEditor;\n",
                encoding="utf-8",
            )
            r_dirs = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "dark\u2011theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_dirs.returncode, 0, r_dirs.stderr)
            self.assertEqual(gui_calls.read_text(encoding="utf-8").splitlines(), ["sample-dir-editor"])

            # Negative: when no XDG .desktop exists, mios-launch fails with rc=1 and never calls mios-gui
            gui_calls.unlink()
            desktop_dir.unlink()
            r_neg = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "dark\u2011theme editor"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_neg.returncode, 1, r_neg.stderr)
            self.assertFalse(gui_calls.exists())


class WindowsFindAndGuiDispatchTests(unittest.TestCase):
    """F17: mios-windows rejects non-Windows mios-find results; mios-gui handles mios-browser exit 3."""

    def test_mios_windows_refuses_non_windows_mios_find_result(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-f17-win-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            sentinel = base / "gui-called"
            fake_gui = bindir / "mios-gui"
            fake_gui.write_text(f"#!/bin/sh\ntouch '{sentinel}'\nexit 0\n", encoding="utf-8")
            fake_gui.chmod(0o755)
            fake_find = bindir / "mios-find"
            fake_find.write_text("#!/bin/sh\nprintf 'mios-gui sample-retool\\n'\n", encoding="utf-8")
            fake_find.chmod(0o755)
            env = {
                **os.environ,
                "PATH": f"{bindir}:{os.environ['PATH']}",
                "MIOS_WIN_NATIVE_CACHE": str(base / "absent.cache"),
                "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
            }
            r = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "missing-win-app"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r.returncode, 1)
            self.assertFalse(sentinel.exists(), "mios-windows must never exec Linux mios-gui")

    def test_mios_windows_accepts_windows_mios_find_result(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        srv, recorded = _start_fake_oscontrol_server()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-f17-win-pos-") as td:
                base = Path(td)
                bindir = base / "bin"
                bindir.mkdir()
                fake_find = bindir / "mios-find"
                fake_find.write_text("#!/bin/sh\nprintf 'mios-windows launch \"proto://launch/77\"\\n'\n", encoding="utf-8")
                fake_find.chmod(0o755)
                http_toml = base / "oscontrol-http.toml"
                http_toml.write_text('[os_control]\nexecutor_transport = "http"\n', encoding="utf-8")
                env = {
                    **os.environ,
                    "PATH": f"{bindir}:{os.environ['PATH']}",
                    "MIOS_VENDOR_TOML": str(http_toml),
                    "MIOS_HOST_TOML": str(base / "absent-host.toml"),
                    "MIOS_USER_TOML": str(base / "absent-user.toml"),
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{srv.server_address[1]}",
                    "MIOS_WIN_NATIVE_CACHE": str(base / "absent.cache"),
                    "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
                }
                r = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "sample-win-app"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(recorded[-1]["payload"]["app"], "proto://launch/77")
        finally:
            srv.shutdown()
            srv.server_close()

    def test_mios_gui_handles_desktop_browser_exit_3_and_propagates_other_failures(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        # Track /windows count so WIN_BEFORE has 1 window and subsequent /windows has 2 windows
        win_calls = {"n": 0}

        class _WinHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/health":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b'{"ok":true}')
                elif self.path == "/windows":
                    win_calls["n"] += 1
                    wins = [{"hwnd": 1, "title": "Old"}] if win_calls["n"] == 1 else [{"hwnd": 1, "title": "Old"}, {"hwnd": 2, "title": "New"}]
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"ok": True, "windows": wins}).encode())
                else:
                    self.send_response(404)
                    self.end_headers()

            def log_message(self, *_args):
                pass

        win_srv = HTTPServer(("127.0.0.1", 0), _WinHandler)
        t = threading.Thread(target=win_srv.serve_forever, daemon=True)
        t.start()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-f17-gui-") as td:
                base = Path(td)
                bindir = base / "bin"
                bindir.mkdir()
                xdg_home = base / "xdg"
                appdir = xdg_home / "applications"
                appdir.mkdir(parents=True)
                (appdir / "sample-app.desktop").write_text(
                    "[Desktop Entry]\nName=Sample App\nExec=/bin/true\n",
                    encoding="utf-8",
                )
                fake_flatpak = bindir / "flatpak"
                fake_flatpak.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                fake_flatpak.chmod(0o755)
                fake_browser = bindir / "mios-browser"
                fake_browser.write_text('#!/bin/sh\nexit "${FAKE_BROWSER_RC:-3}"\n', encoding="utf-8")
                fake_browser.chmod(0o755)
                env = {
                    **os.environ,
                    "PATH": f"{bindir}:{os.environ['PATH']}",
                    "XDG_DATA_HOME": str(xdg_home),
                    "XDG_DATA_DIRS": str(base / "empty-xdg"),
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{win_srv.server_address[1]}",
                    "MIOS_LAUNCH_CONFIRM_SECS": "2",
                    "FAKE_BROWSER_RC": "3",
                }
                r_ok = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-app"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
                self.assertIn("Opened sample-app (desktop)", r_ok.stderr)

                # Non-3 exit codes (e.g., 17) must still propagate as failure
                env["FAKE_BROWSER_RC"] = "17"
                r_fail = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-app"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_fail.returncode, 17)
                self.assertIn("launch call failed", r_fail.stderr)

                # pgrep liveness check must NOT self-match mios-gui when Exec matches APP
                (appdir / "sameexec.desktop").write_text(
                    "[Desktop Entry]\nName=SameExec\nExec=sameexec %u\n",
                    encoding="utf-8",
                )
                env["FAKE_BROWSER_RC"] = "3"
                r_same = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sameexec"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_same.returncode, 3)
                self.assertIn("process not detected", r_same.stderr)
                self.assertNotIn("process IS alive", r_same.stderr)

                # Shim non-zero exit under set -u must not fail with DESKTOP_FILE unbound variable
                shimdir = base / "shims"
                shimdir.mkdir()
                shim = shimdir / "sample-shim"
                shim.write_text("#!/bin/sh\n# MiOS shim for the sample\n# flatpak-launch org.example.Sample\nexit 17\n", encoding="utf-8")
                shim.chmod(0o755)
                gui_copy = base / "mios-gui-shim-test"
                gui_src = (REPO / "usr/libexec/mios/mios-gui").read_text(encoding="utf-8")
                gui_copy.write_text(gui_src.replace("/usr/local/bin", str(shimdir)), encoding="utf-8")
                gui_copy.chmod(0o755)
                r_shim = subprocess.run(
                    ["bash", str(gui_copy), "sample-shim"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_shim.returncode, 17, r_shim.stderr)
                self.assertIn("launch call failed", r_shim.stderr)
                self.assertNotIn("unbound variable", r_shim.stderr.lower())
        finally:
            win_srv.shutdown()
            win_srv.server_close()

    def test_mios_windows_does_not_leak_mios_find_rc3_and_mios_launch_falls_back(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        srv, recorded = _start_fake_oscontrol_server()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-f17-rc3-") as td:
                base = Path(td)
                bindir = base / "bin"
                bindir.mkdir()
                # Fake mios-apps failing (exit 1) so real mios-find exits 3
                fake_apps = bindir / "mios-apps"
                fake_apps.write_text("#!/bin/sh\necho 'apps error' >&2\nexit 1\n", encoding="utf-8")
                fake_apps.chmod(0o755)
                fake_app_type = bindir / "mios-app-type"
                fake_app_type.write_text("#!/bin/sh\nprintf '%s\\n' \"$1\"\n", encoding="utf-8")
                fake_app_type.chmod(0o755)
                fake_everything = bindir / "mios-everything"
                fake_everything.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                fake_everything.chmod(0o755)

                linux_cli = bindir / "sample-linux-cli"
                linux_cli.write_text("#!/bin/sh\necho LINUX_CLI_OK\nexit 0\n", encoding="utf-8")
                linux_cli.chmod(0o755)

                games_cache = base / "windows-games.cache"
                games_cache.write_text("Sample: Game-Title|proto://game/42\n", encoding="utf-8")

                toml_p = base / "vendor.toml"
                toml_p.write_text(
                    '[os_control]\nexecutor_transport = "http"\n',
                    encoding="utf-8",
                )
                env = {
                    **os.environ,
                    "PATH": f"{bindir}:{REPO / 'usr/libexec/mios'}:/usr/bin:/bin",
                    "XDG_DATA_HOME": str(base / "empty-xdg-home"),
                    "XDG_DATA_DIRS": str(base / "empty-xdg-dirs"),
                    "MIOS_LAUNCH_NO_PREFLIGHT": "1",
                    "MIOS_PORTS_OSCONTROL": "1",
                    "MIOS_GAMES_CACHE": str(games_cache),
                    "MIOS_WIN_NATIVE_CACHE": str(base / "absent-win.cache"),
                    "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
                    "MIOS_VENDOR_TOML": str(toml_p),
                    "MIOS_HOST_TOML": str(base / "absent.toml"),
                    "MIOS_USER_TOML": str(base / "absent2.toml"),
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{srv.server_address[1]}",
                }

                # Confirm real mios-find returns rc=3 when mios-apps fails
                r_find = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-find"), "sample-linux-cli"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_find.returncode, 3, r_find.stderr)

                # Positive 1: mios-windows must NOT leak rc=3; it must return rc=1 (unknown app)
                r_win = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "sample-linux-cli"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_win.returncode, 1, r_win.stderr)
                self.assertIn("unknown app", r_win.stderr)

                # Positive 2: mios-launch falls through to Linux CLI despite mios-find rc=3
                r_cli = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "sample-linux-cli"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_cli.returncode, 0, r_cli.stderr)
                self.assertEqual(r_cli.stdout.strip(), "LINUX_CLI_OK")

                # Positive 3: mios-launch falls through to _GAMES_CACHE despite mios-find rc=3
                r_game = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "Sample: Game\u2011Title"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_game.returncode, 0, r_game.stderr)
                self.assertEqual(recorded[-1]["payload"]["app"], "proto://game/42")

                # Negative: unmatched target fails cleanly with rc=1 (not rc=3)
                r_miss = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-launch"), "completely-absent-target"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_miss.returncode, 1, r_miss.stderr)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_mios_launch_dispatches_real_mios_gui_with_home_and_xdg_data_home_unset(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        win_calls = {"n": 0}

        class _WinHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/health":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b'{"ok":true}')
                elif self.path == "/windows":
                    win_calls["n"] += 1
                    wins = [{"hwnd": 10, "title": "Before"}] if win_calls["n"] == 1 else [
                        {"hwnd": 10, "title": "Before"}, {"hwnd": 20, "title": "Sample Dir Editor"}
                    ]
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"ok": True, "windows": wins}).encode())
                else:
                    self.send_response(404)
                    self.end_headers()

            def log_message(self, *_args):
                pass

        win_srv = HTTPServer(("127.0.0.1", 0), _WinHandler)
        t = threading.Thread(target=win_srv.serve_forever, daemon=True)
        t.start()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-f16-real-gui-nohome-") as td:
                base = Path(td)
                bindir = base / "bin"
                bindir.mkdir()
                xdg_dir = base / "xdg-dir"
                appdir = xdg_dir / "applications"
                appdir.mkdir(parents=True)

                real_bin = bindir / "sample-dir-editor-bin"
                real_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                real_bin.chmod(0o755)
                desktop_file = appdir / "sample-dir-editor.desktop"
                desktop_file.write_text(
                    f"[Desktop Entry]\nName=Sample Dir Editor\nExec={real_bin}\nCategories=TextEditor;\n",
                    encoding="utf-8",
                )

                for name, body in (
                    ("mios-apps", "#!/bin/sh\nexit 0\n"),
                    ("mios-app-type", "#!/bin/sh\nprintf '%s\\n' \"$1\"\n"),
                    ("mios-find", "#!/bin/sh\nexit 1\n"),
                    ("mios-everything", "#!/bin/sh\nexit 0\n"),
                    ("flatpak", "#!/bin/sh\nexit 0\n"),
                ):
                    p = bindir / name
                    p.write_text(body, encoding="utf-8")
                    p.chmod(0o755)

                browser_log = base / "browser_calls.log"
                fake_browser = bindir / "mios-browser"
                fake_browser.write_text(
                    f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{browser_log}'\nexit 3\n",
                    encoding="utf-8",
                )
                fake_browser.chmod(0o755)

                toml_p = base / "vendor.toml"
                toml_p.write_text(
                    '[os_control]\nexecutor_transport = "http"\n'
                    '[mios-find.aliases]\neditor = "absent-alias-target"\n',
                    encoding="utf-8",
                )
                env = {k: v for k, v in os.environ.items() if k not in ("HOME", "XDG_DATA_HOME")}
                env.update({
                    "PATH": f"{bindir}:{REPO / 'usr/libexec/mios'}:/usr/bin:/bin",
                    "XDG_DATA_DIRS": f":{xdg_dir}:",
                    "MIOS_LAUNCH_NO_PREFLIGHT": "1",
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{win_srv.server_address[1]}",
                    "MIOS_LAUNCH_CONFIRM_SECS": "2",
                    "MIOS_GAMES_CACHE": str(base / "absent-games.cache"),
                    "MIOS_WIN_NATIVE_CACHE": str(base / "absent-win.cache"),
                    "MIOS_WINDOWS_PWSH": str(base / "no-pwsh"),
                    "MIOS_VENDOR_TOML": str(toml_p),
                    "MIOS_HOST_TOML": str(base / "absent.toml"),
                    "MIOS_USER_TOML": str(base / "absent2.toml"),
                })

                # Positive: real mios-launch -> real mios-gui succeeds with HOME & XDG_DATA_HOME unset
                r_ok = subprocess.run(
                    ["env", "-u", "HOME", "-u", "XDG_DATA_HOME", "bash", str(REPO / "usr/libexec/mios/mios-launch"), "dark\u2011theme editor"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
                self.assertNotIn("unbound variable", r_ok.stderr.lower())
                self.assertIn("Opened sample-dir-editor (desktop)", r_ok.stderr)
                self.assertEqual(
                    browser_log.read_text(encoding="utf-8").splitlines(),
                    [f"--desktop-file {desktop_file} --"],
                )

                # Negative 1: when .desktop is absent, mios-launch -> real mios-gui fails cleanly (rc=1) without unbound variable
                browser_log.unlink()
                desktop_file.unlink()
                r_neg = subprocess.run(
                    ["env", "-u", "HOME", "-u", "XDG_DATA_HOME", "bash", str(REPO / "usr/libexec/mios/mios-launch"), "dark\u2011theme editor"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_neg.returncode, 1, r_neg.stderr)
                self.assertNotIn("unbound variable", r_neg.stderr.lower())
                self.assertFalse(browser_log.exists())

                # Negative 2: direct mios-gui with HOME/XDG_DATA_HOME unset and empty XDG_DATA_DIRS=":" does not crash with unbound variable
                r_gui_empty = subprocess.run(
                    ["env", "-u", "HOME", "-u", "XDG_DATA_HOME", "bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env={**env, "XDG_DATA_DIRS": ":"}, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_gui_empty.returncode, 1, r_gui_empty.stderr)
                self.assertNotIn("unbound variable", r_gui_empty.stderr.lower())
                self.assertIn("no shim, flatpak, or host GUI matching 'sample-dir-editor'", r_gui_empty.stderr)
        finally:
            win_srv.shutdown()
            win_srv.server_close()

    def test_mios_gui_windows_drop_after_health_still_launches_and_recovers(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        state = {"mode": "drop", "win_calls": 0}

        class _DropWindowsHandler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/health":
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(b'{"ok":true}')
                elif self.path == "/windows":
                    state["win_calls"] += 1
                    mode = state["mode"]
                    if mode == "drop" or (mode == "recover_on_poll" and state["win_calls"] == 1):
                        self.close_connection = True
                        try:
                            self.request.shutdown(socket.SHUT_RDWR)
                        except OSError:
                            pass
                        self.request.close()
                        return
                    if mode == "recover_on_poll":
                        wins = [{"hwnd": 42, "title": "Sample Dir Editor"}]
                    elif mode == "normal_unchanged":
                        wins = [{"hwnd": 10, "title": "Before"}]
                    else:
                        wins = [{"hwnd": 10, "title": "Before"}] if state["win_calls"] == 1 else [
                            {"hwnd": 10, "title": "Before"}, {"hwnd": 20, "title": "Sample Dir Editor"}
                        ]
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.end_headers()
                    self.wfile.write(json.dumps({"ok": True, "windows": wins}).encode())
                else:
                    self.send_response(404)
                    self.end_headers()

            def log_message(self, *_args):
                pass

        srv = HTTPServer(("127.0.0.1", 0), _DropWindowsHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            with tempfile.TemporaryDirectory(prefix="mios-gui-win-drop-") as td:
                base = Path(td)
                bindir = base / "bin"
                bindir.mkdir()
                xdg_dir = base / "xdg-dir"
                appdir = xdg_dir / "applications"
                appdir.mkdir(parents=True)

                real_bin = bindir / "sample-dir-editor-bin"
                real_bin.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                real_bin.chmod(0o755)
                desktop_file = appdir / "sample-dir-editor.desktop"
                desktop_file.write_text(
                    f"[Desktop Entry]\nName=Sample Dir Editor\nExec={real_bin}\nCategories=TextEditor;\n",
                    encoding="utf-8",
                )
                flatpak_p = bindir / "flatpak"
                flatpak_p.write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
                flatpak_p.chmod(0o755)

                browser_log = base / "browser_calls.log"
                browser_rc_file = base / "browser_rc"
                browser_rc_file.write_text("3", encoding="utf-8")
                fake_browser = bindir / "mios-browser"
                fake_browser.write_text(
                    f"#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{browser_log}'\nexit \"$(cat '{browser_rc_file}')\"\n",
                    encoding="utf-8",
                )
                fake_browser.chmod(0o755)

                env = {k: v for k, v in os.environ.items() if k not in ("HOME", "XDG_DATA_HOME")}
                env.update({
                    "PATH": f"{bindir}:/usr/bin:/bin",
                    "XDG_DATA_DIRS": f":{xdg_dir}:",
                    "MIOS_OSCONTROL_EXECUTOR": f"http://127.0.0.1:{srv.server_address[1]}",
                    "MIOS_LAUNCH_CONFIRM_SECS": "1",
                })

                # Negative/regression 1: /windows drops after /health 200 (mios-browser exits 3) -> still launches, never rc=52
                state.update({"mode": "drop", "win_calls": 0})
                r_drop = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_drop.returncode, 3, r_drop.stderr)
                self.assertNotEqual(r_drop.returncode, 52)
                self.assertEqual(
                    browser_log.read_text(encoding="utf-8").splitlines(),
                    [f"--desktop-file {desktop_file} --"],
                )
                self.assertIn("window NOT confirmed", r_drop.stderr)

                # Negative/regression 2: /windows drops after /health 200 even when mios-browser exits 0 -> launches, rc=3
                browser_log.unlink()
                browser_rc_file.write_text("0", encoding="utf-8")
                state.update({"mode": "drop", "win_calls": 0})
                r_drop0 = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_drop0.returncode, 3, r_drop0.stderr)
                self.assertEqual(
                    browser_log.read_text(encoding="utf-8").splitlines(),
                    [f"--desktop-file {desktop_file} --"],
                )

                # Positive 1: transient /windows drop before launch recovers on poll -> rc=0
                browser_log.unlink()
                browser_rc_file.write_text("3", encoding="utf-8")
                state.update({"mode": "recover_on_poll", "win_calls": 0})
                r_rec = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env={**env, "MIOS_LAUNCH_CONFIRM_SECS": "2"}, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_rec.returncode, 0, r_rec.stderr)
                self.assertIn("Opened sample-dir-editor (desktop)", r_rec.stderr)
                self.assertEqual(
                    browser_log.read_text(encoding="utf-8").splitlines(),
                    [f"--desktop-file {desktop_file} --"],
                )

                # Positive 2: normal /windows confirmation still works -> rc=0
                browser_log.unlink()
                state.update({"mode": "normal", "win_calls": 0})
                r_ok = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env={**env, "MIOS_LAUNCH_CONFIRM_SECS": "2"}, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_ok.returncode, 0, r_ok.stderr)
                self.assertIn("Opened sample-dir-editor (desktop)", r_ok.stderr)

                # Negative 3: normal /windows with no new hwnd -> rc=3
                browser_log.unlink()
                state.update({"mode": "normal_unchanged", "win_calls": 0})
                r_unchanged = subprocess.run(
                    ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "sample-dir-editor"],
                    env=env, capture_output=True, text=True, timeout=90,
                )
                self.assertEqual(r_unchanged.returncode, 3, r_unchanged.stderr)
                self.assertIn("window NOT confirmed", r_unchanged.stderr)
        finally:
            srv.shutdown()
            srv.server_close()

    def test_mios_gui_usage_handles_many_flatpaks_without_sigpipe(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        with tempfile.TemporaryDirectory(prefix="mios-gui-usage-sigpipe-") as td:
            base = Path(td)
            bindir = base / "bin"
            bindir.mkdir()
            flatpak_p = bindir / "flatpak"
            flatpak_p.write_text(
                "#!/bin/sh\n"
                "i=1\n"
                "while [ \"$i\" -le 1200 ]; do\n"
                "  printf 'Sample Application Entry Number %04d\\torg.example.SampleApp%04d\\n' \"$i\" \"$i\"\n"
                "  i=$((i + 1))\n"
                "done\n",
                encoding="utf-8",
            )
            flatpak_p.chmod(0o755)
            env = {
                **os.environ,
                "PATH": f"{bindir}:/usr/bin:/bin",
            }

            # Positive / regression: --help with 1200 mocked Flatpaks (>64KB pipe buffer) exits 0, not 141
            r_help = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "--help"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_help.returncode, 0, r_help.stderr)
            self.assertNotEqual(r_help.returncode, 141)
            self.assertIn("usage: mios-gui", r_help.stdout)
            flatpak_lines = [ln for ln in r_help.stdout.splitlines() if ln.startswith("  flatpak: ")]
            self.assertEqual(len(flatpak_lines), 40)

            # Positive 2: 0-arg usage also exits 0 and bounds flatpak output to 40 lines
            r_zero = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-gui")],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_zero.returncode, 0, r_zero.stderr)
            self.assertEqual(
                len([ln for ln in r_zero.stdout.splitlines() if ln.startswith("  flatpak: ")]),
                40,
            )

            # Negative / edge: failing flatpak list still leaves --help exiting 0 cleanly
            flatpak_p.write_text("#!/bin/sh\nexit 1\n", encoding="utf-8")
            r_fail = subprocess.run(
                ["bash", str(REPO / "usr/libexec/mios/mios-gui"), "--help"],
                env=env, capture_output=True, text=True, timeout=90,
            )
            self.assertEqual(r_fail.returncode, 0, r_fail.stderr)
            self.assertIn("usage: mios-gui", r_fail.stdout)
            self.assertEqual(
                [ln for ln in r_fail.stdout.splitlines() if ln.startswith("  flatpak: ")],
                [],
            )


class M4bLiveToolFixTests(unittest.TestCase):
    def test_unsafe_url_schemes_rejected_by_launch_and_windows(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        for script_rel, extra_args in (
            ("usr/libexec/mios/mios-launch", []),
            ("usr/libexec/mios/mios-windows", ["launch"]),
        ):
            script = REPO / script_rel
            for bad_uri in (
                "javascript:alert(1)",
                "  JaVaScRiPt:alert(document.cookie)",
                "vbscript:msgbox(1)",
                "data:text/html,<h1>x</h1>",
            ):
                r = subprocess.run(
                    ["bash", str(script), *extra_args, bad_uri],
                    capture_output=True, text=True, timeout=15,
                )
                self.assertEqual(r.returncode, 64, f"{script_rel} {bad_uri!r}: {r.stderr}")
                self.assertIn("refused unsafe URL scheme", r.stderr)

        r_wrapped = subprocess.run(
            ["bash", str(REPO / "usr/libexec/mios/mios-windows"), "launch", "shell:AppsFolder\\javascript:alert(1)"],
            capture_output=True, text=True, timeout=15,
        )
        self.assertEqual(r_wrapped.returncode, 64, r_wrapped.stderr)

    def test_knowledge_search_clamps_query_length(self):
        asked = []

        def web_ui(method, path, body):
            if method == "GET":
                return [{"id": "c1", "name": "Docs"}]
            asked.append(body)
            return {"documents": [], "metadatas": [], "distances": []}

        with _json_server(web_ui) as base, tempfile.TemporaryDirectory() as td:
            env = {"MIOS_OWUI_URL": base, "MIOS_OWUI_API_KEY": "tok", "MIOS_OWUI_DB": f"{td}/absent.db"}
            for char, given, limit in (("x", 10000, ""), ("y", 500, "120")):
                done = _run_tool("mios-knowledge-search", char * given, "--collection", "c1", "--top-k", "3",
                                 "--threshold", "0.25",
                                 env={**env, "MIOS_KNOWLEDGE_SEARCH_MAX_QUERY_CHARS": limit})
                self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(asked, [{"collection_names": ["c1"], "query": query, "k": 3, "r": 0.25}
                                 for query in ("x" * 4000, "y" * 120)])

    def test_os_recipe_detects_attached_semicolon_and_service_status_tolerates_inactive(self):
        with tempfile.TemporaryDirectory(prefix="mios-recipe-ss-") as td:
            bindir = Path(td)
            fake_sc = bindir / "systemctl"
            fake_sc.write_text(
                "#!/bin/sh\nif [ \"$1\" = \"is-active\" ]; then echo inactive; exit 3; fi\n"
                "echo Id=$2\necho ActiveState=inactive\nexit 0\n",
                encoding="utf-8",
            )
            fake_sc.chmod(0o755)
            attached = bindir / "recipes.toml"
            attached.write_text(
                "[recipes.service-status]\nargs = [\"service\"]\n"
                "linux = \"systemctl is-active {service}; systemctl show {service}\"\n",
                encoding="utf-8",
            )
            for source in (attached, REPO / "usr/share/mios/mios.toml"):
                with self.subTest(source=source.name):
                    done = _run_tool("mios-os-recipe", "--json", "service-status", "service=sample-unit.service",
                                     env={"MIOS_TOML": str(source), "PATH": f"{bindir}:{os.environ.get('PATH', '')}"})
                    self.assertEqual(done.returncode, 0, done.stderr)
                    ran = json.loads(done.stdout)
                    self.assertTrue(ran["template"].startswith("/bin/bash -c "), ran["template"])
                    self.assertEqual(ran["exit_code"], 0)
                    self.assertIn("inactive\n", ran["stdout"])
                    self.assertIn("Id=sample-unit.service\nActiveState=inactive", ran["stdout"])

    def test_web_search_drops_empty_hostname_urls(self):
        found = {
            "results": [
                {"title": "Bad Relative", "url": "http:///go/v1/broken", "content": "bad"},
                {"title": "Bad Scheme", "url": "javascript:alert(1)", "content": "bad"},
                {"title": "Broken IPv6", "url": "http://[broken", "content": "bad"},
                {"title": "Good", "url": "https://example.org/weather", "content": "ok"},
            ],
            "answers": [],
            "infoboxes": [],
        }
        with _json_server(lambda method, path, body: found) as base:
            done = _run_tool("mios-web-search", "--limit", "5", "--fanout", "1", "weather",
                             env={"MIOS_URLS_SEARXNG": base})
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual([r["url"] for r in json.loads(done.stdout)["results"]], ["https://example.org/weather"])

    def test_launch_preflight_ignores_mismatched_execution_session(self):
        if os.name == "nt":
            self.skipTest("bash checks run on Linux/WSL")
        # Extract the exact inline preflight logic from mios-launch and verify session isolation
        src = (REPO / "usr/libexec/mios/mios-launch").read_text(encoding="utf-8")
        marker = '_pf_json="$(MIOS_PF_WINS="$_pf_wins" python3 - "$_ORIG_NAME" "$NAME" <<\'PYEOF\' 2>/dev/null\n'
        end_marker = "\nPYEOF\n"
        self.assertIn(marker, src)
        py_block = src.split(marker, 1)[1].split(end_marker, 1)[0]
        payload = json.dumps({
            "ok": True,
            "execution_target": {"id": "sess-OTHER-999", "platform": "windows", "session_id": "sess-OTHER-999", "backend": "win32"},
            "windows": [{"hwnd": 10, "title": "Target Window", "_execution_target_id": "sess-OTHER-999"}],
        })
        r_mismatch = subprocess.run(
            [sys.executable, "-c", py_block, "Target Window", "Target Window"],
            env={**os.environ, "MIOS_PF_WINS": payload, "MIOS_EXECUTION_SESSION": "sess-A"},
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(r_mismatch.returncode, 0)
        self.assertEqual(r_mismatch.stdout.strip(), "", "mismatched session must not preflight-focus")

        r_match = subprocess.run(
            [sys.executable, "-c", py_block, "Target Window", "Target Window"],
            env={**os.environ, "MIOS_PF_WINS": payload, "MIOS_EXECUTION_SESSION": "sess-OTHER-999"},
            capture_output=True, text=True, timeout=10,
        )
        self.assertEqual(r_match.returncode, 0)
        self.assertTrue(json.loads(r_match.stdout)["already_running"])



class PackageInteropArgumentTests(unittest.TestCase):
    def test_winget_fallback_preserves_literal_arguments(self):
        import base64
        import re
        import sys
        if os.name == "nt":
            self.skipTest("shell fixture runs on Linux/WSL")
        source = (REPO / "usr/libexec/mios/mios-winget").read_text()
        function = source.split("_run_winget() {", 1)[1].split("\n_emit_envelope()", 1)[0]
        with tempfile.TemporaryDirectory(prefix="mios-winget-literal-") as td:
            root = Path(td)
            record = root / "argv.json"
            stub = root / "mios-windows"
            stub.write_text("#!" + sys.executable + "\nimport json,os,sys\n"
                            "open(os.environ['MIOS_TEST_ARGV'],'w').write(json.dumps(sys.argv[1:]))\n")
            stub.chmod(0o755)
            args = ["search", "package & echo unrequested", "quote' and \"double\"", "$env:SECRET", "%PATH%"]
            run = subprocess.run(
                ["bash", "-c", "set -e; _WINGET_VIA_INTEROP=1; MAX_OUTPUT_BYTES=4096; _run_winget() {" + function + "\n_run_winget \"$@\"", "fixture", *args],
                env={**os.environ, "PATH": str(root) + ":" + os.environ.get("PATH", ""), "MIOS_TEST_ARGV": str(record)},
                capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(run.returncode, 0, run.stderr)
            argv = json.loads(record.read_text())
            self.assertEqual(argv[0], "ps")
            encoded = re.search(r"FromBase64String\('([A-Za-z0-9+/=]+)'\)", argv[1]).group(1)
            self.assertEqual(json.loads(base64.b64decode(encoded)), args)
            self.assertIn("& winget.exe @miosArgs; exit $LASTEXITCODE", argv[1])
            self.assertNotIn("echo unrequested", argv[1])

if __name__ == "__main__":
    unittest.main()
