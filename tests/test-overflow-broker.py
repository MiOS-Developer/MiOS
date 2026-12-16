#!/usr/bin/env python3
# AI-hint: Positive (5 and 12 concurrent overflow slots) and negative (foreign window, spoofed storage, owner/worker/generation tamper, foreign pane injection) tests for MiOS MCP overflow parking broker.
# AI-related: usr/libexec/mios/mios-mcp-server, tools/native/mios-agent-relay/src/main.rs
import asyncio
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest

ROOT = Path(__file__).resolve().parents[1]
SSOT = ROOT / "usr/share/mios/mios.toml"
if getattr(importlib.util.find_spec("mcp"), "origin", None) is None:
    python = tomllib.loads(SSOT.read_text(encoding="utf-8"))["mcp"]["python"]
    if python == sys.executable or not os.access(python, os.X_OK):
        raise SystemExit("the MCP SDK ([mcp].python) is required")
    os.execv(python, [python, *sys.argv])

lib_dir = str(ROOT / "usr/lib/mios")
if lib_dir not in sys.path:
    sys.path.insert(0, lib_dir)

SERVER_PATH = ROOT / "usr/libexec/mios/mios-mcp-server"
RELAY_CANDIDATES = [
    ROOT / "tools/native/target/x86_64-unknown-linux-musl/release/mios-agent-relay",
    ROOT / "tools/native/target/release/mios-agent-relay",
    ROOT / "tools/native/target/debug/mios-agent-relay",
]


def _load_server():
    loader = importlib.machinery.SourceFileLoader("mios_mcp_server_ovf", str(SERVER_PATH))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


srv = _load_server()


class TestOverflowBrokerParking(unittest.TestCase):
    def _make_workspace_bridge(self, td: str):
        sock = f"{td}/mios-human"
        def t(*a):
            return subprocess.check_output(["tmux", "-u", "-S", sock, *a], text=True).rstrip("\n")
        t("new-session", "-d", "-s", "mios", "-x", "192", "-y", "49", "sleep 300")
        head = t("display-message", "-p", "-t", "mios:0", "#{pane_id}")
        win = t("display-message", "-p", "-t", head, "#{window_id}")
        srv_pid = t("display-message", "-p", "-t", head, "#{pid}")
        t("set-option", "-p", "-t", head, "@mios-workspace-head", head)
        t("set-option", "-p", "-t", head, "@mios-workspace-window", win)
        t("set-option", "-w", "-t", win, "@mios-workspace-head", head)
        t("set-option", "-w", "-t", win, "@mios-workspace-view", "auto")
        obs = t("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", head, "sleep 300")
        res = t("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", head, "sleep 300")
        t("set-option", "-w", "-t", win, "@mios-workspace-observer", obs)
        t("set-option", "-p", "-t", obs, "@mios-workspace-observer-for", head)
        t("set-option", "-w", "-t", win, "@mios-workspace-resource", res)
        t("set-option", "-p", "-t", res, "@mios-workspace-resource-for", head)
        t("select-layout", "-t", win, "tiled")

        cfg = {
            "binary": "/usr/libexec/mios/tmux-mcp",
            "allowed_tools": [
                "open-pane", "close-pane", "list-slots", "execute-command",
                "send-keys", "capture-pane", "pane-state",
            ],
            "max_slots": 64,
            "timeout_s": 30,
        }
        bridge = srv._TmuxBridge(cfg)
        bridge.visible = {
            "socket": sock,
            "session": "mios",
            "window": win,
            "pane": head,
            "tmux": f"{sock},{srv_pid},0",
        }
        bridge.env = {"PATH": os.environ.get("PATH", "/usr/bin:/bin"), "HOME": td}
        from mcp import Client, StdioServerParameters
        upstream_env = {**os.environ, "HOME": td, "TMUX": bridge.visible["tmux"], "TMUX_PANE": head}
        relay = next((str(p) for p in RELAY_CANDIDATES if p.is_file() and os.access(p, os.X_OK)), None)
        host_toml = Path(td) / "host.toml"
        if relay:
            host_toml.write_text(f'[mcp.agents]\nbinary = {json.dumps(relay)}\n', encoding="utf-8")
        else:
            host_toml.write_text("", encoding="utf-8")
        # Force a four-tile viewport so overflow is exercised independently
        # of the adaptive production default and the test machine's width.
        with host_toml.open("a", encoding="utf-8") as cfgfile:
            cfgfile.write("\n[mcp.tmux.workspace.layout]\nspiral_depth = 4\n")
        self._saved_env = {
            k: os.environ.get(k)
            for k in ("MIOS_TOML_ROOT", "MIOS_HOST_TOML", "MIOS_HOST_TOML_D", "MIOS_USER_TOML", "MIOS_USER_TOML_D")
        }
        os.environ["MIOS_TOML_ROOT"] = str(ROOT)
        os.environ["MIOS_HOST_TOML"] = str(host_toml)
        os.environ["MIOS_HOST_TOML_D"] = f"{td}/absent-host.d"
        os.environ["MIOS_USER_TOML"] = f"{td}/absent-user.toml"
        os.environ["MIOS_USER_TOML_D"] = f"{td}/absent-user.d"
        srv.mios_toml.clear_cache()
        return sock, head, win, bridge, t, Client, StdioServerParameters, upstream_env

    def test_positive_five_and_twelve_concurrent_overflow_slots_with_real_receipts(self):
        async def run():
            with tempfile.TemporaryDirectory(prefix="mios-ovf-12-") as td:
                sock, head, win, bridge, t, Client, StdioServerParameters, upstream_env = self._make_workspace_bridge(td)
                try:
                    async with Client(StdioServerParameters(command="/usr/libexec/mios/tmux-mcp", args=["--shell-type=bash"], env=upstream_env)) as client:
                        bridge.client = client
                        # 1. Prove 5 concurrent workers (4 visible tiles + 1 parked overflow in mios-workspace-0).
                        for s in range(1, 6):
                            res = await bridge._upstream_call("open-pane", {"slot": s, "isolated": False})
                            data = json.loads(res.content[0].text)
                            self.assertEqual(data["slot"], s)

                        panes5 = t(
                            "list-panes", "-a", "-F",
                            "#{session_name}|#{window_id}|#{pane_id}|#{@mios-workspace-storage-for}|#{@mios-workspace-worker}"
                        ).splitlines()
                        parked5 = [p for p in panes5 if p.startswith(f"mios-workspace-{head.lstrip('%')}|") and f"|{head}|{head}" in p]
                        self.assertGreaterEqual(len(parked5), 1, f"expected overflow pane parked in storage: {panes5}")

                        # Verify real command execution & capture on overflow slot 5.
                        r5 = await bridge._upstream_call(
                            "execute-command",
                            {"slot": 5, "command": "echo TASK_5_PID=$$ PANE=$TMUX_PANE", "timeoutSeconds": 10},
                        )
                        d5 = json.loads(r5.content[0].text)
                        self.assertEqual(d5["exitCode"], 0, d5)
                        self.assertIn("TASK_5_PID=", d5["output"])
                        self.assertIn(bridge.visible_slots[5]["pane"], d5["output"])

                        # 2. Scale up to 12 concurrent workers and run ALL 12 concurrently!
                        for s in range(6, 13):
                            res = await bridge._upstream_call("open-pane", {"slot": s, "isolated": False})
                            self.assertEqual(json.loads(res.content[0].text)["slot"], s)

                        listed = json.loads((await bridge._upstream_call("list-slots", {})).content[0].text)
                        self.assertEqual(len(listed), 12, f"expected 12 live slots, got {listed}")
                        self.assertEqual(len({row["paneId"] for row in listed}), 12)

                        # Execute 12 distinct concurrent tasks across visible (1..4) and parked overflow (5..12).
                        async def run_one(slot_num):
                            r = await bridge._upstream_call(
                                "execute-command",
                                {"slot": slot_num, "command": f"echo RECEIPT_SLOT={slot_num} PID=$$ PANE=$TMUX_PANE", "timeoutSeconds": 15},
                            )
                            return slot_num, json.loads(r.content[0].text)

                        results = await asyncio.gather(*(run_one(s) for s in range(1, 13)))
                        for s, payload in results:
                            self.assertEqual(payload["exitCode"], 0, f"slot {s} failed: {payload}")
                            self.assertIn(f"RECEIPT_SLOT={s}", payload["output"])
                            self.assertIn(bridge.visible_slots[s]["pane"], payload["output"])

                        # Verify send-keys + capture-pane + pane-state on parked overflow slot 12.
                        await bridge._upstream_call("send-keys", {"slot": 12, "keys": "echo CAP12_OK", "enter": True})
                        await asyncio.sleep(0.2)
                        cap12 = (await bridge._upstream_call("capture-pane", {"slot": 12, "lines": 20})).content[0].text
                        self.assertIn("CAP12_OK", cap12)
                        st12 = json.loads((await bridge._upstream_call("pane-state", {"slot": 12})).content[0].text)
                        self.assertTrue(st12["isAlive"])
                        self.assertTrue(st12["parked"])

                        # Cleanly retire all 12 owned slots.
                        for s in range(1, 13):
                            await bridge._upstream_call("close-pane", {"slot": s})
                        listed_after = json.loads((await bridge._upstream_call("list-slots", {})).content[0].text)
                        self.assertEqual(listed_after, [])
                finally:
                    subprocess.run(["tmux", "-S", sock, "kill-server"], capture_output=True)
                    for k, v in getattr(self, "_saved_env", {}).items():
                        if v is None:
                            os.environ.pop(k, None)
                        else:
                            os.environ[k] = v
                    srv.mios_toml.clear_cache()

        asyncio.run(run())

    def test_negative_foreign_window_spoofed_storage_owner_generation_and_injected_pane_rejected(self):
        async def run():
            with tempfile.TemporaryDirectory(prefix="mios-ovf-neg-") as td:
                sock, head, win, bridge, t, Client, StdioServerParameters, upstream_env = self._make_workspace_bridge(td)
                try:
                    async with Client(StdioServerParameters(command="/usr/libexec/mios/tmux-mcp", args=["--shell-type=bash"], env=upstream_env)) as client:
                        bridge.client = client
                        for s in range(1, 6):
                            await bridge._upstream_call("open-pane", {"slot": s, "isolated": False})
                        w5 = bridge.visible_slots[5]["pane"]
                        rec5 = dict(bridge.visible_slots[5])

                        # Sanity: legitimate parked pane passes witness check.
                        wit = bridge._verify_parked_overflow_pane(5, rec5)
                        self.assertEqual(wit["pane"], w5)

                        # 1. Wrong owner ID -> rejected.
                        t("set-option", "-p", "-t", w5, "@mios-mcp-owner", "attacker-owner")
                        with self.assertRaises(ValueError):
                            bridge._verify_parked_overflow_pane(5, rec5)
                        t("set-option", "-p", "-t", w5, "@mios-mcp-owner", bridge.owner_id)

                        # 2. Wrong process generation (start time tamper) -> rejected.
                        bad_gen = {**rec5, "start": rec5["start"] + 99999}
                        with self.assertRaises(ValueError):
                            bridge._verify_parked_overflow_pane(5, bad_gen)

                        # 3. Foreign pane injected into the parked overflow window -> rejected.
                        injected = t("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", w5, "sleep 300")
                        with self.assertRaises(ValueError):
                            bridge._verify_parked_overflow_pane(5, rec5)
                        t("kill-pane", "-t", injected)

                        # 4. Storage session missing/tampered @mios-workspace-storage-for -> rejected.
                        storage = f"mios-workspace-{head.lstrip('%')}"
                        t("set-option", "-t", storage, "@mios-workspace-storage-for", "%999")
                        with self.assertRaises(ValueError):
                            bridge._verify_parked_overflow_pane(5, rec5)
                        t("set-option", "-t", storage, "@mios-workspace-storage-for", head)

                        # 5. Pane moved into a foreign session/window -> rejected.
                        t("new-session", "-d", "-s", "foreign-sess", "sleep 300")
                        t("break-pane", "-d", "-s", w5, "-t", "=foreign-sess:")
                        with self.assertRaises(ValueError):
                            bridge._verify_parked_overflow_pane(5, rec5)
                finally:
                    subprocess.run(["tmux", "-S", sock, "kill-server"], capture_output=True)
                    for k, v in getattr(self, "_saved_env", {}).items():
                        if v is None:
                            os.environ.pop(k, None)
                        else:
                            os.environ[k] = v
                    srv.mios_toml.clear_cache()

        asyncio.run(run())


if __name__ == "__main__":
    unittest.main(verbosity=2)
