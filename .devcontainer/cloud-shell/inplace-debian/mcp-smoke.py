#!/usr/bin/env python3
# AI-hint: Benign stdio MCP readiness: private terminal catalogue, no agent dispatch.
"""Benign stdio MCP readiness: private terminal catalogue, no agent dispatch."""
import asyncio
import json
import os
from pathlib import Path
from mcp import Client, StdioServerParameters

P = Path('/workspace/mios-inplace-dev')
R = Path('/workspace/MiOS')

async def main():
    env = {'PATH': f'{P}/bin:{P}/native:/usr/bin:/bin', 'LANG': 'C.UTF-8',
           'HOME': str(P/'mcp-home'), 'PYTHONDONTWRITEBYTECODE': '1'}
    params = StdioServerParameters(command=str(P/'env'), args=[str(P/'native/mios-agent-relay'), 'run', 'mios-mcp-server', '--tmux-only'], env=env, cwd=str(P))
    async with Client(params, read_timeout_seconds=60) as client:
        result = await client.list_tools()
        names = [t.name for t in result.tools]
        assert 'mios_tmux_execute_command' in names
        print('PASS MCP initialize and tools/list:', len(names), 'tools')
        schemas = {t.name: t.input_schema for t in result.tools}
        (P/'mcp-tool-schemas.json').write_text(json.dumps(schemas, indent=2)+'\n')
        result = await client.call_tool('mios_tmux_execute_command', {'command': "printf 'mios-inplace-smoke-ok\\n'", 'slot': 1, 'timeoutSeconds': 10})
        serialized = result.model_dump_json(by_alias=True)
        (P/'mcp-command-result.json').write_text(serialized+'\n')
        if getattr(result, 'is_error', False) or 'mios-inplace-smoke-ok' not in serialized:
            raise RuntimeError('Private MiOS-MCP terminal command did not return the marker: '+serialized[:1800])
        print('PASS private MiOS tmux command returned the expected marker')
        await client.call_tool('mios_tmux_close_pane', {'slot': 'all'})

asyncio.run(main())
