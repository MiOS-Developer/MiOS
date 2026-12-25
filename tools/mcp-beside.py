#!/usr/bin/env python3
# AI-hint: Side-by-side typed parity and benchmark harness for Python vs Rust MCP servers (MCP-BESIDE-PARITY).
# AI-doc: usr/share/doc/mios/manual/tests.md
"""Ask the installed Python MCP server and the Rust one the same read-only questions and compare them.

usage: python3 tools/mcp-beside.py [--rust ./mios-agent-relay] [--python "/usr/lib/mios/mcp/.venv/bin/python3 /usr/libexec/mios/mios-mcp-server"]
Starts each server as a child over stdin/stdout, so no port, unit or agent config is touched.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import select
import shlex
import statistics
import subprocess
import sys
import time
from typing import Any, Dict, List, Optional, Tuple

# Each entry is (method, params, expected_outcome) where expected_outcome is
# "success" (requires JSON-RPC result with isError != True) or
# "error" (requires JSON-RPC error or MCP result.isError == True).
ASK = [
    ("tools/list", {}, "success"),
    ("resources/list", {}, "success"),
    ("resources/templates/list", {}, "success"),
    ("prompts/list", {}, "success"),
    ("tools/call", {"name": "mios_agent_list", "arguments": {}}, "success"),
    ("tools/call", {"name": "mios_agent_status", "arguments": {}}, "success"),
    ("tools/call", {"name": "tool_search", "arguments": {"query": "window"}}, "success"),
    ("tools/call", {"name": "no_such_tool", "arguments": {}}, "error"),
    ("tools/call", {"name": "mios_agent_probe", "arguments": {}}, "success"),
    ("no/such/method", {}, "error"),
]

# Volatile fields normalized by name ONLY (never global decimal masking).
VOLATILE_KEYS = frozenset({
    "created",
    "created_at",
    "duration_ms",
    "elapsed",
    "elapsed_ms",
    "generation",
    "last_heartbeat",
    "last_seen",
    "latency_ms",
    "pid",
    "ppid",
    "request_id",
    "session_id",
    "started_at",
    "timestamp",
    "trace_id",
    "updated",
    "updated_at",
    "uptime",
    "uptime_s",
    "uptime_sec",
    "uptime_seconds",
    "uuid",
})

# Only ISO-8601 timestamps and UUIDs inside string values are normalized;
# bare decimal numbers (e.g. 0.25 vs 9.75) are NEVER masked.
STRING_VOLATILE_RE = re.compile(
    r"\d{4}-\d\d-\d\d[T ][\d:.]+(?:Z|[+-]\d\d:\d\d)?|"
    r"\b[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}\b"
)

TRANSPORT_FAILURE_KEYS = frozenset({
    "__transport_error__",
    "not JSON on stdout",
    "server ended",
    "no answer within seconds",
})


def is_transport_failure(answer: Any) -> bool:
    """Return True if `answer` is a transport-failure sentinel rather than a JSON-RPC reply."""
    return isinstance(answer, dict) and any(k in answer for k in TRANSPORT_FAILURE_KEYS)


def _normalize_string(value: str) -> Any:
    stripped = value.strip()
    if (stripped.startswith("{") and stripped.endswith("}")) or (
        stripped.startswith("[") and stripped.endswith("]")
    ):
        try:
            parsed = json.loads(stripped)
            return normalize_value(parsed)
        except ValueError:
            pass
    return STRING_VOLATILE_RE.sub("<volatile>", value)


def normalize_value(value: Any, key: Optional[str] = None) -> Any:
    """Recursively normalize a JSON value for typed parity comparison.

    - Named volatile keys are normalized to '<volatile>'.
    - Numeric values (int, float) and booleans retain exact types and values.
    - Strings only normalize ISO-8601 timestamps and UUIDs (never bare decimals).
    """
    if key is not None and key in VOLATILE_KEYS:
        return "<volatile>"
    if isinstance(value, dict):
        return {k: normalize_value(v, key=k) for k, v in sorted(value.items())}
    if isinstance(value, list):
        return [normalize_value(item) for item in value]
    if isinstance(value, str):
        return _normalize_string(value)
    return value


def typed_equal(a: Any, b: Any) -> bool:
    """Strict typed JSON equality (bool != int, 0.25 != 9.75, '1' != 1)."""
    if type(a) is not type(b):
        return False
    if isinstance(a, dict):
        if a.keys() != b.keys():
            return False
        return all(typed_equal(a[k], b[k]) for k in a)
    if isinstance(a, list):
        if len(a) != len(b):
            return False
        return all(typed_equal(x, y) for x, y in zip(a, b))
    return a == b


def is_error_reply(answer: Any) -> bool:
    """Return True if `answer` is a JSON-RPC error or an MCP tool error (result.isError == True)."""
    if not isinstance(answer, dict):
        return False
    if "error" in answer:
        return True
    result = answer.get("result")
    return isinstance(result, dict) and result.get("isError") is True


def satisfies_contract(answer: Any, expected: str) -> bool:
    """Verify `answer` satisfies its per-method expected outcome ('success' or 'error')."""
    if is_transport_failure(answer):
        return False
    if expected == "success":
        return isinstance(answer, dict) and "result" in answer and not is_error_reply(answer)
    if expected == "error":
        return is_error_reply(answer)
    return False


def compare_pair(
    python_answer: Any,
    rust_answer: Any,
    expected: str = "success",
) -> Tuple[bool, str]:
    """Compare a Python/Rust answer pair with per-method contracts, typed parity,
    and independent transport-failure rejection.

    - Matching transport-failure sentinels are NEVER accepted as parity.
    - Matching JSON-RPC errors (or MCP isError=True) on required-success methods are rejected.
    - Equal success replies on expected-negative methods are rejected.
    """
    if is_transport_failure(python_answer) or is_transport_failure(rust_answer):
        return False, "transport_failure"
    if expected == "success":
        if not satisfies_contract(python_answer, "success") or not satisfies_contract(rust_answer, "success"):
            return False, "unexpected_error"
    elif expected == "error":
        if not satisfies_contract(python_answer, "error") or not satisfies_contract(rust_answer, "error"):
            return False, "unexpected_success"
    else:
        return False, "invalid_contract"
    norm_py = normalize_value(python_answer)
    norm_rs = normalize_value(rust_answer)
    if typed_equal(norm_py, norm_rs):
        return True, "same"
    return False, "differs"


def sample_pss_mb(pid: int) -> float:
    """Memory of the process and its children, in MB (Pss)."""
    total, todo = 0, [pid]
    while todo:
        p = todo.pop()
        try:
            with open(f"/proc/{p}/task/{p}/children", encoding="utf-8") as fh:
                todo += [int(c) for c in fh.read().split()]
            with open(f"/proc/{p}/smaps_rollup", encoding="utf-8") as fh:
                text = fh.read()
        except OSError:
            continue
        match = re.search(r"^Pss:\s+(\d+)", text, re.M)
        if match:
            total += int(match.group(1))
    return round(total / 1024, 1)


def summarize_pss(samples: List[float]) -> Dict[str, Any]:
    """Summarize multi-sample PSS measurements."""
    if not samples:
        return {"count": 0, "median_mb": 0.0, "max_mb": 0.0, "samples_mb": []}
    return {
        "count": len(samples),
        "median_mb": round(statistics.median(samples), 1),
        "max_mb": round(max(samples), 1),
        "samples_mb": list(samples),
    }


class Server:
    def __init__(self, command: List[str]):
        self.started = time.monotonic()
        self.errors = open(
            os.path.join(os.getcwd(), "mcp-stderr-%s.txt" % os.path.basename(command[0])),
            "wb",
        )
        self.child = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self.errors,
        )
        self.buffer, self.next = b"", 0

    def send(self, message: Dict[str, Any]) -> None:
        assert self.child.stdin is not None
        self.child.stdin.write(json.dumps(dict(message, jsonrpc="2.0")).encode() + b"\n")
        self.child.stdin.flush()

    def ask(self, method: str, params: Dict[str, Any], limit: float = 60.0) -> Dict[str, Any]:
        assert self.child.stdout is not None
        self.next += 1
        self.send({"id": self.next, "method": method, "params": params})
        end = time.monotonic() + limit
        while time.monotonic() < end:
            while b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                try:
                    reply = json.loads(line)
                except ValueError:
                    return {
                        "__transport_error__": "not_json",
                        "not JSON on stdout": line.decode(errors="replace"),
                    }
                if reply.get("id") == self.next and "method" not in reply:
                    reply.pop("id")
                    return reply
            if select.select([self.child.stdout], [], [], 1)[0]:
                more = os.read(self.child.stdout.fileno(), 1 << 20)
                if not more:
                    return {
                        "__transport_error__": "server_ended",
                        "server ended": self.child.wait(),
                    }
                self.buffer += more
        return {
            "__transport_error__": "timeout",
            "no answer within seconds": limit,
        }


def run(command: List[str]) -> Dict[str, Any]:
    server = Server(command)
    answers: List[Dict[str, Any]] = []
    pss_samples: List[float] = []

    hello = {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "beside", "version": "1"},
    }
    t_init_start = time.monotonic()
    answers.append(server.ask("initialize", hello))
    initialize_s = round(time.monotonic() - t_init_start, 4)
    pss_samples.append(sample_pss_mb(server.child.pid))

    server.send({"method": "notifications/initialized"})

    first_tool_s: Optional[float] = None
    for method, params, expected in ASK:
        t0 = time.monotonic()
        ans = server.ask(method, params)
        dt = round(time.monotonic() - t0, 4)
        if (
            first_tool_s is None
            and method == "tools/call"
            and expected == "success"
            and satisfies_contract(ans, "success")
        ):
            first_tool_s = dt
        answers.append(ans)
        pss_samples.append(sample_pss_mb(server.child.pid))

    pss_samples.append(sample_pss_mb(server.child.pid))
    try:
        with open(f"/proc/{server.child.pid}/stat", encoding="utf-8") as fh:
            ticks = (
                sum(int(x) for x in fh.read().rsplit(")", 1)[1].split()[11:15])
                if server.child.poll() is None
                else 0
            )
    except OSError:
        ticks = 0

    if server.child.stdin is not None:
        server.child.stdin.close()
    try:
        server.child.wait(10)
        ended = "closed by itself"
    except subprocess.TimeoutExpired:
        server.child.terminate()
        ended = "had to be stopped"
    finally:
        server.errors.close()

    return {
        "answers": answers,
        "initialize_s": initialize_s,
        "first_tool_s": first_tool_s,
        "pss": summarize_pss(pss_samples),
        "cpu_s": round(ticks / os.sysconf("SC_CLK_TCK"), 4),
        "ended": ended,
    }


def render_normalized(answer: Any) -> str:
    return json.dumps(normalize_value(answer), indent=1, sort_keys=True, ensure_ascii=False)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--rust", default="./mios-agent-relay")
    parser.add_argument(
        "--python",
        default="/usr/lib/mios/mcp/.venv/bin/python3 /usr/libexec/mios/mios-mcp-server",
    )
    args = parser.parse_args()
    sides = {
        "python": shlex.split(args.python),
        "rust": [os.path.abspath(args.rust), "run", "mios-mcp-server"],
    }
    got = {}
    for side, command in sides.items():
        got[side] = run(command)
        m = got[side]
        pss = m["pss"]
        first_tool = f"{m['first_tool_s']:.4f} s" if m["first_tool_s"] is not None else "n/a"
        print(
            f"{side:7} init {m['initialize_s']:.4f} s, first_tool {first_tool}, "
            f"PSS median {pss['median_mb']} MB / max {pss['max_mb']} MB (n={pss['count']}), "
            f"CPU {m['cpu_s']:.2f} s, {m['ended']}"
        )

    different = 0
    for i, (method, params, expected) in enumerate([("initialize", {}, "success")] + ASK):
        py_ans = got["python"]["answers"][i]
        rs_ans = got["rust"]["answers"][i]
        same, reason = compare_pair(py_ans, rs_ans, expected=expected)
        different += not same
        name = method + (" " + params["name"] if "name" in params else "")
        tag = "same    " if same else (f"FAIL({reason}) ")
        print(tag + name)
        if not same:
            for side, ans in (("python", py_ans), ("rust", rs_ans)):
                with open(f"mcp-{i:02}-{side}.json", "w", encoding="utf-8") as fh:
                    fh.write(render_normalized(ans))
    print(f"{different} of {len(ASK) + 1} answers differ; see mcp-NN-python.json and mcp-NN-rust.json")
    return 1 if different else 0


if __name__ == "__main__":
    sys.exit(main())
