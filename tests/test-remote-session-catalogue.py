#!/usr/bin/env python3
# AI-hint: SSOT tests for the remote-session catalogue ([remote.sessions]) and the web-terminal logon: every role, transport and entry reference names an SSOT key, each MiOS host offers its IDE (code-server) over its serve route and an ssh tunnel, a guest role can never claim a GPU-encoded stream (the Blade owns the hardware), Windows RDP signs in only with local [identity] accounts and warns before another user, and the bash web terminal opens the remote logon. With a miosd (MIOSD, else a built or installed one) it resolves real targets per transport and proves no credential reaches them.
# AI-related: usr/share/mios/mios.toml [remote.sessions], src/mios-rs/miosd/src/remote_sessions.rs, src/mios-rs/miosd/src/sessions.rs, usr/libexec/mios/mios-ttyd-launch
# Env: MIOSD = the candidate miosd (explicit, otherwise a built or installed one; without any the target checks are reported as not run).
import base64, json, os, subprocess, sys, tempfile, tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DOC = tomllib.loads((ROOT / 'usr/share/mios/mios.toml').read_text())
KINDS = {'rdp', 'vnc', 'sunshine', 'steam', 'guacamole-browser', 'terminal', 'code-server'}
WEB_APPS = {'code-server'}
DISPLAY_KINDS = {'sunshine', 'steam'}
res = []


def check(name, ok, detail=''):
    res.append(bool(ok))
    print(f"{'PASS' if ok else 'FAIL'} {name} {detail}", flush=True)
    return ok


def at(key):
    value = DOC
    for part in key.split('.'):
        if not isinstance(value, dict) or part not in value:
            return None
        value = value[part]
    return value


def local_account(value):
    return isinstance(value, str) and value != '' and all(c.isalnum() or c in '._-' for c in value)


cat = DOC['remote']['sessions']
roles = {r['id']: r for r in cat['roles']}
transports = {t['id']: t for t in cat['transports']}
entries = {e['id']: e for e in cat['entries']}

check('catalogue is enabled with a title', cat.get('enabled') is True and bool(cat.get('title')))
check('transports cover exactly the transport vocabulary', set(transports) == KINDS, sorted(transports))
check('exactly one default role', sum(1 for r in roles.values() if r.get('default')) == 1)
host_tags = set(at('tailscale.services.host_tags') or [])
check('role tags are [tailscale.services].host_tags',
      all(tag in host_tags for r in roles.values() for tag in ([r['tailscale_tag']] if r.get('tailscale_tag') else []) + list(r.get('tailscale_tags') or [])))
check('Blades own displays; MiOS-DEV and hosted nodes do not',
      roles['blade'].get('owns_display') is True and not roles['dev'].get('owns_display')
      and not roles['node'].get('owns_display'))

for tid, t in transports.items():
    check(f'transport {tid}: roles are declared roles', set(t['roles']) | set(t.get('relay_roles', [])) <= set(roles)
          and set(t.get('relay_roles', [])) <= set(t['roles']))
    if t.get('port'):
        check(f'transport {tid}: port names a [ports] key', isinstance(at(f"ports.{t['port']}"), int), t['port'])
    if t.get('route'):
        route = at(f"tailscale.serve.routes.{t['route']}")
        check(f'transport {tid}: route names an https serve route', isinstance(route, dict)
              and route.get('proto') == 'https' and isinstance(at(f"ports.{route.get('upstream')}"), int), t['route'])
    if t.get('provided_by'):
        check(f'transport {tid}: provided_by names a server switch (a table with a boolean enabled)',
              isinstance(at(f"{t['provided_by']}.enabled"), bool), t['provided_by'])
    if tid in DISPLAY_KINDS:
        check(f'transport {tid}: only hardware-owning roles (the Blade owns the hardware)',
              all(roles[r].get('owns_display') for r in t['roles']), t['roles'])
    check(f'transport {tid}: .rdp settings carry no password',
          all('password' not in line.lower() and ':b:' not in line for line in t.get('settings', [])))
guac_route = at(f"tailscale.serve.routes.{at('guacamole.serve_route')}") or {}
check("guacamole browser stream is served through [guacamole]'s https serve route", guac_route.get('proto') == 'https')
# The VNC row is the wayvnc server's: its port and switch are [remote.transports.vnc]'s, never copies.
rt = at('remote.transports') or {}
check('vnc transport dials [remote.transports.vnc] and follows its server switch',
      transports['vnc'].get('port') == rt.get('vnc', {}).get('port')
      and transports['vnc'].get('provided_by') == rt.get('vnc', {}).get('provided_by') and 'enabled' not in transports['vnc'],
      transports['vnc'])

required = {'mios': 'graphical', 'gnome': 'graphical', 'tmux-os': 'terminal', 'windows': 'graphical',
            'windows-admin': 'graphical', 'ide': 'ide', 'options': 'options'}
check('catalogue has the required entries and types', all(entries.get(i, {}).get('type') == k for i, k in required.items()),
      sorted(entries))
for eid, e in entries.items():
    check(f'entry {eid}: roles and transports are declared',
          set(e['roles']) <= set(roles) and set(e.get('transports', [])) <= set(transports))
    if e.get('session_key'):
        check(f'entry {eid}: session_key names a session id', isinstance(at(e['session_key']), str), e['session_key'])
    for key in ('account_key', 'console_key'):
        if e.get(key):
            check(f'entry {eid}: {key} is a local [identity] account, never a Microsoft account',
                  e[key].startswith('identity.') and local_account(at(e[key])), e[key])
    if e.get('account_format'):
        check(f'entry {eid}: account_format places the account without a domain suffix',
              '{account}' in e['account_format'] and '@' not in e['account_format'])

# The entry ids are the session types: the type map's ([remote.sessions].order) and the ones
# Guacamole streams ([guacamole.sessions]), so a browser row opens that <id>@<host> connection.
sessions = {i for i, e in entries.items() if e['type'] not in ('options', 'ide')}
check('entry ids are the session types Guacamole streams', sessions == set(at('guacamole.sessions') or {}),
      sorted(sessions))
check('every type-map session type is an entry', set(at('remote.sessions.order') or []) <= sessions)
mios = entries['mios']
check('MiOS desktop session is the greeter default (Hyprland)', mios.get('session_key') == 'desktop.greeter.default_session')
check('MiOS desktop and GNOME are offered on Blades and MiOS-DEV',
      {'blade', 'dev'} <= set(mios['roles']) and {'blade', 'dev'} <= set(entries['gnome']['roles']))
check('tmux-os is offered on every role', set(entries['tmux-os']['roles']) == set(roles))
console, other = entries['windows'], entries['windows-admin']
check('Windows console stream is the default live-desktop path, RDP as the console user beside it',
      console['transports'][0] in DISPLAY_KINDS and {'guacamole-browser', 'rdp'} <= set(console['transports']))
check('Windows RDP as the console user signs in as <host>\\user without a warning',
      console['account_key'] == 'identity.username' and console['account_format'] == '{host}\\{account}' and not console.get('warning'))
check('Windows RDP as another user signs in as .\\admin and warns about the console session',
      other['account_key'] == 'identity.admin_username' and other['account_format'] == '.\\{account}'
      and '{console}' in other.get('warning', '') and other.get('console_key') == 'identity.username')
check("Windows RDP dials Windows' own listener, the port Guacamole's windows sessions dial",
      console.get('port') == other.get('port') == 'windows_rdp'
      == at('guacamole.sessions.windows.port_key') == at('guacamole.sessions.windows-admin.port_key'))

# No guest role ever reaches a GPU-encoded stream through any entry (offer = one role in both lists).
leaks = [(eid, k, r) for eid, e in entries.items() for k in e.get('transports', []) for r in e['roles']
         if k in DISPLAY_KINDS and r in transports[k]['roles'] and not roles[r].get('owns_display')]
check('no entry offers a display stream on a role without hardware', not leaks, leaks)

# The Moonlight and Steam rows open the streaming launch hints ([streaming.hosts.*]), never a copy.
check('the stream transports launch their [streaming.hosts] hints and copy no port or path',
      transports['sunshine'].get('stream_host') == 'mios-sunshine'
      and transports['steam'].get('stream_host') == 'mios-steam-remote-play'
      and not any(transports[k].get(f) for k in DISPLAY_KINDS for f in ('port', 'path')),
      [transports[k] for k in DISPLAY_KINDS])
check('every stream hint says what a remote terminal does instead (launch_help)',
      all(at(f"streaming.hosts.{transports[k].get('stream_host')}.launch_help") for k in DISPLAY_KINDS))
check('no other transport names a stream host', not any(t.get('stream_host') for k, t in transports.items()
                                                        if k not in DISPLAY_KINDS))

# The IDE row: one per MiOS host, the web app the availability report judges ([remote.sessions].web_apps),
# on the ide-container's own keys, never copies of them.
ide = entries['ide']
web = transports['code-server']
server = rt.get('code-server', {})
route = at(f"tailscale.serve.routes.{web.get('route')}") or {}
check('the ide entry offers only web apps, on every MiOS host role and never a Windows host',
      set(ide['transports']) <= WEB_APPS and set(ide['roles']) == {'blade', 'dev', 'node'}
      and not set(web['roles']) & {'windows'}, ide)
check('web apps are the availability report\'s ([remote.sessions].web_apps -> [remote.transports])',
      set(at('remote.sessions.web_apps') or []) == WEB_APPS and all(at(f'remote.transports.{w}') for w in WEB_APPS))
# The transport names the IDE's unit by reference ([ide].unit, declared once); compared as resolved.
sys.path.insert(0, str(ROOT / 'usr/lib/mios'))
import mios_toml  # noqa: E402
check('the IDE is the ide-container\'s code-server: [units].code_server, [ports].code_server, its serve route',
      server.get('unit') == '${MIOS_IDE_UNIT}'
      and mios_toml.expand_refs(DOC, server.get('unit')) == at('units.code_server') == at('ide.unit') and server.get('port') == web.get('port') == 'code_server'
      and route.get('upstream') == 'code_server' and route.get('proto') == 'https', (server, web.get('route')))
check('the phone client command places the URL and names no credential',
      '{url}' in web.get('client_command', '') and web.get('client_label')
      and not any(w in (web.get('client_command', '') + ide.get('note', '')).lower() for w in ('password', 'secret')))
check('the IDE tunnel signs in over ssh as the [identity] user',
      ide.get('account_key') == 'identity.username' and ide.get('account_format') == '{account}')

check('[terminal.remote_login].web_entry opens the remote logon from the web terminal',
      at('terminal.remote_login.web_entry') is True and at('ttyd.bash_shell') == '')
launch = (ROOT / 'usr/libexec/mios/mios-ttyd-launch').read_text()
check('ttyd bash launcher runs `remote-login web` by default', 'remote-login web --root /' in launch
      and 'MIOS_TERMINAL_REMOTE_LOGIN_WEB_ENTRY' in launch)
check('the authenticated remote logon resolves the selected user default app',
      at('terminal.remote_login.session_command') == ['/usr/libexec/mios/mios-terminal', '--default'])

# The selector's other server references are the serving areas' own keys as well.
check('rdp transport dials the live MiOS desktop ([remote.transports.rdp-live])',
      rt.get('rdp-live', {}).get('port') == transports['rdp']['port'])
check('the gnome entry dials GNOME remote login on its own key ([remote.transports.grd-remote-login], [remote.gnome])',
      entries['gnome'].get('port') == rt.get('grd-remote-login', {}).get('port')
      == at('remote.gnome.port_key') == 'rdp_gnome'
      and rt.get('grd-remote-login', {}).get('provided_by') == 'remote.gnome')
check('terminal transport is sshd, its web terminal ttyd ([remote.transports.ssh|ttyd])',
      transports['terminal']['port'] == rt.get('ssh', {}).get('port')
      and at(f"tailscale.serve.routes.{transports['terminal']['route']}.upstream") == rt.get('ttyd', {}).get('port'))
guac = at('guacamole') or {}
check("guacamole-browser transport copies no route or web path: they are [guacamole]'s",
      not transports['guacamole-browser'].get('route') and not transports['guacamole-browser'].get('path')
      and guac.get('serve_route') and guac.get('url_path') and guac.get('data_source'))


def client_path(session, host):
    """Guacamole's client path of connection <session>@<host> (render-guacamole's form)."""
    cid = base64.b64encode(f"{session}@{host}\0c\0{guac['data_source']}".encode()).decode()
    cid = cid.replace('+', '%2B').replace('/', '%2F').replace('=', '%3D')
    return f"{guac['url_path'].rstrip('/')}/#/client/{cid}"
check('every desktop session type of [remote.sessions].order is one Guacamole streams',
      set(at('remote.sessions.order') or []) <= set(at('guacamole.sessions') or {}))


def candidate():
    explicit = os.environ.get('MIOSD')
    if explicit:
        return explicit  # An explicit missing candidate fails; never silently run another binary.
    for path in (ROOT / 'src/mios-rs/target/release/miosd', ROOT / 'src/mios-rs/target/debug/miosd',
                 ROOT / 'tools/native/target/x86_64-unknown-linux-musl/release/miosd', Path('/usr/bin/miosd')):
        if path.is_file() and os.access(path, os.X_OK):
            return str(path)
    return ''


MIOSD = candidate()
why = 'no miosd (set MIOSD or build src/mios-rs)'
if MIOSD and not os.environ.get('MIOSD') and subprocess.run([MIOSD, 'remote-session', '--help'],
                                                             capture_output=True).returncode != 0:
    why, MIOSD = f'{MIOSD} predates `miosd remote-session` (set MIOSD to the candidate)', ''
if not MIOSD:
    print(f'NOT RUN target resolution: {why}')
else:
    with tempfile.TemporaryDirectory() as home:
        # Hermetic: the tree's tiers only. A login shell's MIOS_TOML/MIOS_VENDOR_TOML would point
        # the resolver at the installed vendor file instead of this tree.
        env = {k: v for k, v in os.environ.items() if not k.startswith('MIOS_')}
        env.update(HOME=home, XDG_CONFIG_HOME=os.path.join(home, '.config'),
                   MIOS_USER_TOML=os.path.join(home, 'none.toml'), MIOS_USER_TOML_D=os.path.join(home, 'none.d'))
        def miosd(*args):
            return subprocess.run([MIOSD, 'remote-session', *args], env=env, capture_output=True, text=True)
        listing = miosd('catalogue', '--root', str(ROOT))
        if check('miosd validates the vendor catalogue', listing.returncode == 0, listing.stderr.strip()):
            check('miosd lists every vendor entry', [e['id'] for e in json.loads(listing.stdout)['entries']] == list(entries))

        def resolve(entry, transport, host, *extra):
            args = ['resolve', '--root', str(ROOT), '--entry', entry, '--host', host, '--dns-name', f'{host}.tailnet.ts.net',
                    '--address', '100.64.0.105', *extra]
            if transport:
                args += ['--transport', transport]
            out = miosd(*args)
            return out, (json.loads(out.stdout) if out.returncode == 0 else {})

        rdp_port = at('ports.rdp')
        out, t = resolve('mios', 'rdp', 'mios-b550', '--role', 'blade')
        check('MiOS desktop over RDP resolves to an rdp:// URI and .rdp on [ports].rdp',
              t.get('app', '').startswith(f'rdp://full%20address=s:mios-b550.tailnet.ts.net:{rdp_port}')
              and t.get('rdp_file', '').startswith(f'full address:s:mios-b550.tailnet.ts.net:{rdp_port}\r\n'), out.stderr)
        out, t = resolve('mios', 'sunshine', 'mios-b550', '--tag', 'tag:mios-blade')
        hint = at('streaming.hosts.mios-sunshine')
        want = hint['launch_uri'].replace('{host}', 'mios-b550.tailnet.ts.net').replace(
            '{port}', str(at(f"ports.{hint['launch_port']}")))
        check('a tagged Blade streams to Moonlight at its streaming launch hint', t.get('app') == want,
              f"{t.get('app')} != {want} {out.stderr}")
        out_full, t_full = resolve('mios', 'sunshine', 'mios-b550', '--tag', 'tag:mios-full')
        check('a tag:mios-full peer also resolves as a Blade and gets blade rows', t_full.get('app') == want,
              f"{t_full.get('app')} != {want} {out_full.stderr}")
        def fill(s):
            return s.replace('{host}', 'mios-b550.tailnet.ts.net').replace('{port}', str(at(f"ports.{hint['launch_port']}")))
        check('a local seat runs launch_cli; a remote terminal gets host:port, the application and launch_help',
              t.get('launch') == fill(hint['launch_cli']).split()
              and t.get('endpoint') == fill('{host}:{port}') and t.get('application') == 'Desktop'
              and t.get('help') == fill(hint['launch_help']), out.stdout)
        out, _ = resolve('mios', 'sunshine', 'mios-dev', '--tag', 'tag:mios-dev')
        check('MiOS-DEV (a guest) is refused a GPU stream', out.returncode != 0 and 'not offered' in out.stderr, out.stderr)
        # An unprobed host is judged on its role's hardware: MiOS-DEV is the WSL guest.
        out, _ = resolve('mios', 'rdp', 'mios-dev', '--role', 'dev')
        check("MiOS-DEV's MiOS desktop row names what is missing and how it is served instead",
              out.returncode != 0 and 'WSL guest' in out.stderr and 'miosd desktop' in out.stderr, out.stderr)
        out, t = resolve('tmux-os', 'terminal', 'mios-dev', '--role', 'dev')
        check("MiOS-DEV's sshd is dialled on the port its Windows host forwards ([ports].ssh_wsl)",
              t.get('app') == 'ssh://mios-dev.tailnet.ts.net:%d' % at('ports.ssh_wsl'), out.stdout + out.stderr)
        out, t = resolve('windows', 'steam', 'mios-1', '--os', 'windows')
        check('Windows console streams to Steam, signing nobody in', t.get('app', '').startswith('steam://')
              and 'account' not in t, out.stderr)
        out, t = resolve('windows', 'rdp', 'mios-1', '--backend', 'native-windows', '--host-name', 'MIOS-1')
        check('Windows console RDP signs in as MIOS-1\\user with no warning',
              t.get('account') == 'MIOS-1\\' + at('identity.username') and 'warning' not in t, out.stderr)
        check("Windows console RDP dials [ports].windows_rdp",
              t.get('rdp_file', '').startswith(f"full address:s:mios-1.tailnet.ts.net:{at('ports.windows_rdp')}\r\n"), t)
        out, t = resolve('windows-admin', 'rdp', 'mios-1', '--backend', 'native-windows', '--host-name', 'MIOS-1')
        check('Windows RDP as another user warns before disconnecting the console session',
              t.get('account') == '.\\' + at('identity.admin_username') and 'disconnects' in t.get('warning', ''), out.stderr)
        rdp = miosd('resolve', '--root', str(ROOT), '--entry', 'windows-admin', '--transport', 'rdp', '--host', 'mios-1',
                    '--dns-name', 'mios-1.tailnet.ts.net', '--role', 'windows', '--format', 'rdp')
        check('the generated .rdp prompts for the password and carries none',
              rdp.returncode == 0 and 'prompt for credentials:i:1' in rdp.stdout and 'password' not in rdp.stdout.lower(), rdp.stderr)
        out, t = resolve('windows', 'guacamole-browser', 'mios-1', '--role', 'windows', '--gateway-name', 'mios-dev',
                         '--gateway-dns-name', 'mios-dev.tailnet.ts.net', '--gateway-role', 'dev')
        enabled = bool(at('tailscale.serve.routes.guacamole.enabled'))
        svc = at('tailscale.services.enabled') and at('tailscale.services.guacamole.enabled')
        origin = ('https://guacamole.tailnet.ts.net' if svc
                  else f"https://mios-dev.tailnet.ts.net:{at('ports.guacamole_web')}")
        check("a Windows browser stream is relayed by this node's Guacamole to that host's own connection",
              (enabled or svc) and t.get('browser') == origin + client_path('windows', 'mios-1')
              or (not enabled and not svc and '[tailscale.serve.routes.guacamole]' in out.stderr),
              t.get('browser', out.stderr))
        out, t = resolve('tmux-os', 'terminal', 'kvm-1')
        check('an untagged host is a hosted node offering the terminal over ssh',
              t.get('app') == 'ssh://kvm-1.tailnet.ts.net:%d' % at('ports.ssh'), out.stderr)
        out, _ = resolve('gnome', 'rdp', 'kvm-1')
        check('a hosted node is never offered a graphical session', out.returncode != 0, out.stderr)
        code_port, loop = at('ports.code_server'), at('network.loopback')
        user = at('identity.username')
        loop = f'[{loop}]' if ':' in loop else loop
        route_on = bool(at('tailscale.serve.enabled') and at(f"tailscale.serve.routes.{web['route']}.enabled"))
        out, t = resolve('ide', 'code-server', 'mios-b550', '--role', 'blade')
        tunnel = f"ssh -L {code_port}:{loop}:{code_port} -p {at('ports.ssh')} {user}@mios-b550.tailnet.ts.net"
        route_port = at('ports.' + route.get('upstream', ''))
        url = f'https://mios-b550.tailnet.ts.net:{route_port}/'
        check("a Blade's IDE opens through an ssh tunnel to its loopback listener, and on its route when that is on",
              t.get('tunnel') == tunnel and t.get('local') == f'http://localhost:{code_port}/'
              and (t.get('browser') == url if route_on else 'browser' not in t), out.stdout + out.stderr)
        check('the phone client command opens the IDE URL',
              t.get('client') == web['client_command'].replace('{url}', url if route_on else f'http://localhost:{code_port}/')
              and t.get('client_label') == web['client_label'] and 'account' not in t, t)
        out, t = resolve('ide', 'code-server', 'mios-dev', '--role', 'dev')
        check("MiOS-DEV's IDE tunnel dials the sshd its Windows host forwards ([ports].ssh_wsl)",
              f" -p {at('ports.ssh_wsl')} " in t.get('tunnel', ''), out.stdout + out.stderr)
        out, _ = resolve('ide', 'code-server', 'mios-1', '--os', 'windows')
        check('a Windows host is never offered the IDE', out.returncode != 0 and 'not offered' in out.stderr, out.stderr)
        everything = ''.join(miosd('resolve', '--root', str(ROOT), '--entry', e, '--transport', k, '--host', 'h',
                                   '--dns-name', 'h.tailnet.ts.net', '--role', r).stdout
                             for e, entry in entries.items() for k in entry.get('transports', []) for r in entry['roles'])
        # The Rust unit tests plant a fixture secret; here no target field may name one at all.
        check('no resolved target carries a credential', bool(everything) and 'password' not in everything.lower()
              and 'secret' not in everything.lower())

print(f"{sum(res)}/{len(res)} passed")
sys.exit(0 if all(res) else 1)
