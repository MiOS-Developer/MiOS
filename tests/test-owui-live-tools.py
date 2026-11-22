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

    def test_verbs_launch_timeout_and_json_receipt_parsing(self):
        tools = VERBS.Tools()
        self.assertGreaterEqual(tools.valves.LAUNCH_TIMEOUT_S, 45.0)
        receipt = {
            "target": "steam://rungameid/284160",
            "launched": True,
            "fired": True,
            "verdict": {"launched": True, "title": "BeamNG.drive", "pid": 4242},
        }
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": json.dumps(receipt), "stderr": ""},
        ) as m_send:
            out_launch = json.loads(asyncio.run(tools.launch_app("beamng")))
            out_open = json.loads(asyncio.run(tools.open_app("beamng")))
        self.assertEqual(m_send.call_args_list[0][0][0], "mios-launch beamng")
        self.assertEqual(m_send.call_args_list[1][0][0], "MIOS_LAUNCH_POSITION=default mios-launch beamng")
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
            "_broker_send",
            return_value={
                "success": False,
                "exit_code": 69,
                "stdout": json.dumps(receipt),
                "stderr": "Mios-launch: Windows launch outcome is not confirmed",
            },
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
            "_broker_send",
            return_value={"success": False, "exit_code": 69, "stdout": json.dumps(fail_receipt), "stderr": ""},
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
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": inventory, "stderr": ""},
        ):
            out = json.loads(asyncio.run(tools.mios_apps(filter="alpha,beta")))
        self.assertTrue(out["success"])
        self.assertIn("Alpha Tool", out["output"])
        self.assertIn("Beta Browser", out["output"])
        self.assertNotIn("Gamma Studio", out["output"])

        big = "\n".join(f"  app{i}    Sample App {i}" for i in range(500))
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": big, "stderr": ""},
        ):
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
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": False, "exit_code": 3, "stdout": json.dumps(receipt), "stderr": ""},
        ):
            out = json.loads(asyncio.run(tools.open_url("https://example.com")))
        self.assertTrue(out["success"])
        self.assertTrue(out["dispatched"])
        self.assertFalse(out["navigation_verified"])

    def test_web_search_adds_grounding_rule_and_mios_apps_derives_searxng_port(self):
        tools = VERBS.Tools()
        sample = {"success": True, "query": "test", "count": 1, "results": [{"title": "Demo", "url": "https://example.com", "content": "hi"}]}
        with mock.patch.object(
            VERBS,
            "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": json.dumps(sample), "stderr": ""},
        ):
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
        with mock.patch.object(
            VERBS, "_broker_send",
            return_value={"success": True, "exit_code": 0, "stdout": json.dumps(rich), "stderr": ""},
        ) as m_send:
            out = json.loads(asyncio.run(tools.fetch_page("https://news.example/article")))
        self.assertTrue(out["success"])
        self.assertEqual(out["engine"], "web_extract")
        self.assertEqual(out["title"], "Demo Page")
        self.assertEqual(m_send.call_count, 1)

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
            VERBS, "_broker_send",
            side_effect=[
                {"success": True, "exit_code": 0, "stdout": json.dumps(thin), "stderr": ""},
                {"success": True, "exit_code": 0, "stdout": json.dumps(crawled), "stderr": ""},
            ],
        ) as m_send2:
            out2 = json.loads(asyncio.run(tools.fetch_page("https://spa.example/page")))
        self.assertTrue(out2["success"])
        self.assertEqual(out2["engine"], "chrome-cdp")
        self.assertEqual(out2["title"], "JS Rendered")
        self.assertNotIn("Login", out2["content"])
        self.assertIn("v0.35", out2["content"])
        self.assertEqual(m_send2.call_count, 2)

        # Zero hardcoded stale container ports in mios-firecrawl and web_research.py
        fc_src = (REPO / "usr/libexec/mios/mios-firecrawl").read_text(encoding="utf-8")
        wr_src = (REPO / "usr/lib/mios/agent-pipe/mios_pipe/routing/web_research.py").read_text(encoding="utf-8")
        self.assertNotIn("_is_port_open(3002)", fc_src)
        self.assertNotIn("_is_port_open(11235)", fc_src)
        self.assertNotIn("_is_port_open(3002)", wr_src)
        self.assertNotIn("_is_port_open(11235)", wr_src)

        # Bash syntax check on modified shell utilities
        if os.name != "nt":
            for rel in ("usr/libexec/mios/mios-winget", "usr/libexec/mios/mios-doctor"):
                r = subprocess.run(["bash", "-n", str(REPO / rel)], capture_output=True, text=True)
                self.assertEqual(r.returncode, 0, f"{rel}: {r.stderr}")


if __name__ == "__main__":
    unittest.main()
