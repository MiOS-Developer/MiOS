#!/usr/bin/env python3
# AI-hint: No-clobber registration of a scoped, user-owned MiOS development overlay.
"""No-clobber registration of a scoped, user-owned MiOS development overlay."""
import hashlib
import json
import os
import pwd
from pathlib import Path
import shlex
import sys
import tomllib

P = Path('/workspace/mios-inplace-dev')
R = Path('/workspace/MiOS')
M = P / 'manifest.json'
data = json.loads(M.read_text()) if M.exists() else {'schema': 1, 'entries': [], 'conflicts': []}
known = {e['path']: e for e in data['entries']}

def parent_check(path):
    for parent in Path(path).parents:
        if parent.is_symlink():
            raise SystemExit('Refusing write beneath symlink ancestor: ' + str(parent))

def save():
    tmp = M.with_suffix('.tmp')
    tmp.write_text(json.dumps(data, indent=2) + '\n')
    tmp.replace(M)

def link(path, target):
    path, target = Path(path), str(target)
    parent_check(path)
    if os.path.lexists(path):
        if str(path) in known and path.is_symlink() and os.readlink(path) == target:
            return
        data['conflicts'].append(str(path)); save(); return
    path.parent.mkdir(parents=True, exist_ok=True)
    path.symlink_to(target)
    data['entries'].append({'path': str(path), 'kind': 'symlink', 'target': target}); save()

def file(path, contents):
    path = Path(path)
    parent_check(path)
    digest = hashlib.sha256(contents.encode()).hexdigest()
    if os.path.lexists(path):
        if str(path) in known and not path.is_symlink() and hashlib.sha256(path.read_bytes()).hexdigest() == digest:
            return
        if str(path) in known and known[str(path)]['kind'] == 'file' and not path.is_symlink() and hashlib.sha256(path.read_bytes()).hexdigest() == known[str(path)]['sha256']:
            path.write_text(contents)
            known[str(path)]['sha256'] = digest
            save(); return
        data['conflicts'].append(str(path)); save(); return
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open('x') as out:
        out.write(contents)
    path.chmod(0o755)
    data['entries'].append({'path': str(path), 'kind': 'file', 'sha256': digest}); save()

if sys.argv[1:] == ['rollback']:
    retained = []
    for e in reversed(data['entries']):
        path = Path(e['path'])
        if not os.path.lexists(path): continue
        same = (path.is_symlink() and os.readlink(path) == e.get('target')) if e['kind'] == 'symlink' else (
            path.is_file() and not path.is_symlink() and hashlib.sha256(path.read_bytes()).hexdigest() == e['sha256'])
        if same: path.unlink()
        else: retained.append(e)
    data['entries'] = list(reversed(retained)); save()
    print('Registration rollback complete; changed files retained:', len(retained))
    print('Dependencies, build outputs and evidence retained under', P)
    raise SystemExit(bool(retained))

if sys.argv[1:] not in (['stage'], ['register']):
    raise SystemExit('usage: manage.py stage|register|rollback')

# Scoped vendor tier: no /etc, /var or /usr on the host is modified.
for tree in ['usr/share/mios', 'usr/libexec/mios', 'usr/bin', 'usr/share/doc/mios', 'usr/share/fonts']:
    if not (R/tree).exists(): continue
    link(P / 'overlay' / tree, R / tree)
for child in (R / 'usr/lib/mios').iterdir():
    if child.name in ['agents', 'mcp']: continue
    link(P / 'overlay/usr/lib/mios' / child.name, child)
for runtime in ['agents', 'mcp']:
    link(P / 'overlay/usr/lib/mios' / runtime / '.venv', P / 'venv')

env = f'''#!/bin/sh
export MIOS_ROOT={R}
export MIOS_TOML_ROOT={R}
export MIOS_VENDOR_TOML={R}/usr/share/mios/mios.toml
export MIOS_HOST_TOML={P}/config/mios/mios.toml
export MIOS_USER_TOML={P}/config/mios/user.toml
export XDG_CONFIG_HOME={P}/config
export XDG_STATE_HOME={P}/state
export XDG_DATA_HOME={P}/data
export XDG_CACHE_HOME={P}/cache
export MIOS_A2A_TAILNET_DISCOVER=0
export MIOS_MCP_TAILNET_DISCOVER=0
export MIOS_MCP_STATE_DIR={P}/state/mcp
export MIOS_TMUX_RUNTIME_DIR={P}/run/tmux
export MIOS_TMUX_MCP_BINARY={P}/native/tmux-mcp
export MIOS_GEN={P}/native/mios-gen
export MIOS_NATIVE_BIN_DIR={P}/native
export RUSTUP_HOME={P}/rustup
export CARGO_HOME={P}/cargo
export LD_LIBRARY_PATH={P}/debian/usr/lib/x86_64-linux-gnu${{LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}}
export PATH={P}/bin:{P}/native:{P}/cargo/bin:{P}/debian/usr/bin:$PATH
exec "$@"
'''
file(P / 'env', env)
file(P / 'config/mios/mios.toml', '[identity]\nusername = '+json.dumps(pwd.getpwuid(os.getuid()).pw_name)+'\n\n[workspace]\nroot = "/workspace"\n')
candidate = P/'config/opencode-generated.candidate'
if candidate.exists(): file(P/'config/opencode-projected.json', candidate.read_text())
settings = R/'.dotfiles/vscode/settings.json'
if settings.is_file(): file(P/'data/code-server/User/settings.json', settings.read_text())
theme = R/'usr/share/mios/extensions/mios-theme-mobile'
if theme.is_dir(): link(P/'data/extensions/mios-theme-mobile', theme)
ide = tomllib.loads((R/'usr/share/mios/mios.toml').read_text())['build']['pins']['code_server']['version']
commands = {
    'mios': [str(P/'native/mios-agent-relay'), 'run', 'mios'],
    'mios-toml-get': [str(P/'venv/bin/python'), str(R/'usr/libexec/mios/mios-toml-get')],
    'mios-mcp-server': [str(P/'native/mios-agent-relay'), 'run', 'mios-mcp-server'],
    'mios-agent-pipe-dev': ['bash', str(R/'.devcontainer/mios-agent-pipe-dev')],
    'tmux': [str(P/'debian/usr/bin/tmux')],
    'code-server': [str(P/f'ide/code-server-{ide}-linux-amd64/bin/code-server')],
    'rustc': [str(P/'cargo/bin/rustc')],
    'cargo': [str(P/'cargo/bin/cargo')],
    'opencode': ['env', 'OPENCODE_CONFIG='+str(P/'config/opencode-projected.json'), str(P/'node/node_modules/opencode-linux-x64/bin/opencode')],
}
for b in (P/'native').glob('*'):
    if b.is_file() and os.access(b, os.X_OK): commands[b.name] = [str(b)]
for name, argv in commands.items():
    file(P/'bin'/name, '#!/bin/sh\nexec '+shlex.quote(str(P/'env'))+' '+shlex.join(argv)+' "$@"\n')
    if sys.argv[1] == 'register': link(Path.home()/'.local/bin'/name, P/'bin'/name)
print('Recorded entries:', len(data['entries']), 'conflicts:', len(data['conflicts']))
if data['conflicts']: raise SystemExit(2)
