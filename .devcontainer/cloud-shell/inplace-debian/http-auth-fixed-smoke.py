#!/usr/bin/env python3
# AI-hint: Actual authenticated MCP HTTP smoke; an ephemeral loopback fixture only.
"""Actual authenticated MCP HTTP smoke; an ephemeral loopback fixture only."""
import asyncio
import http.client
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import time
from mcp import Client

P=Path('/workspace/mios-inplace-dev')
with socket.socket() as reserve:
    reserve.bind(('127.0.0.1',0));port=reserve.getsockname()[1]
result={}
with (P/'logs/http-auth-fixed-smoke.log').open('ab') as log:
    proc=subprocess.Popen([str(P/'bin/mios-mcp-server'),'--tmux-only','--http','--host','127.0.0.1','--port',str(port)],stdin=subprocess.DEVNULL,stdout=log,stderr=log,start_new_session=True)

def request(path, headers=None):
    conn=http.client.HTTPConnection('127.0.0.1',port,timeout=5)
    try:
        conn.request('GET',path,headers=headers or {});res=conn.getresponse();res.read();return res.status
    finally:conn.close()

async def smoke():
    async with Client(f'http://127.0.0.1:{port}/mcp',read_timeout_seconds=30) as client:
        tools=await client.list_tools()
        assert 'mios_tmux_session_open' in [t.name for t in tools.tools]
        result['http_tools_list_count']=len(tools.tools)
        opened=await client.call_tool('mios_tmux_session_open',{})
        # Keep the generated terminal capability private and only in memory.
        data=opened.structured_content
        if data is None:
            data=json.loads(next(c.text for c in opened.content if getattr(c,'text',None)))
        session=data['session']
        try:
            response=await client.call_tool('mios_tmux_execute_command',{'session':session,'slot':1,'command':"printf 'mios-http-owner-ok\\n'",'timeoutSeconds':10})
            assert not response.is_error
            assert 'mios-http-owner-ok' in response.model_dump_json()
            result['private_terminal_marker']=True
        finally:
            closed=await client.call_tool('mios_tmux_session_close',{'session':session})
            assert not closed.is_error
        result['terminal_session_closed']=True

try:
    for attempt in range(50):
        if proc.poll() is not None:raise RuntimeError('MCP fixture exited')
        try:
            result['health_status']=request('/health');break
        except ConnectionError:time.sleep(0.1)
    assert result['health_status']==200
    result['forged_protocol_session_status']=request('/mcp',{'Mcp-Session-Id':'not-a-valid-session'})
    assert result['forged_protocol_session_status']==404
    asyncio.run(smoke())
finally:
    if proc.poll() is None:
        os.killpg(proc.pid,signal.SIGTERM)
        try:proc.wait(timeout=5)
        except subprocess.TimeoutExpired:os.killpg(proc.pid,signal.SIGKILL);proc.wait()
    result['fixture_stopped']=proc.poll() is not None
(P/'http-auth-fixed-result.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps(result,indent=2))
