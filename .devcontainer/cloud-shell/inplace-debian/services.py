#!/usr/bin/env python3
# AI-hint: Start/stop only recorded development smoke services, bound to loopback.
"""Start/stop only recorded development smoke services, bound to loopback."""
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import time
import tomllib
import urllib.request

P = Path('/workspace/mios-inplace-dev')
R = Path('/workspace/MiOS')
record = P/'owned-services.json'
boot_id = Path('/proc/sys/kernel/random/boot_id').read_text().strip()
ports = tomllib.loads((R/'usr/share/mios/mios.toml').read_text())['ports']

def starttime(pid):
    try: return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[19]
    except (FileNotFoundError, ProcessLookupError): return None

data = json.loads(record.read_text()) if record.exists() else {}
def owned(v):
    return v.get('boot_id') == boot_id and starttime(v['pid']) == v['starttime']

if sys.argv[1:] == ['stop']:
    for name, v in data.items():
        if owned(v):
            os.killpg(v['pid'], signal.SIGTERM)
            print('Stopped owned service', name)
    record.write_text('{}\n')
    raise SystemExit(0)

commands = {
 'ide': ([str(P/'bin/code-server'), '--bind-addr', f'127.0.0.1:{ports["code_server"]}', '--disable-telemetry', '--disable-update-check', '--user-data-dir', str(P/'data/code-server'), '--extensions-dir', str(P/'data/extensions'), str(R)], ports['code_server'], '/healthz'),
 'agent-pipe': ([str(P/'env'), str(P/'venv/bin/python'), '-m', 'uvicorn', 'server:app', '--host', '127.0.0.1', '--port', str(ports['agent_pipe']), '--lifespan', 'off'], ports['agent_pipe'], '/v1/models'),
}
if sys.argv[1:] not in (['start'], ['check']): raise SystemExit('usage: services.py start|check|stop')
for name, (argv, port, endpoint) in commands.items():
    if sys.argv[1] == 'start' and not (name in data and owned(data[name])):
        with socket.socket() as test:
            try: test.bind(('127.0.0.1', port))
            except OSError: raise SystemExit(f'Port {port} already used; no takeover')
        env = dict(os.environ)
        env['PYTHONPATH'] = f'{R}/usr/lib/mios:{R}/usr/lib/mios/agent-pipe'
        env['PYTHONDONTWRITEBYTECODE'] = '1'
        with (P/'logs'/f'{name}.log').open('ab') as log:
            proc = subprocess.Popen(argv, cwd=R/'usr/lib/mios/agent-pipe' if name == 'agent-pipe' else R, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log, start_new_session=True)
        data[name] = {'pid': proc.pid, 'starttime': starttime(proc.pid), 'boot_id': boot_id, 'port': port}
        record.write_text(json.dumps(data, indent=2)+'\n')
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    for attempt in range(30):
        try:
            with opener.open(f'http://127.0.0.1:{port}{endpoint}', timeout=2) as res:
                body = json.load(res)
                if name == 'agent-pipe': assert isinstance(body.get('data'), list)
                elif name == 'ide': assert body.get('status') in ['alive', 'expired']
                else: assert body.get('status') == 'ok'
                print(name, endpoint, res.status, 'validated')
                break
        except Exception:
            if attempt == 29: raise
            time.sleep(0.5)
