#!/usr/bin/env python3
# AI-hint: A bare-metal `device` host is offered tmux-os over the terminal transport: the entry AND the transport both list the role (miosd offers a row only when both do), a role in neither list is refused, and the generated projections (globals.sh, globals.ps1, env-baseline.txt, configurator mios.html) agree with mios.toml for the transports and entries tables.
# AI-related: usr/share/mios/mios.toml [[remote.sessions.transports]] [[remote.sessions.entries]], src/mios-rs/miosd/src/remote_sessions.rs (Catalogue::offered), automation/lib/globals.sh, automation/lib/globals.ps1, usr/share/mios/reference/env-baseline.txt, usr/share/mios/configurator/mios.html
import re, sys, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
cat = tomllib.loads((ROOT / 'usr/share/mios/mios.toml').read_text())['remote']['sessions']
entries = {e['id']: e for e in cat['entries']}
transports = {t['id']: t for t in cat['transports']}
res = []


def check(name, ok):
    res.append(bool(ok))
    print(f"{'PASS' if ok else 'FAIL'} {name}", flush=True)


def offered(role, entry, transport):
    # Catalogue::offered: the transport is listed by the entry and the role is in BOTH role lists.
    e, t = entries[entry], transports[transport]
    return transport in e['transports'] and role in e['roles'] and role in t['roles']


check('device is offered tmux-os over terminal', offered('device', 'tmux-os', 'terminal'))
check('tmux-os entry lists device', 'device' in entries['tmux-os']['roles'])
check('terminal transport lists device', 'device' in transports['terminal']['roles'])
for role in ('blade', 'dev', 'node', 'windows'):
    check(f'{role} still offered tmux-os over terminal', offered(role, 'tmux-os', 'terminal'))
check('a role in neither list is refused', not offered('nonesuch', 'tmux-os', 'terminal'))
check('a role only in the entry is refused (transport gate)',
      not offered('device', 'tmux-os', 'terminal') or 'device' in transports['terminal']['roles'])
check('device is not offered a graphical session (owns no display claim)', not offered('device', 'mios', 'rdp'))


def rows(text):
    """id -> roles of each row of a projected inline-table list ({ k = v, .. },{ .. }; keys sorted,
    so id is not always first). Split per row: notes carry braces, so the list is not parsed as one TOML value."""
    out = {}
    for seg in re.split(r'(?<=\}),\s*(?=\{ )', text):
        m = re.search(r'\bid = "([^"]+)"', seg)
        r = re.search(r'\broles = \[([^\]]*)\]', seg)
        if m and r:
            out[m.group(1)] = re.findall(r'"([^"]+)"', r.group(1))
    return out


def projected(path, name):
    """The rows of one projected variable: its own line, plus the next when the value starts there (globals.ps1)."""
    lines = (ROOT / path).read_text().split('\n')
    for i, line in enumerate(lines):
        if re.search(r'MIOS_REMOTE_SESSIONS_' + name + r'\b', line) and ('{ ' in line or '{ ' in lines[i + 1]):
            return rows(line if '{ ' in line else lines[i + 1])
    return None


for path in ('automation/lib/globals.sh', 'automation/lib/globals.ps1', 'usr/share/mios/reference/env-baseline.txt'):
    for name, table in (('TRANSPORTS', transports), ('ENTRIES', entries)):
        got = projected(path, name)
        check(f'{path} {name} roles match mios.toml', got is not None and got == {k: v['roles'] for k, v in table.items()})

html = (ROOT / 'usr/share/mios/configurator/mios.html').read_text()
for name, table in (('transports', transports), ('entries', entries)):
    block = re.search(name + r' = \[\n(.*?)\n\]', html[html.index('[remote.sessions]'):], re.S)
    got = rows(block.group(1)) if block else None
    check(f'configurator mios.html {name} roles match mios.toml', got == {k: v['roles'] for k, v in table.items()})

print(f'{sum(res)} of {len(res)}')
sys.exit(0 if all(res) else 1)
