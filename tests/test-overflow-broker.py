#!/usr/bin/env python3
# AI-hint: Drives 5 and 12 concurrent desktop worker slots, most of them parked in overflow storage, through the MiOS MCP server's stdio and the vendored tmux-mcp.
# AI-related: usr/libexec/mios/mios-mcp-server, tools/native/mios-agent-relay/src/front/panes.rs, tools/native/mios-agent-relay/src/front/bridge.rs
"""The marks that refuse a tampered worker are checked in front/panes.rs."""
import io
import json
import os
from pathlib import Path
import platform
import subprocess
import tarfile
import tempfile
import time
import unittest

ROOT = Path(__file__).resolve().parents[1]
RELAY = [str(ROOT / "tools/lib/native.sh"), "mios-agent-relay"]


class Server:
    """The server started as a program, spoken to in JSON-RPC lines."""

    def __init__(self, env):
        self.process = subprocess.Popen([*RELAY, "run", "mios-mcp-server"], env=env, text=True,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.last = 0
        self.ask("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "overflow", "version": "1"}})
        self.write({"method": "notifications/initialized"})

    def write(self, message):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.process.stdin.flush()

    def ask_all(self, requests):
        """Send every request before reading the first reply."""
        ids = []
        for method, params in requests:
            self.last += 1
            ids.append(self.last)
            self.write({"id": self.last, "method": method, "params": params})
        replies = {}
        while len(replies) < len(ids):
            line = self.process.stdout.readline()
            if not line:
                raise AssertionError("the server ended before it replied")
            reply = json.loads(line)
            if reply.get("id") in ids:
                replies[reply["id"]] = reply
        return [replies[n]["result"] for n in ids]

    def ask(self, method, params):
        return self.ask_all([(method, params)])[0]

    def tools(self, calls):
        """The text each TOOL returned, in the order of CALLS."""
        results = self.ask_all([("tools/call", {"name": f"mios_tmux_{name}", "arguments": args})
                                for name, args in calls])
        for call, result in zip(calls, results):
            if result.get("isError"):
                raise AssertionError(f"{call}: {result}")
        return [result["content"][0]["text"] for result in results]

    def tool(self, name, **args):
        return self.tools([(name, args)])[0]

    def close(self):
        self.process.stdin.close()
        self.process.wait(30)
        self.process.stdout.close()


class TestOverflowBrokerParking(unittest.TestCase):
    def setUp(self):
        held = tempfile.TemporaryDirectory(prefix="mios-ovf-", dir="/tmp")
        self.addCleanup(held.cleanup)
        self.td = Path(held.name)
        arch = {"x86_64": "amd64", "aarch64": "arm64"}[platform.machine()]
        with tarfile.open(ROOT / "usr/share/mios/vendored/bin.tar") as bundle:
            packed = bundle.extractfile(f"tmux-mcp/tmux-mcp_linux_{arch}.tar.gz").read()
        with tarfile.open(fileobj=io.BytesIO(packed)) as archive:
            (self.td / "tmux-mcp").write_bytes(archive.extractfile("tmux-mcp").read())
        # The theme is mios-gen's own subject; the bridge only needs a file to source.
        (self.td / "mios-gen").write_text(
            '#!/bin/sh\nfor d; do :; done\necho "set -g @themed yes" > "$d/tmux.conf"\n')
        for name in ("tmux-mcp", "mios-gen"):
            (self.td / name).chmod(0o755)

    def workspace(self):
        """A desktop window with its head, observer and resource panes; the head's id."""
        self.sock = f"{self.td}/mios-human"
        def t(*a):
            return subprocess.check_output(["tmux", "-u", "-S", self.sock, *a], text=True).rstrip("\n")
        self.addCleanup(subprocess.run, ["tmux", "-S", self.sock, "kill-server"], capture_output=True)
        t("new-session", "-d", "-s", "mios", "-x", "192", "-y", "49", "sleep 300")
        head = t("display-message", "-p", "-t", "mios:0", "#{pane_id}")
        win = t("display-message", "-p", "-t", head, "#{window_id}")
        t("set-option", "-p", "-t", head, "@mios-workspace-head", head)
        t("set-option", "-p", "-t", head, "@mios-workspace-window", win)
        t("set-option", "-w", "-t", win, "@mios-workspace-head", head)
        t("set-option", "-w", "-t", win, "@mios-workspace-view", "auto")
        for role in ("observer", "resource"):
            pane = t("split-window", "-d", "-P", "-F", "#{pane_id}", "-t", head, "sleep 300")
            t("set-option", "-w", "-t", win, f"@mios-workspace-{role}", pane)
            t("set-option", "-p", "-t", pane, f"@mios-workspace-{role}-for", head)
        t("select-layout", "-t", win, "tiled")
        return head, t

    def server(self, head):
        # Four tiles, then storage: the shipped page of workers would keep all 12 in view.
        relay = self.td / "relay"
        relay.write_text(f'#!/bin/sh\nexec {RELAY[0]} {RELAY[1]} "$@"\n')
        relay.chmod(0o755)
        host = self.td / "host.toml"
        host.write_text(f"[mcp.agents]\nbinary = {json.dumps(str(relay))}\n"
                        "\n[mcp.tmux.workspace]\nvisible_workers = 4\n")
        env = {name: value for name, value in os.environ.items()
               if name in ("PATH", "LANG", "MIOS_NATIVE_BIN_DIR")}
        env.update({
            "HOME": str(self.td),
            "XDG_STATE_HOME": f"{self.td}/state",
            "MIOS_TMUX_RUNTIME_DIR": f"{self.td}/run",
            "MIOS_AGENT_RELAY_STATE": f"{self.td}/relay-state",
            "MIOS_TMUX_MCP_BINARY": f"{self.td}/tmux-mcp",
            "MIOS_GEN": f"{self.td}/mios-gen",
            "MIOS_TMUX_UI_SOCKET": self.sock,
            "MIOS_TMUX_UI_PANE": head,
            "MIOS_TOML_ROOT": str(ROOT),
            "MIOS_VENDOR_TOML": str(ROOT / "usr/share/mios/mios.toml"),
            "MIOS_HOST_TOML": str(host),
            "MIOS_HOST_TOML_D": f"{self.td}/absent-host.d",
            "MIOS_USER_TOML": f"{self.td}/absent-user.toml",
            "MIOS_USER_TOML_D": f"{self.td}/absent-user.d",
        })
        (self.td / "run").mkdir()
        server = Server(env)
        self.addCleanup(server.close)
        return server

    def test_positive_five_and_twelve_concurrent_overflow_slots_with_real_receipts(self):
        head, t = self.workspace()
        server = self.server(head)
        # 1. 5 concurrent workers (4 visible tiles + 1 parked in the head's storage session).
        for s in range(1, 6):
            self.assertEqual(json.loads(server.tool("open_pane", slot=s))["slot"], s)
        panes5 = t("list-panes", "-a", "-F",
                   "#{session_name}|#{window_id}|#{pane_id}|#{@mios-workspace-storage-for}|#{@mios-workspace-worker}"
                   ).splitlines()
        parked5 = [p for p in panes5
                   if p.startswith(f"mios-workspace-{head.lstrip('%')}|") and f"|{head}|{head}" in p]
        self.assertGreaterEqual(len(parked5), 1, f"expected overflow pane parked in storage: {panes5}")

        def panes():
            return {row["slot"]: row["paneId"] for row in json.loads(server.tool("list_slots"))}

        # Real command execution and capture on overflow slot 5.
        d5 = json.loads(server.tool("execute_command", slot=5, timeoutSeconds=10,
                                    command="echo TASK_5_PID=$$ PANE=$TMUX_PANE"))
        self.assertEqual(d5["exitCode"], 0, d5)
        self.assertIn("TASK_5_PID=", d5["output"])
        self.assertIn(panes()[5], d5["output"])

        # 2. 12 workers, and a command on ALL of them at once.
        for s in range(6, 13):
            self.assertEqual(json.loads(server.tool("open_pane", slot=s))["slot"], s)
        listed = json.loads(server.tool("list_slots"))
        self.assertEqual(len(listed), 12, f"expected 12 live slots, got {listed}")
        self.assertEqual(len({row["paneId"] for row in listed}), 12)
        held = panes()
        results = server.tools([
            ("execute_command", {"slot": s, "timeoutSeconds": 15,
                                 "command": f"echo RECEIPT_SLOT={s} PID=$$ PANE=$TMUX_PANE"})
            for s in range(1, 13)])
        for s, payload in zip(range(1, 13), map(json.loads, results)):
            self.assertEqual(payload["exitCode"], 0, f"slot {s} failed: {payload}")
            self.assertIn(f"RECEIPT_SLOT={s}", payload["output"])
            self.assertIn(held[s], payload["output"])

        # send-keys + capture-pane + pane-state on parked overflow slot 12.
        server.tool("send_keys", slot=12, keys="echo CAP12_OK", enter=True)
        time.sleep(0.2)
        self.assertIn("CAP12_OK", server.tool("capture_pane", slot=12, lines=20))
        st12 = json.loads(server.tool("pane_state", slot=12))
        self.assertTrue(st12["isAlive"])
        self.assertTrue(st12["parked"])

        # Cleanly retire all 12 owned slots.
        for s in range(1, 13):
            server.tool("close_pane", slot=s)
        self.assertEqual(json.loads(server.tool("list_slots")), [])


if __name__ == "__main__":
    unittest.main(verbosity=2)
