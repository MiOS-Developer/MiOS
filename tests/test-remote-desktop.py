#!/usr/bin/env python3
# AI-hint: Contract test for the remote desktop transports: the SSOT ([ports].vnc in the desktop band, [remote.vnc] never unauthenticated, [remote.sessions] -> [remote.transports] closure with GNOME on the GRD remote login at [ports].rdp), the mios-vnc.service / mios-vnc-firewall.service projections, the port projection into the globals twins, the configurator, and the `mios-gen remote-desktop` verbs: transports (session type -> transport map on a fake Blade and a fake WSL guest), vnc-config / vnc-enabled (auth, TLS paths, refusal without wayvnc or PAM) and firewall (tailnet-only opening, WSL host gateway, disabled scrub) against a recording fake firewall-cmd. Negative control: the pre-change tree fails the same contract.
# AI-related: usr/share/mios/mios.toml, tools/native/mios-gen/src/remote_desktop.rs, usr/lib/systemd/user/mios-vnc.service, usr/lib/systemd/system/mios-vnc-firewall.service, usr/lib/pam.d/wayvnc, usr/share/doc/mios/remote-desktop.md
# AI-functions: ssot_checks, unit_ini, FakeRoot, listen_table, Ssot, Projections, Transports, VncVerbs, RenderedConfigOnRealWayvnc, FirewallVerb, PreChangeNegative
# Never touches the live firewall, session or display: every verb runs against a scratch root, a fake
# sysfs/procfs and a recording firewall-cmd; the real wayvnc runs only detached (-D) on a private loopback port.
# MIOS_GEN_BIN selects the candidate mios-gen (default: PATH), MIOS_WAYVNC_BIN the wayvnc build;
# MIOS_REMOTE_DESKTOP_PRE names the pre-change commit.
import json, os, shutil, subprocess, sys, tempfile, tomllib, unittest
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from settings_page import fields  # noqa: E402

ROOT = Path(__file__).resolve().parents[1]
SSOT = ROOT / 'usr/share/mios/mios.toml'
GEN = os.environ.get('MIOS_GEN_BIN') or shutil.which('mios-gen')
UNIT_GEN = shutil.which('mios-unit-gen')
PRE = os.environ.get('MIOS_REMOTE_DESKTOP_PRE', '0992f9aec')
ENV = {k: v for k, v in os.environ.items()
       if k not in ('MIOS_TOML', 'MIOS_VENDOR_TOML', 'MIOS_HOST_TOML', 'MIOS_USER_TOML', 'MIOS_TOML_ROOT', 'XDG_CONFIG_HOME')}
VNC_KEYS = ('enabled', 'operator_uid', 'mode', 'output', 'share_live', 'listen_address', 'max_fps', 'keyboard_layout', 'capture_dmabuf', 'auth',
            'cert_dir', 'cert_days', 'wayvnc_binary', 'allow_tailscale', 'allow_lan', 'allow_hosting_gateway')


def derived_ports(doc):
    """[ports] after the [ports.categories] derivation (base + index * stride), as every resolver applies it."""
    ports = {k: v for k, v in doc.get('ports', {}).items() if isinstance(v, int)}
    for cat in doc.get('ports', {}).get('categories', {}).values():
        for i, m in enumerate(cat.get('members', [])):
            if m:
                ports[m] = cat['base'] + i * cat.get('stride', 1)
        ports.update(cat.get('pinned', {}))
    return ports


def ssot_checks(doc, preset, pam):
    """The contract, as a list of failures (empty = pass); reused verbatim against the pre-change tree."""
    bad = []
    ports = derived_ports(doc)
    if 'vnc' not in ports:
        return ['[ports].vnc missing']
    if doc['ports'].get('vnc') != ports['vnc']:
        bad.append('[ports].vnc disagrees with its [ports.categories] slot')
    if 'vnc' not in doc['ports'].get('categories', {}).get('desktop', {}).get('members', []):
        bad.append('[ports].vnc must sit in the desktop band')
    clash = sorted(k for k, v in ports.items() if v == ports['vnc'] and k != 'vnc')
    if clash:
        bad.append(f'[ports].vnc collides with {clash}')
    if 'vnc' in doc.get('firewall', {}).get('open_ports', []):
        bad.append('vnc must never be a public-zone [firewall].open_ports entry (tailnet only)')
    remote = doc.get('remote', {})
    vnc = remote.get('vnc')
    if not isinstance(vnc, dict):
        return bad + ['[remote.vnc] missing']
    missing = [k for k in VNC_KEYS if k not in vnc]
    if missing:
        bad.append(f'[remote.vnc] lacks {missing}')
    if vnc.get('auth') != 'pam':
        bad.append('[remote.vnc].auth must be "pam" (never unauthenticated)')
    for k in ('vnc', 'rdp'):
        if remote.get(k, {}).get('mode') != 'own':
            bad.append(f'[remote.{k}].mode must be "own": a connection gets a desktop of its own, never a display in the live one')
    if 'vnc_live' not in ports or 'vnc_live' in doc.get('firewall', {}).get('open_ports', []):
        bad.append('[ports].vnc_live (the shared screen) must exist and never be a public-zone port')
    if os.path.isabs(vnc.get('cert_dir', '/')) or '..' in Path(vnc.get('cert_dir', '..')).parts:
        bad.append('cert_dir must be relative to $XDG_STATE_HOME')
    for k in ('tailscale_interface', 'tailscale_cidrs', 'lan_cidrs'):
        if k not in remote.get('rdp', {}):
            bad.append(f'[remote.rdp].{k} (the one tailnet definition) missing')
        if k in vnc:
            bad.append(f'[remote.vnc].{k} duplicates [remote.rdp].{k}')
    sessions = remote.get('sessions', {})
    transports = remote.get('transports', {})
    order = sessions.get('order', [])
    if order[:2] != ['mios', 'gnome'] or 'tmux-os' not in order:
        bad.append('[remote.sessions].order must list mios, gnome and tmux-os')
    for name in order:
        s = sessions.get(name)
        if not isinstance(s, dict):
            bad.append(f'[remote.sessions.{name}] missing')
            continue
        for t in s.get('transports', []):
            tt = transports.get(t)
            if not isinstance(tt, dict):
                bad.append(f'session {name} names unknown transport {t}')
            elif tt.get('port') not in ports:
                bad.append(f'transport {t} names unknown port key {tt.get("port")}')
    mios = sessions.get('mios', {})
    if mios.get('compositor') != 'hyprland' or set(mios.get('transports', [])) != {'rdp-live', 'vnc'}:
        bad.append('the MiOS session must map to rdp-live and vnc on Hyprland')
    gnome = [transports.get(t, {}) for t in sessions.get('gnome', {}).get('transports', [])]
    if not gnome or gnome[0].get('port') != 'rdp_gnome' or gnome[0].get('unit') != 'gnome-remote-desktop.service' \
            or gnome[0].get('provided_by') != 'remote.gnome':
        bad.append('the GNOME session must map to the GRD remote login on [ports].rdp_gnome, gated by [remote.gnome]')
    if transports.get('vnc', {}).get('provided_by') != 'remote.vnc' or transports.get('vnc', {}).get('port') != 'vnc':
        bad.append('transport vnc must be gated by [remote.vnc] on [ports].vnc')
    uu = doc.get('user_units', {})
    svc = uu.get('mios-vnc.service', {})
    if 'remote-desktop vnc-enabled' not in svc.get('Service', {}).get('ExecCondition', ''):
        bad.append('mios-vnc.service must gate on `remote-desktop vnc-enabled`')
    if 'remote-desktop vnc-serve' not in svc.get('Service', {}).get('ExecStart', ''):
        bad.append('mios-vnc.service must run `remote-desktop vnc-serve`')
    desk = uu.get('mios-desktop-session@.service', {}).get('Service', {})
    if '--target headless' not in desk.get('ExecStart', '') or 'WAYLAND_DISPLAY' not in desk.get('UnsetEnvironment', ''):
        bad.append('mios-desktop-session@.service must run the desktop without a screen and not see the live display')
    for unit in ('mios-vnc.service', 'mios-rdp-native.service', 'mios-rdp-vnc.service'):
        if set(uu.get(unit, {}).get('Unit', {})) & {'PartOf', 'Requisite', 'BindsTo'}:
            bad.append(f'{unit} must run without a live session')
    if uu.get('mios-vnc-live.service', {}).get('Unit', {}).get('Requisite') != 'graphical-session.target':
        bad.append('mios-vnc-live.service must run only beside a live session')
    if 'mios-vnc.service' not in uu.get('mios-desktop.target', {}).get('Unit', {}).get('Wants', '').split():
        bad.append('mios-desktop.target must want mios-vnc.service')
    fw = doc.get('units', {}).get('mios-vnc-firewall.service', {})
    if fw.get('Service', {}).get('ExecStart') != '/usr/bin/mios-gen remote-desktop firewall':
        bad.append('mios-vnc-firewall.service must run `remote-desktop firewall`')
    if 'enable mios-vnc-firewall.service' not in preset:
        bad.append('the system preset must enable mios-vnc-firewall.service')
    if 'password-auth' not in pam or 'pam_permit' in pam:
        bad.append('usr/lib/pam.d/wayvnc must authenticate through password-auth and never pam_permit')
    return bad


def git_show(rev, path):
    r = subprocess.run(['git', '-C', str(ROOT), 'show', f'{rev}:{path}'], capture_output=True, text=True)
    return r.stdout if r.returncode == 0 else ''


def unit_ini(text):
    """{section: {key: [values]}} of a generated unit file."""
    out, sec = {}, None
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith('#'):
            continue
        if line.startswith('['):
            sec = out.setdefault(line.strip('[]'), {})
        else:
            k, _, v = line.partition('=')
            sec.setdefault(k, []).append(v)
    return out


class Ssot(unittest.TestCase):
    def test_contract(self):
        doc = tomllib.loads(SSOT.read_text())
        preset = (ROOT / 'usr/lib/systemd/system-preset/90-mios.preset').read_text()
        pam = (ROOT / 'usr/lib/pam.d/wayvnc').read_text()
        self.assertEqual(ssot_checks(doc, preset, pam), [])

    def test_configurator_exposes_every_vnc_key(self):
        keys = ['ports.vnc'] + [f'remote.vnc.{k}' for k in VNC_KEYS]
        self.assertEqual(set(fields(*keys)), set(keys))

    def test_port_projects_into_both_globals_twins(self):
        port = derived_ports(tomllib.loads(SSOT.read_text()))['vnc']
        sh = (ROOT / 'automation/lib/globals.sh').read_text()
        self.assertTrue(f': "${{MIOS_PORTS_VNC:={port}}}"' in sh.splitlines(), 'globals.sh lacks MIOS_PORTS_VNC: re-run mios-gen sync')
        ps1 = [l for l in (ROOT / 'automation/lib/globals.ps1').read_text().splitlines()
               if l.startswith('$script:MIOS_PORTS_VNC = ')]
        self.assertEqual(len(ps1), 1, 'globals.ps1 must define MIOS_PORTS_VNC exactly once: re-run mios-gen sync')
        self.assertIn(f'-Default ({port})', ps1[0])


class Projections(unittest.TestCase):
    """The shipped units are the SSOT declarations, key for key (independent of mios-unit-gen)."""

    def check(self, table, unit, path):
        decl = tomllib.loads(SSOT.read_text())[table][unit]
        shipped = unit_ini((ROOT / path).read_text())
        for sec, keys in decl.items():
            for k, v in keys.items():
                if k == 'comment':   # mios-unit-gen renders it as the file's header lines, not an ini key
                    self.assertTrue((ROOT / path).read_text().startswith(v.rstrip('\n') + '\n'), f'{unit} header')
                    continue
                want = v if isinstance(v, list) else [str(v)]
                self.assertEqual(shipped.get(sec, {}).get(k), [str(x) for x in want], f'{unit} [{sec}] {k}')

    def test_user_unit(self):
        self.check('user_units', 'mios-vnc.service', 'usr/lib/systemd/user/mios-vnc.service')

    def test_firewall_unit(self):
        self.check('units', 'mios-vnc-firewall.service', 'usr/lib/systemd/system/mios-vnc-firewall.service')

    @unittest.skipUnless(UNIT_GEN, 'mios-unit-gen not installed')
    def test_units_render_byte_identical(self):
        for unit, flags, path in (('mios-vnc.service', ['--user'], 'usr/lib/systemd/user/mios-vnc.service'),
                                  ('mios-vnc-live.service', ['--user'], 'usr/lib/systemd/user/mios-vnc-live.service'),
                                  ('mios-desktop-session@.service', ['--user'], 'usr/lib/systemd/user/mios-desktop-session@.service'),
                                  ('mios-vnc-firewall.service', [], 'usr/lib/systemd/system/mios-vnc-firewall.service')):
            r = subprocess.run([UNIT_GEN, '--render', unit, *flags, '--root', str(ROOT)], capture_output=True, text=True, env=ENV)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(r.stdout, (ROOT / path).read_text(), unit)


FAKE_FW = r'''
import json, os, sys
st_path = os.environ["FAKE_FW_STATE"]
st = json.load(open(st_path))
a = sys.argv[1:]
mut = lambda: open(os.environ["FAKE_FW_LOG"], "a").write(" ".join(a) + "\n")
op = a[-1]
zone = next((x.split("=", 1)[1] for x in a if x.startswith("--zone=")), None)
service = next((x.split("=", 1)[1] for x in a if x.startswith("--service=")), None)
z = st["zones"].get(zone) if zone else None
def save():
    json.dump(st, open(st_path, "w"))
if op == "--state":
    sys.exit(0 if st["running"] else 252)
if op == "--get-services":
    print(" ".join(st["services"])); sys.exit(0)
if op == "--get-zones":
    print(" ".join(st["zones"])); sys.exit(0)
if op == "--get-default-zone":
    print(st["default"]); sys.exit(0)
if op.startswith("--get-zone-of-interface="):
    zz = st["ifaces"].get(op.split("=", 1)[1])
    if zz:
        print(zz); sys.exit(0)
    print("no zone"); sys.exit(2)
if service and op == "--get-ports":
    print(" ".join(st["service_ports"].get(service, []))); sys.exit(0)
if op.startswith("--query-service="):
    sys.exit(0 if op.split("=", 1)[1] in z["services"] else 1)
if op.startswith("--query-port="):
    sys.exit(0 if op.split("=", 1)[1] in z["ports"] else 1)
if op == "--list-rich-rules":
    print("\n".join(z["rich"])); sys.exit(0)
mut()
k, _, v = op.partition("=")
if k == "--new-service":
    st["services"].append(v)
elif service and k == "--add-port":
    st["service_ports"].setdefault(service, []).append(v)
elif service and k == "--remove-port":
    st["service_ports"][service].remove(v)
elif z is not None and k == "--add-service":
    z["services"].append(v)
elif z is not None and k == "--remove-service":
    z["services"].remove(v)
elif z is not None and k == "--remove-port":
    z["ports"].remove(v)
elif z is not None and k == "--add-rich-rule":
    z["rich"].append(v)
elif z is not None and k == "--remove-rich-rule":
    z["rich"].remove(v)
save()
'''


class FakeRoot:
    """A scratch SSOT root (the repo's vendor mios.toml + an optional host tier), fake sysfs/procfs and units."""

    def __init__(self, host_toml='', units=(), wsl=False, kms=True, binaries=(), secrets=(), provisioned=False):
        self.dir = Path(tempfile.mkdtemp(prefix='mios-rd-'))
        self.root = self.dir / 'root'
        (self.root / 'usr/share/mios').mkdir(parents=True)
        (self.root / 'usr/share/mios/mios.toml').symlink_to(SSOT)
        (self.root / 'etc/mios').mkdir(parents=True)
        if host_toml:
            (self.root / 'etc/mios/mios.toml').write_text(host_toml)
        for u in units:
            p = self.root / u
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text('[Unit]\n')
        for b in binaries:
            self.exe(b.lstrip('/'))
        if secrets:
            # Stub sign-in keys (names only matter): root's 0600 secrets.env, as Law 11 keeps it.
            f = self.root / 'etc/mios/secrets.env'
            f.write_text(''.join(f'{k}=stub-not-a-credential\n' for k in secrets))
            f.chmod(0o600)
        self.sys = self.dir / 'sys'
        drm = self.sys / 'class/drm'
        (drm / 'card0').mkdir(parents=True)
        (drm / 'renderD128').mkdir()
        if kms:
            (drm / 'card0-HDMI-A-1').mkdir()
        self.proc = self.dir / 'proc'
        (self.proc / 'net').mkdir(parents=True)
        (self.proc / 'version').write_text('Linux version 6.18.58.1-microsoft-standard-WSL2\n' if wsl else 'Linux version 6.18.0\n')
        (self.proc / 'net/route').write_text('Iface\tDestination\tGateway \tFlags\neth0\t00000000\t017019AC\t0003\n')
        self.env = dict(ENV, HOME=str(self.dir / 'home'))
        if provisioned:
            # GNOME Remote Desktop holds its sign-in: the record mios-rdp gnome writes, by the real writer.
            r = subprocess.run([GEN, 'gnome-login', '--root', str(self.root), 'stamp', '--port', str(PORTS['rdp_gnome'])],
                               capture_output=True, text=True, env=self.env, timeout=60)
            assert r.returncode == 0, r.stderr

    def exe(self, rel, body='#!/bin/sh\nexit 0\n'):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(body)
        p.chmod(0o755)

    def gen(self, *args, root=None):
        return subprocess.run([GEN, 'remote-desktop', *args, '--root', str(root or self.root), '--sys', str(self.sys),
                               '--proc', str(self.proc)], capture_output=True, text=True, env=self.env, timeout=60)

    def close(self):
        shutil.rmtree(self.dir, ignore_errors=True)


BLADE_UNITS = ('usr/lib/systemd/system/xrdp.service', 'usr/lib/systemd/user/mios-vnc.service',
               'usr/lib/systemd/user/mios-vnc-live.service',
               'usr/lib/systemd/system/gnome-remote-desktop.service', 'usr/lib/systemd/system/sshd.service',
               'usr/lib/systemd/system/mios-ttyd-bash.service')
PORTS = derived_ports(tomllib.loads(SSOT.read_text()))
_TRANSPORTS = tomllib.loads(SSOT.read_text())['remote']['transports']
# Every server program the transports name ([remote.transports.*].binaries), installed.
BLADE_BINARIES = tuple(b for t in _TRANSPORTS.values() for b in t.get('binaries', []))
# The secrets.env keys the GNOME remote login signs in with ([remote.transports.grd-remote-login].secrets).
_REMOTE = tomllib.loads(SSOT.read_text())['remote']
GNOME_SECRETS = tuple(_REMOTE['gnome'][p.split('.')[-1]] for p in _TRANSPORTS['grd-remote-login']['secrets'])


def listen_table(*ports):
    """A /proc/net/tcp body with one LISTEN (0A) socket per port."""
    rows = ''.join(f'   {i}: 00000000:{p:04X} 00000000:0000 0A\n' for i, p in enumerate(ports))
    return '  sl  local_address rem_address   st\n' + rows


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK), 'mios-gen not built (set MIOS_GEN_BIN)')
class Transports(unittest.TestCase):
    def report(self, fr, *args):
        r = fr.gen('transports', *args)
        self.assertEqual(r.returncode, 0, r.stderr)
        d = json.loads(r.stdout)
        self.assertEqual(d['object'], 'list')
        return d, {s['type']: s for s in d['data']}

    def test_blade_defaults(self):
        fr = FakeRoot(units=BLADE_UNITS, binaries=BLADE_BINARIES, secrets=GNOME_SECRETS, provisioned=True)
        try:
            d, by = self.report(fr)
            self.assertEqual([s['type'] for s in d['data']], ['mios', 'gnome', 'tmux-os', 'mios-live'])
            self.assertEqual(d['host'], {'wsl': False, 'kms': True, 'render_node': True})
            self.assertEqual(by['mios']['default'], 'rdp-live')
            vnc = {t['name']: t for t in by['mios']['transports']}['vnc']
            self.assertEqual((vnc['protocol'], vnc['port'], vnc['unit'], vnc['scope'], vnc['available']),
                             ('vnc', 8350, 'mios-vnc.service', 'user', True))
            self.assertEqual(vnc['uri_template'], 'vnc://{host}:8350')
            self.assertEqual(by['gnome']['default'], 'grd-remote-login')
            grd = by['gnome']['transports'][0]
            self.assertEqual((grd['protocol'], grd['port_key'], grd['port']), ('rdp', 'rdp_gnome', 8340))
            self.assertEqual(by['tmux-os']['default'], 'ssh')
        finally:
            fr.close()

    def test_wsl_guest_blocks_hyprland_and_serves_headless_gnome(self):
        fr = FakeRoot(units=BLADE_UNITS, wsl=True, kms=False, binaries=BLADE_BINARIES, secrets=GNOME_SECRETS,
                      provisioned=True)
        try:
            d, by = self.report(fr)
            self.assertEqual(d['host'], {'wsl': True, 'kms': False, 'render_node': True})
            self.assertFalse(by['mios']['available'])
            self.assertIsNone(by['mios']['default'])
            self.assertIn('WSL', by['mios']['reason'])
            # The MiOS row stays and says how MiOS-DEV serves it instead.
            self.assertIn('miosd desktop', by['mios']['reason'])
            self.assertTrue(all(not t['available'] for t in by['mios']['transports']))
            self.assertTrue(by['gnome']['available'])
            self.assertEqual(by['gnome']['default'], 'grd-remote-login')
            self.assertEqual(by['tmux-os']['default'], 'ssh')
            # Its sshd is reached on the port the Windows host forwards, not [ports].ssh.
            ssh = by['tmux-os']['transports'][0]
            self.assertEqual((ssh['declared_port_key'], ssh['port_key'], ssh['port']),
                             ('ssh', 'ssh_wsl', PORTS['ssh_wsl']))
            # A port the Windows host does not forward is named with the key to add.
            ttyd = {t['name']: t for t in by['tmux-os']['transports']}['ttyd']
            self.assertFalse(ttyd['available'])
            self.assertIn('[firewall.windows].expose does not list ttyd_bash', ttyd['reason'])
        finally:
            fr.close()

    def test_missing_program_and_unset_sign_in_are_named(self):
        fr = FakeRoot(units=BLADE_UNITS)
        try:
            _, by = self.report(fr)
            rdp = {t['name']: t for t in by['mios']['transports']}['rdp-live']
            self.assertFalse(rdp['available'])
            self.assertEqual(rdp['reason'], ' or '.join(_TRANSPORTS['rdp-live']['binaries']) + ' is not installed')
        finally:
            fr.close()
        fr = FakeRoot(units=BLADE_UNITS, binaries=BLADE_BINARIES)
        try:
            _, by = self.report(fr, '--session', 'gnome')
            grd = by['gnome']['transports'][0]
            self.assertFalse(grd['available'])
            for key in GNOME_SECRETS:
                self.assertIn(key, grd['reason'])
            self.assertIn('not set in /etc/mios/secrets.env', grd['reason'])
        finally:
            fr.close()

    def test_set_keys_without_the_provisioning_record_are_no_sign_in_yet(self):
        # The keys are in secrets.env but GNOME Remote Desktop was never handed them: the row says so,
        # naming the record and the unit that writes it, and comes back once the record exists.
        fr = FakeRoot(units=BLADE_UNITS, binaries=BLADE_BINARIES, secrets=GNOME_SECRETS)
        try:
            _, by = self.report(fr, '--session', 'gnome')
            grd = by['gnome']['transports'][0]
            self.assertFalse(grd['available'])
            gnome = _REMOTE['gnome']
            self.assertIn(f"{gnome['stamp_file']} is missing", grd['reason'])
            self.assertIn(_TRANSPORTS['grd-remote-login']['provisioner'], grd['reason'])
            self.assertIsNone(by['gnome']['default'])
            r = subprocess.run([GEN, 'gnome-login', '--root', str(fr.root), 'stamp', '--port', str(PORTS['rdp_gnome'])],
                               capture_output=True, text=True, env=fr.env, timeout=60)
            self.assertEqual(r.returncode, 0, r.stderr)
            _, by = self.report(fr, '--session', 'gnome')
            self.assertEqual(by['gnome']['default'], 'grd-remote-login')
            # Unset keys come first, and name who generates them.
            (fr.root / 'etc/mios/secrets.env').write_text('')
            _, by = self.report(fr, '--session', 'gnome')
            self.assertIn('generates them', by['gnome']['transports'][0]['reason'])
        finally:
            fr.close()

    def test_provisioners_are_the_session_types_this_host_can_run(self):
        # role-apply presets these once: a Blade and MiOS-DEV run GNOME remote login's provisioner.
        unit = _TRANSPORTS['grd-remote-login']['provisioner']
        for wsl, kms in ((False, True), (True, False)):
            fr = FakeRoot(units=BLADE_UNITS, wsl=wsl, kms=kms)
            try:
                r = fr.gen('provisioners')
                self.assertEqual(r.returncode, 0, r.stderr)
                self.assertEqual(r.stdout.split(), [unit])
            finally:
                fr.close()
        fr = FakeRoot(host_toml='[remote.gnome]\nenabled = false\n')
        try:
            r = fr.gen('provisioners')
            self.assertEqual((r.returncode, r.stdout.split()), (0, []))
        finally:
            fr.close()

    def test_live_facts_name_a_stopped_desktop_and_a_silent_port(self):
        fr = FakeRoot(units=BLADE_UNITS, binaries=BLADE_BINARIES, secrets=GNOME_SECRETS, provisioned=True)
        try:
            (fr.proc / 'net/tcp').write_text(listen_table(PORTS['rdp'], PORTS['ssh']))
            (fr.root / 'run/user' / str(tomllib.loads(SSOT.read_text())['remote']['vnc']['operator_uid'])).mkdir(parents=True)
            d, by = self.report(fr)
            self.assertTrue(d['probed'])
            mios = {t['name']: t for t in by['mios']['transports']}
            # A desktop of one's own needs nobody at the screen; the shared screen does.
            self.assertTrue(mios['rdp-live']['available'], mios['rdp-live']['reason'])
            self.assertIn('the MiOS desktop is not running', by['mios-live']['transports'][0]['reason'])
            self.assertEqual(by['mios']['default'], 'rdp-live')
            grd = by['gnome']['transports'][0]
            self.assertIn(f"nothing listens on [ports].rdp_gnome ({PORTS['rdp_gnome']})", grd['reason'])
            self.assertEqual(by['tmux-os']['default'], 'ssh')
        finally:
            fr.close()

    def test_disabled_vnc_and_missing_units_are_reported(self):
        fr = FakeRoot(host_toml='[remote.vnc]\nenabled = false\n', units=('usr/lib/systemd/system/xrdp.service',
                                                                          'usr/lib/systemd/user/mios-vnc.service'))
        try:
            _, by = self.report(fr, '--session', 'mios')
            self.assertEqual(list(by), ['mios'])
            vnc = {t['name']: t for t in by['mios']['transports']}['vnc']
            self.assertFalse(vnc['available'])
            self.assertEqual(vnc['reason'], '[remote.vnc].enabled = false')
            _, by = self.report(fr, '--session', 'gnome')
            self.assertEqual(by['gnome']['transports'][0]['reason'], 'system unit gnome-remote-desktop.service is not installed')
            self.assertIsNone(by['gnome']['default'])
            self.assertNotEqual(fr.gen('transports', '--session', 'kde').returncode, 0, 'unknown session type accepted')
        finally:
            fr.close()


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK), 'mios-gen not built (set MIOS_GEN_BIN)')
class VncVerbs(unittest.TestCase):
    def test_config_authenticates_over_tls_and_writes_nothing(self):
        fr = FakeRoot()
        try:
            rt, state = fr.dir / 'rt', fr.dir / 'state'
            r = fr.gen('vnc-config', '--runtime-dir', str(rt), '--state-dir', str(state))
            self.assertEqual(r.returncode, 0, r.stderr)
            d = json.loads(r.stdout)
            self.assertEqual((d['port'], d['mode'], d['live_port']), (8350, 'own', 8360))
            lines = d['config'].splitlines()
            for want in ('port=8350', 'enable_auth=true', 'enable_pam=true', 'relax_encryption=false',
                         f'certificate_file={state}/cert.pem', f'private_key_file={state}/key.pem'):
                self.assertIn(want, lines)
            self.assertFalse(any(l.startswith('rsa_private_key_file=') for l in lines),
                             'the shipped wayvnc refuses every RSA key and exits; RSA-AES must not be configured')
            argv = d['argv']
            # Attached to nothing until a client signed in; its own desktop follows the client's size.
            self.assertEqual(argv[1:6], ['-D', '-C', f'{rt}/wayvnc.config', '-S', f'{rt}/control.sock'])
            self.assertNotIn('-R', argv)
            self.assertEqual(d['pam_service'], 'wayvnc')
            self.assertFalse(rt.exists() or state.exists(), 'vnc-config must be read-only')
        finally:
            fr.close()

    def test_config_refuses_an_unauthenticated_listener(self):
        for bad in ('auth = "none"', 'auth = "password"', 'mode = "both"', 'cert_dir = "/etc/mios"'):
            fr = FakeRoot(host_toml=f'[remote.vnc]\n{bad}\n')
            try:
                r = fr.gen('vnc-config', '--runtime-dir', str(fr.dir / 'rt'), '--state-dir', str(fr.dir / 's'))
                self.assertNotEqual(r.returncode, 0, f'{bad} accepted')
            finally:
                fr.close()

    @unittest.skipIf(os.getuid() == 0, 'the operator is never root')
    def test_enabled_gate(self):
        fr = FakeRoot(host_toml=f'[remote.vnc]\noperator_uid = {os.getuid() + 1}\n')
        try:
            # mios-vnc.service is enabled for everybody: in another account's user manager it is skipped, not failed.
            self.assertIn('not the operator', fr.gen('vnc-enabled').stderr)
        finally:
            fr.close()
        fr = FakeRoot(host_toml=f'[remote.vnc]\noperator_uid = {os.getuid()}\n')
        try:
            r = fr.gen('vnc-enabled')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn('wayvnc', r.stderr)
            fr.exe('usr/libexec/mios/wayvnc/wayvnc')
            r = fr.gen('vnc-enabled')
            self.assertNotEqual(r.returncode, 0, 'no PAM service file -> never start')
            self.assertIn('PAM', r.stderr)
            (fr.root / 'usr/lib/pam.d').mkdir(parents=True)
            shutil.copy(ROOT / 'usr/lib/pam.d/wayvnc', fr.root / 'usr/lib/pam.d/wayvnc')
            r = fr.gen('vnc-enabled')
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertIn('port 8350', r.stderr)
        finally:
            fr.close()
        fr = FakeRoot(host_toml=f'[remote.vnc]\nenabled = false\noperator_uid = {os.getuid()}\n')
        try:
            r = fr.gen('vnc-enabled')
            self.assertNotEqual(r.returncode, 0)
            self.assertIn('enabled = false', r.stderr)
        finally:
            fr.close()


WAYVNC = os.environ.get('MIOS_WAYVNC_BIN') or '/usr/libexec/mios/wayvnc/wayvnc'


def _free_port():
    import socket
    with socket.socket() as s:
        s.bind(('127.0.0.1', 0))
        return s.getsockname()[1]


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK) and os.access(WAYVNC, os.X_OK) and shutil.which('openssl'),
                     'needs the built mios-gen, the wayvnc build (MIOS_WAYVNC_BIN) and openssl')
class RenderedConfigOnRealWayvnc(unittest.TestCase):
    """The rendered config on the real wayvnc, detached (-D: no compositor) on a private loopback port:
    the only security type is VeNCrypt (19) with the X509Plain subtype (262) -- never None (1) -- and a
    bogus username/password is refused inside TLS."""

    def test_only_tls_with_password_is_offered(self):
        import socket, ssl, struct, time
        fr = FakeRoot()
        proc = None
        try:
            rt, state = fr.dir / 'rt', fr.dir / 'state'
            rt.mkdir(mode=0o700)
            state.mkdir(mode=0o700)
            d = json.loads(fr.gen('vnc-config', '--runtime-dir', str(rt), '--state-dir', str(state)).stdout)
            port = _free_port()
            cfg = d['config'].replace(f'port={d["port"]}', f'port={port}').replace(f'address={d["listen_address"]}', 'address=127.0.0.1')
            (rt / 'wayvnc.config').write_text(cfg)
            r = subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-sha256', '-nodes', '-days', '1',
                                '-subj', '/CN=mios-test', '-keyout', d['tls']['private_key_file'],
                                '-out', d['tls']['certificate_file']], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stderr)
            env = {k: v for k, v in fr.env.items() if k != 'WAYLAND_DISPLAY'}
            env['XDG_RUNTIME_DIR'] = str(rt)
            proc = subprocess.Popen([WAYVNC, '-D', '-C', str(rt / 'wayvnc.config'), '-S', str(rt / 'control.sock'), '-L', 'info'],
                                    env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
            s = None
            for _ in range(50):
                try:
                    s = socket.create_connection(('127.0.0.1', port), timeout=5)
                    break
                except OSError:
                    time.sleep(0.1)
            self.assertIsNotNone(s, 'wayvnc did not listen: ' + (proc.stderr.read1(4096).decode() if proc.poll() is not None else ''))
            with s:
                self.assertEqual(s.recv(12), b'RFB 003.008\n')
                s.sendall(b'RFB 003.008\n')
                n = s.recv(1)[0]
                # VeNCrypt, and RSA-AES (5, 129) from a wayvnc that makes its own key: both encrypt and ask for the account.
                offered = set(s.recv(n))
                self.assertIn(19, offered)
                self.assertLessEqual(offered, {5, 19, 129}, 'None (1) and the old VNC password (2) must never be offered')
                s.sendall(bytes([19]))
                self.assertEqual(s.recv(2), bytes([0, 2]))
                s.sendall(bytes([0, 2]))
                self.assertEqual(s.recv(1), b'\x00')
                count = s.recv(1)[0]
                self.assertEqual([struct.unpack('>I', s.recv(4))[0] for _ in range(count)], [262], 'X509Plain only')
                s.sendall(struct.pack('>I', 262))
                self.assertEqual(s.recv(1), b'\x01')
                ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
                ctx.check_hostname = False
                ctx.verify_mode = ssl.CERT_NONE   # self-signed test certificate
                with ctx.wrap_socket(s) as t:
                    user, pw = b'mios-test-nobody', b'not-a-password'
                    t.sendall(struct.pack('>II', len(user), len(pw)) + user + pw)
                    self.assertEqual(struct.unpack('>I', t.recv(4))[0], 1, 'bogus credentials must be refused')
        finally:
            if proc:
                proc.kill()
                proc.wait()
            fr.close()


@unittest.skipUnless(GEN and os.access(GEN, os.X_OK), 'mios-gen not built (set MIOS_GEN_BIN)')
class FirewallVerb(unittest.TestCase):
    def run_fw(self, state, host_toml='', wsl=False):
        fr = FakeRoot(host_toml=host_toml, wsl=wsl)
        try:
            sp, log = fr.dir / 'fw.json', fr.dir / 'fw.log'
            sp.write_text(json.dumps(state))
            log.write_text('')
            fake = fr.dir / 'firewall-cmd'
            fake.write_text(f'#!{sys.executable}\n{FAKE_FW}')
            fake.chmod(0o755)
            fr.env.update(FAKE_FW_STATE=str(sp), FAKE_FW_LOG=str(log))
            r = fr.gen('firewall', '--firewall-cmd', str(fake))
            self.assertEqual(r.returncode, 0, r.stderr)
            return json.loads(sp.read_text()), log.read_text().splitlines(), r.stderr
        finally:
            fr.close()

    @staticmethod
    def state(zones, default='drop', ifaces=None, running=True):
        return {'running': running, 'default': default, 'ifaces': ifaces or {}, 'services': [], 'service_ports': {},
                'zones': {z: {'services': [], 'ports': [], 'rich': []} for z in zones}}

    def test_tailnet_zone_only(self):
        st = self.state(['drop', 'public', 'tailnet'], ifaces={'tailscale0': 'tailnet'})
        st['zones']['public']['ports'].append('8350/tcp')   # a stale plain opening
        out, log, err = self.run_fw(st)
        self.assertEqual(out['service_ports']['mios-vnc'], ['8350/tcp', '8360/tcp'])
        self.assertEqual(out['zones']['tailnet']['services'], ['mios-vnc'])
        self.assertEqual(out['zones']['public']['ports'], [], 'stale plain opening scrubbed')
        for z in ('drop', 'public'):
            self.assertEqual(out['zones'][z]['services'] + out['zones'][z]['rich'], [], z)
        self.assertEqual(log[-1], '--reload')
        self.assertIn('zone tailnet (tailscale0)', err)

    def test_no_tailnet_zone_uses_source_rules(self):
        out, _, _ = self.run_fw(self.state(['drop', 'public']))
        self.assertEqual(out['zones']['drop']['rich'], [
            'rule family="ipv4" source address="100.64.0.0/10" service name="mios-vnc" accept',
            'rule family="ipv6" source address="fd7a:115c:a1e0::/48" service name="mios-vnc" accept'])
        self.assertTrue(all(not z['services'] and not z['ports'] for z in out['zones'].values()))

    def test_wsl_guest_admits_only_the_host_gateway(self):
        st = self.state(['public', 'trusted'], default='public', ifaces={'eth0': 'public'})
        out, _, err = self.run_fw(st, wsl=True)
        rich = out['zones']['public']['rich']
        self.assertIn('rule family="ipv4" source address="172.25.112.1/32" service name="mios-vnc" accept', rich)
        self.assertFalse(any('172.16.0.0/12' in r or '172.25.112.0' in r for r in rich), 'never the NAT subnet')
        self.assertIn('WSL host gateway 172.25.112.1/32', err)
        out, _, _ = self.run_fw(st, wsl=False)
        self.assertFalse(any('172.25.112.1' in r for r in out['zones']['public']['rich']), 'not a WSL guest: no gateway rule')

    def test_disabled_scrubs_everything(self):
        st = self.state(['drop', 'tailnet'], ifaces={'tailscale0': 'tailnet'})
        st['services'].append('mios-vnc')
        st['zones']['tailnet']['services'].append('mios-vnc')
        st['zones']['drop']['rich'].append('rule family="ipv4" source address="100.64.0.0/10" service name="mios-vnc" accept')
        out, _, err = self.run_fw(st, host_toml='[remote.vnc]\nenabled = false\n')
        self.assertTrue(all(not z['services'] and not z['rich'] for z in out['zones'].values()))
        self.assertIn('closed everywhere', err)

    def test_firewalld_not_running_changes_nothing(self):
        _, log, _ = self.run_fw(self.state(['drop'], running=False))
        self.assertEqual(log, [])


class PreChangeNegative(unittest.TestCase):
    """Negative control: the same contract fails on the pre-change tree."""

    def test_pre_change_tree_fails_the_contract(self):
        old = git_show(PRE, 'usr/share/mios/mios.toml')
        if not old:
            self.skipTest(f'{PRE} not available')
        bad = ssot_checks(tomllib.loads(old), git_show(PRE, 'usr/lib/systemd/system-preset/90-mios.preset'),
                          git_show(PRE, 'usr/lib/pam.d/wayvnc'))
        self.assertTrue(bad, 'the pre-change tree must fail the remote desktop contract')
        self.assertFalse(git_show(PRE, 'usr/lib/systemd/user/mios-vnc.service'), 'no VNC unit before the change')
        self.assertNotIn('remote-desktop', git_show(PRE, 'tools/native/mios-gen/src/main.rs'))


if __name__ == '__main__':
    unittest.main()
