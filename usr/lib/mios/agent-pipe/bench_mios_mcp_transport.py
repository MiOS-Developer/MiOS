#!/usr/bin/env python3
# AI-hint: Measure warm MCP adapter latency or compare read-only Python and Rust stdio replies.
"""Default to the offline simulated SDK baseline. With --beside, start the two
specified local servers and compare replies, timing, memory and CPU. No raw
replies or server logs are persisted.
"""
from __future__ import annotations

import argparse
import asyncio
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


class FixtureSDK:
    async def call_tool(self, *_args, **_kwargs):
        await asyncio.sleep(0.001)
        return self

    def model_dump(self, **_kwargs):
        return {"content": [], "isError": False}


async def measure(workers, enabled):
    import mios_mcp_transport as transport

    transport._PHASE_METRICS_ENABLED = enabled
    transport._PHASE_METRICS.clear()
    client = transport._McpHttpClient("fixture", "http://fixture.invalid")
    client._inited, client._sdk = True, FixtureSDK()

    async def sample():
        started = time.perf_counter_ns()
        result = await client.call_tool("fixture", {})
        assert "result" in result, result
        return (time.perf_counter_ns() - started) / 1_000_000

    values = []
    for _ in range(10):
        await asyncio.gather(*(sample() for _ in range(workers)))
    for _ in range(100):
        values.extend(await asyncio.gather(*(sample() for _ in range(workers))))
    percentiles = statistics.quantiles(values, n=100, method="inclusive")
    return {"workers": workers, "metrics": enabled, "samples": len(values),
            "p50_ms": percentiles[49], "p95_ms": percentiles[94], "p99_ms": percentiles[98]}


async def baseline():
    print(json.dumps([await measure(n, enabled) for n in (1, 12)
                      for enabled in (False, True)], indent=2))


# Each entry is (method, params, expected_outcome) where expected_outcome is
# "success" (requires JSON-RPC result with isError != True) or
# "error" (RPC or tool error), or "method_missing" (specifically -32601).
ASK = [
    ("tools/list", {}, "success"),
    ("resources/list", {}, "success"),
    ("resources/templates/list", {}, "method_missing"),
    ("prompts/list", {}, "method_missing"),
    ("tools/call", {"name": "mios_agent_list", "arguments": {}}, "success"),
    ("tools/call", {"name": "mios_agent_observe", "arguments": {}}, "success"),
    ("tools/call", {"name": "tool_search", "arguments": {"query": "window"}}, "success"),
    ("tools/call", {"name": "no_such_tool", "arguments": {}}, "error"),
    ("tools/call", {"name": "mios_agent_probe", "arguments": {}}, "error"),  # missing agent_id
    ("no/such/method", {}, "method_missing"),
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
            return json.dumps(normalize_value(parsed), sort_keys=True, separators=(",", ":"))
        except ValueError:
            pass
    return value


def normalize_value(value: Any, key: Optional[str] = None) -> Any:
    """Recursively normalize a JSON value for typed parity comparison.

    - Named volatile keys are normalized to '<volatile>'.
    - Numeric values (int, float) and booleans retain exact types and values.
    - JSON-in-text stays text. Ordinary strings are compared verbatim.
    """
    if key in VOLATILE_KEYS and type(value) in (str, int, float):
        # A schema property named pid is still an object whose shape matters.
        return ("volatile", type(value).__name__)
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
    if isinstance(answer.get("error"), dict):
        return True
    result = answer.get("result")
    return isinstance(result, dict) and result.get("isError") is True


def satisfies_contract(answer: Any, expected: str) -> bool:
    """Verify `answer` satisfies its per-method expected outcome ('success' or 'error')."""
    if is_transport_failure(answer):
        return False
    if expected == "success":
        return (isinstance(answer, dict) and isinstance(answer.get("result"), dict)
                and "error" not in answer and answer["result"].get("isError", False) is False)
    if expected == "error":
        if not is_error_reply(answer) or ("result" in answer) == ("error" in answer):
            return False
        # Both implementations can hit the same missing dependency before
        # validating the requested tool. That is not a successful rejection.
        detail = json.dumps(answer.get("error", answer.get("result"))).lower()
        return not any(marker in detail for marker in (
            "agent-pipe unreachable", "connection refused", "no such file or directory",
            "tmux-mcp unavailable", "timed out",
        ))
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
    elif expected == "method_missing":
        if not all(satisfies_contract(a, "error") and isinstance(a.get("error"), dict)
                   and a["error"].get("code") == -32601
                   for a in (python_answer, rust_answer)):
            return False, "expected_method_not_found"
    elif expected == "error":
        if not satisfies_contract(python_answer, "error") or not satisfies_contract(rust_answer, "error"):
            return False, "unexpected_success" if not any(map(is_error_reply, (python_answer, rust_answer))) else "invalid_rejection"
    else:
        return False, "invalid_contract"
    norm_py = normalize_value(python_answer)
    norm_rs = normalize_value(rust_answer)
    if typed_equal(norm_py, norm_rs):
        return True, "same"
    return False, "differs"


def sample_pss_mb(pid: int) -> float:
    """Process PSS in MiB, including children where procfs exposes them."""
    total, todo = 0, [pid]
    while todo:
        p = todo.pop()
        try:
            with open(f"/proc/{p}/task/{p}/children", encoding="utf-8") as fh:
                todo += [int(c) for c in fh.read().split()]
        except OSError:
            # CONFIG_CHECKPOINT_RESTORE is optional even when smaps is available.
            pass
        try:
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
        self.child = subprocess.Popen(
            command,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
        )
        self.buffer, self.next = b"", 0

    def send(self, message: Dict[str, Any]) -> None:
        assert self.child.stdin is not None
        self.child.stdin.write(json.dumps(dict(message, jsonrpc="2.0")).encode() + b"\n")
        self.child.stdin.flush()

    def ask(self, method: str, params: Dict[str, Any], limit: float = 60.0) -> Dict[str, Any]:
        assert self.child.stdout is not None
        self.next += 1
        try:
            self.send({"id": self.next, "method": method, "params": params})
        except BrokenPipeError:
            return {"__transport_error__": "broken_pipe"}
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
                if not isinstance(reply, dict) or reply.get("jsonrpc") != "2.0":
                    return {"__transport_error__": "invalid_response"}
                if typed_equal(reply.get("id"), self.next) and "method" not in reply:
                    reply.pop("id")
                    return reply
            if select.select([self.child.stdout], [], [], 1)[0]:
                more = os.read(self.child.stdout.fileno(), 1 << 20)
                if not more:
                    return {
                        "__transport_error__": "server_ended",
                        "server ended": self.child.poll(),
                    }
                self.buffer += more
        return {
            "__transport_error__": "timeout",
            "no answer within seconds": limit,
        }


def run(command: List[str]) -> Dict[str, Any]:
    server = Server(command)
    try:
        return measure_server(server)
    finally:
        if server.child.poll() is None:
            server.child.kill()
        server.child.wait()
        if server.child.stdout:
            server.child.stdout.close()
        if server.child.stdin and not server.child.stdin.closed:
            try:
                server.child.stdin.close()
            except BrokenPipeError:
                pass


def measure_server(server: Server) -> Dict[str, Any]:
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

    if satisfies_contract(answers[0], "success"):
        try:
            server.send({"method": "notifications/initialized"})
        except BrokenPipeError:
            answers.append({"__transport_error__": "broken_pipe"})
    else:
        answers.extend([{"__transport_error__": "initialization_failed"}] * len(ASK))

    first_tool_s: Optional[float] = None
    for method, params, expected in ASK:
        if is_transport_failure(answers[-1]):
            answers.extend([answers[-1]] * (1 + len(ASK) - len(answers)))
            break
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
        try:
            server.child.stdin.close()
        except BrokenPipeError:
            pass
    try:
        server.child.wait(10)
        ended = "closed by itself"
    except subprocess.TimeoutExpired:
        server.child.terminate()
        try:
            server.child.wait(2)
        except subprocess.TimeoutExpired:
            server.child.kill()
        ended = "had to be stopped"


    return {
        "answers": answers,
        "initialize_s": initialize_s,
        "first_tool_s": first_tool_s,
        "pss": summarize_pss(pss_samples),
        "cpu_s": round(ticks / os.sysconf("SC_CLK_TCK"), 4),
        "ended": ended,
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--beside", action="store_true", help="compare two local stdio MCP servers")
    parser.add_argument("--rust", default="./mios-agent-relay")
    parser.add_argument(
        "--python",
        default="/usr/lib/mios/mcp/.venv/bin/python3 /usr/libexec/mios/mios-mcp-server",
    )
    args = parser.parse_args()
    if not args.beside:
        asyncio.run(baseline())
        return 0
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
    print(f"{different} of {len(ASK) + 1} comparisons failed")
    return 1 if different else 0


if __name__ == "__main__":
    sys.exit(main())
