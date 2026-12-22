#!/usr/bin/env python3
# AI-hint: Standalone test for the hard pass^k skill-promotion gate of the mios-skills CLI, run against a loopback agent-pipe and a stand-in for mios-db.
# AI-doc: usr/share/doc/mios/manual/mios.md
# AI-related: usr/libexec/mios/mios-skills, src/mios-rs/mios-runtime/src/port/mios_skills.rs, tools/lib/miosd.sh
"""Unit test: mios-skills pass^k promotion gate -- all-k reliability, degrade-open."""

import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

_HERE = os.path.dirname(os.path.abspath(__file__))
_MIOSD = os.path.join(_HERE, "..", "..", "..", "tools", "lib", "miosd.sh")
_fails = 0

OK = {"success": True, "steps": [{"step": 0, "verb": "x", "success": True}]}
FAILED = {"success": False, "steps": []}
FLIP = {"sql": "UPDATE skill SET status = $1, updated_at = now() WHERE name = $2;",
        "params": ["promoted", "myskill"]}

def check(name, cond, detail=""):
    global _fails
    if not cond:
        _fails += 1
    print(f"[{'PASS' if cond else 'FAIL'}] {name}" + (f" -- {detail}" if detail else ""))

class _Pipe:
    """An agent-pipe on loopback: answers each run with the next scripted
    envelope, then keeps giving the last one, and records what was asked."""

    def __init__(self, outcomes):
        self.asked = []
        pipe = self

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                body = self.rfile.read(int(self.headers["Content-Length"]))
                pipe.asked.append((self.path, json.loads(body)))
                out = outcomes[min(len(pipe.asked), len(outcomes)) - 1]
                raw = json.dumps(out).encode()
                failed = isinstance(out, dict) and not out["success"]
                self.send_response(422 if failed else 200)
                self.send_header("Content-Length", str(len(raw)))
                self.end_headers()
                self.wfile.write(raw)

            def log_message(self, *args):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/v1"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()

def _promote(url, *extra, gate="1", k="3", dgm="5"):
    """Promote `myskill`; returns the exit code, stderr and what mios-db got."""
    with tempfile.TemporaryDirectory() as tmp:
        db, log = os.path.join(tmp, "mios-db"), os.path.join(tmp, "log")
        with open(db, "w", encoding="utf-8") as f:
            f.write(f"#!/bin/sh\ncat >> '{log}'\necho >> '{log}'\n")
        os.chmod(db, 0o755)
        env = {**os.environ, "MIOS_DB_BIN": db, "MIOS_AGENT_PIPE_ENDPOINT": url,
               "MIOS_RELIABILITY_GATE_ENABLED": gate,
               "MIOS_RELIABILITY_PASS_AND_K_COUNT": k,
               "MIOS_RELIABILITY_PASS_AND_K_DGM_COUNT": dgm}
        r = subprocess.run([_MIOSD, "mios-skills", "promote", "myskill", *extra],
                           env=env, capture_output=True, text=True, timeout=60)
        if r.returncode == 127:
            print(f"NOT RUN: {r.stderr.strip()}")
            sys.exit(77)
        sent = []
        if os.path.exists(log):
            with open(log, encoding="utf-8") as f:
                sent = [json.loads(line) for line in f if line.strip()]
        return r.returncode, r.stderr, sent

def _against(outcomes, *extra, **settings):
    pipe = _Pipe(outcomes)
    try:
        return (*_promote(pipe.url, *extra, **settings), pipe.asked)
    finally:
        pipe.close()

def t_run_ok():
    for name, envelope, passes in (
            ("success + clean steps -> True", OK, True),
            ("success false -> False", FAILED, False),
            ("non-dict -> False", None, False),
            ("firewall_blocked step -> False",
             {"success": True, "steps": [{"success": True, "firewall_blocked": True}]}, False),
            ("hitl_blocked step -> False",
             {"success": True, "steps": [{"success": True, "hitl_blocked": True}]}, False)):
        rc, err, sent, asked = _against([envelope], k="1")
        good = (rc, sent) == ((0, [FLIP]) if passes else (1, []))
        check(f"run_ok: {name}", good and len(asked) == 1, err.strip())

def t_unreachable():
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    rc, err, sent = _promote(f"http://127.0.0.1:{port}/v1")
    check("gate unreachable -> fail-closed",
          rc == 1 and not sent and "FAIL (0/3 succeeded, required 3/3)" in err, err.strip())

def t_promote_gate_off():
    rc, err, sent, asked = _against([FAILED], gate="false")
    check("gate off: promotes (status flipped)", rc == 0 and sent == [FLIP], err.strip())
    check("gate off: NO replay", asked == [])

def t_promote_gate_on_pass():
    rc, err, sent, asked = _against([OK], "--param", "a=b")
    check("gate on + 3/3: promoted", rc == 0 and sent == [FLIP])
    check("gate 3/3 message", "PASS (3/3 succeeded, required 3/3)" in err, err.strip())
    check("gate on: replayed exactly pass_and_k_count times",
          asked == [("/skills/run", {"name": "myskill", "params": {"a": "b"}})] * 3, str(asked))

def t_promote_gate_on_veto():
    for outcomes in ([OK, FAILED, OK], [OK, OK, FAILED]):
        rc, err, sent, _ = _against(outcomes)
        check("gate on + 2/3: NOT promoted (nonzero rc)", rc == 1)
        check("gate 2/3 message", "FAIL (2/3 succeeded, required 3/3)" in err, err.strip())
        check("gate on + veto: status never flipped", sent == [])

def t_promote_dgm_count():
    rc, _, sent, asked = _against([OK], "--dgm")
    check("gate on + --dgm: uses pass_and_k_dgm_count replays",
          rc == 0 and sent == [FLIP] and len(asked) == 5, f"calls={len(asked)}")

def main():
    t_run_ok()
    t_unreachable()
    t_promote_gate_off()
    t_promote_gate_on_pass()
    t_promote_gate_on_veto()
    t_promote_dgm_count()
    print(f"\n{'ok' if _fails == 0 else str(_fails) + ' FAILED'}")
    return 1 if _fails else 0

if __name__ == "__main__":
    sys.exit(main())
