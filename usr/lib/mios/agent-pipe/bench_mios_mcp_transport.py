#!/usr/bin/env python3
"""Offline MiOS MCP warm adapter baseline with a simulated SDK roundtrip.

Run from agent-pipe with the MCP SDK installed. No services are contacted.
The results do not represent network or production latency.
"""
import asyncio
import json
import statistics
import time

import mios_mcp_transport as transport


class FixtureSDK:
    async def call_tool(self, *_args, **_kwargs):
        await asyncio.sleep(0.001)
        return self

    def model_dump(self, **_kwargs):
        return {"content": [], "isError": False}


async def measure(workers, enabled):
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


async def main():
    print(json.dumps([await measure(n, enabled) for n in (1, 12)
                      for enabled in (False, True)], indent=2))


if __name__ == "__main__":
    asyncio.run(main())
