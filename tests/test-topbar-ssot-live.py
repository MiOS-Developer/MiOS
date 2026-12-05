#!/usr/bin/env python3
# AI-hint: LIVE opt-in (MIOS_LIVE_NESTED=1) pictures and checks of the ONE top bar ([desktop.topbar.layout]) in an OWNED
# desktop without a screen (`mios-gen nested-session --target headless`, a private seat and user tier): never the live
# outputs. Its shell is this tree's Config.qml with a theme bridge from this tree's SSOT. On a landscape monitor
# (1920x1080 @1) and on the phone's remote display (1100x2080 @2.5, the size of ws5/layouts/phone-rdp-topbar-0223.png) it
# checks, through the bar's IPC state (target "bar-<output>"), the owner's decisions of 5 December 14:50 / 14:55: the
# monitor's bar stays the thin bar (one bar row tall, as wide as its content) with or without a window, the phone's bar
# grows with no window (golden ratio of the row and of its height) and collapses to its content with one; the bar never
# carries a window's controls (each window has its own tab; on the phone the window menu opens from the window's tab);
# the frames per second show on both outputs; the remote connection is an icon module of the bar (a fixture stats file
# of the session's own RDP slot, documentation address); with every module switched on the phone bar still fits the row
# (modules drop out in drop_order) and it grows again once the window closed; with a second output each bar keeps the
# window last focused on its own output. Pictures go to MIOS_LIVE_OUT (kept) or a temporary folder (removed).
# Negative control: MIOS_TOPBAR_TREE=<base tree> (its shell has no bar-<output> state: the checks FAIL).
# AI-related: tests/test-topbar-ssot.py, usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/mios.toml
# [desktop.topbar.layout] [desktop.nested.targets.headless], tools/native/mios-gen/src/nested_headless.rs
"""Usage:
  MIOS_LIVE_NESTED=1 MIOS_GEN_BIN=<mios-gen with --target headless> python3 tests/test-topbar-ssot-live.py
Optional: MIOS_TOPBAR_TREE (tree under test, default this one), MIOS_LIVE_OUT (keep the pictures there),
MIOS_TOPBAR_SEAT (default tbtest), MIOS_TOPBAR_CPUS (taskset list for the session, default 4,5)."""
import atexit
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
from pathlib import Path

if os.environ.get('MIOS_LIVE_NESTED') != '1':
    print('SKIP: set MIOS_LIVE_NESTED=1 to run against an owned headless MiOS desktop')
    sys.exit(0)
if os.geteuid() == 0:
    print('SKIP: never as root (an own desktop of the operator account)')
    sys.exit(0)

TREE = Path(os.environ.get('MIOS_TOPBAR_TREE') or Path(__file__).resolve().parents[1])
GEN = os.environ.get('MIOS_GEN_BIN', '/usr/bin/mios-gen')
SEAT = os.environ.get('MIOS_TOPBAR_SEAT', 'tbtest')
CPUS = os.environ.get('MIOS_TOPBAR_CPUS', '4,5')
KEEP = bool(os.environ.get('MIOS_LIVE_OUT'))
OUT = Path(os.environ.get('MIOS_LIVE_OUT') or tempfile.mkdtemp(prefix='mios-topbar-live-'))
if not KEEP:
    atexit.register(shutil.rmtree, OUT, True)
OUT.mkdir(parents=True, exist_ok=True)
WORK = Path(tempfile.mkdtemp(prefix='mios-topbar-work-'))
atexit.register(shutil.rmtree, WORK, True)
QS = os.environ.get('MIOS_QUICKSHELL', '/usr/bin/quickshell')
CONFIG = TREE / 'usr/share/mios/quickshell/Config.qml'
HOST_RT = os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')
PHI = (1 + 5 ** 0.5) / 2
results = []


def check(name, ok, detail=''):
    results.append((name, bool(ok)))
    print(f"{'PASS' if ok else 'FAIL'} {name} {str(detail)[:600]}", flush=True)


def sh(a, env=None, timeout=30):
    try:
        return subprocess.run(a, capture_output=True, text=True, env=env, timeout=timeout)
    except subprocess.TimeoutExpired as e:
        return subprocess.CompletedProcess(a, 124, e.stdout or '', e.stderr or '')


def user_tier(bridge, extra=''):
    return f'''[desktop.nested]
width = 1920
height = 1080
[desktop.nested.targets.headless]
seat = "{SEAT}"
shell_entry = "{CONFIG}"
services = ["mios-wallpaper.service"]
end_unused_min = 30
end_empty_min = 0
min_available_mb = 1024
[desktop.nested.targets.headless.env]
MIOS_THEME_BRIDGE = "{bridge}"
{extra}'''


def main():
    bridge = WORK / 'bridge'
    r = sh(['bash', str(TREE / 'usr/libexec/mios/mios-sync-theme'), '--bridge-only'],
           env=dict(os.environ, MIOS_VENDOR_TOML=str(TREE / 'usr/share/mios/mios.toml'), MIOS_HOST_TOML='/nonexistent',
                    MIOS_USER_TOML='/nonexistent', MIOS_THEME_OUT_DIR=str(bridge), SSOT_LIB_DIR='/usr/lib/mios'))
    check('theme bridge from the tree SSOT', (bridge / 'theme.json').is_file(), r.stderr[-300:])
    user = WORK / 'user.toml'
    user.write_text(user_tier(bridge / 'theme.json'))
    (WORK / 'user.d').mkdir()
    env0 = dict(os.environ, MIOS_VENDOR_TOML=str(TREE / 'usr/share/mios/mios.toml'), MIOS_USER_TOML=str(user),
                MIOS_USER_TOML_D=str(WORK / 'user.d'), MIOS_THEME_BRIDGE=str(bridge / 'theme.json'))
    env0.pop('MIOS_TOML', None)
    launcher = subprocess.Popen(['taskset', '-c', CPUS, 'nice', '-n', '10', GEN, 'nested-session', '--target', 'headless',
                                 '--seat', SEAT], env=env0, stdout=open(OUT / 'launcher.log', 'w'),
                                stderr=subprocess.STDOUT, start_new_session=True)
    own = Path(HOST_RT) / f'md-{SEAT}'
    watch, env = None, None
    output = ''
    def remote_fixture():
        # the session's own RDP slot: a client at a documentation address watching at 24 frames per second (the
        # shell watches the file only once it exists, so it is written before the shell starts and kept fresh)
        d = own / 'mios-rdp'
        d.mkdir(parents=True, exist_ok=True)
        (d / 'stats.json').write_text(json.dumps({'attached': True, 'time': time.time(), 'fps': 24.0, 'output': output,
                                                  'client': {'peer': '[::ffff:192.0.2.10]:61257'}}))

    try:
        for _ in range(400):
            if own.is_dir() and not (own / 'mios-rdp' / 'stats.json').exists():
                try:
                    remote_fixture()
                except OSError:
                    pass
            if (own / 'session.json').is_file() and (own / 'clients.sock').exists():
                try:
                    serve = json.loads((own / 'session.json').read_text())['serve']
                    watch = socket.socket(socket.AF_UNIX)
                    watch.connect(str(own / 'clients.sock'))   # a watching client: the display is on
                    watch.settimeout(10)
                    watch.recv(1)
                    env = dict(env0, XDG_RUNTIME_DIR=str(own), HYPRLAND_INSTANCE_SIGNATURE=serve['hypr_instance'],
                               WAYLAND_DISPLAY=serve['wayland_display'], QT_QPA_PLATFORM='wayland')
                    env.pop('DISPLAY', None)
                    output = serve['output']
                    break
                except (OSError, KeyError, ValueError):
                    pass
            if launcher.poll() is not None:
                break
            time.sleep(0.25)
        check('owned headless desktop', env is not None, own)
        if env is None:
            return

        def hc(*a):
            return sh(['hyprctl', *a], env=env).stdout

        def clients():
            try:
                return json.loads(hc('-j', 'clients') or '[]') or []
            except ValueError:
                return []

        def ipc(*call):
            r = sh([QS, 'ipc', '--path', str(CONFIG), '--any-display', 'call', *call], env=env)
            try:
                return json.loads(r.stdout)
            except ValueError:
                return None

        def state():
            return ipc(f'bar-{output}', 'state')

        def shot(name):
            remote_fixture()
            time.sleep(1.2)
            sh(['grim', '-o', output, str(OUT / f'{name}.png')], env=env)
            st = state() or {}
            (OUT / f'{name}.json').write_text(json.dumps(st, indent=1) + '\n')
            return st

        for _ in range(120):
            if isinstance(state(), dict):
                break
            time.sleep(0.5)
        check('the bar of the tree reports its state', isinstance(state(), dict))
        if not isinstance(state(), dict):
            return
        for c in clients():   # the session's own terminal: only a fixture window is ever captured
            hc('eval', f"hl.dispatch(hl.dsp.window.close({{window='address:{c['address']}'}}))")

        def open_window():
            hc('eval', "hl.dispatch(hl.dsp.exec_cmd('alacritty --class Alacritty -e sleep 600'))")
            for _ in range(80):
                if any(c['class'] == 'Alacritty' and c['size'][0] > 0 for c in clients()):
                    time.sleep(2.0)
                    return True
                time.sleep(0.25)
            return False

        def close_all():
            for c in clients():
                hc('eval', f"hl.dispatch(hl.dsp.window.close({{window='address:{c['address']}'}}))")
            time.sleep(3)

        for kind, mode, scale in (('landscape', '1920x1080', 1), ('phone', '1100x2080', 2.5)):
            hc('eval', f"hl.monitor({{output='{output}',mode='{mode}',position='0x0',scale={scale}}})")
            time.sleep(4)
            W = round(int(mode.split('x')[0]) / scale)
            span = W - 16
            st = shot(f'{kind}-no-window')
            phone = kind == 'phone'
            row = st.get('row_height', 0)
            check(f'{kind}: mobile verdict', st.get('mobile') is phone, st.get('mobile'))
            if phone:
                check('phone: no window -> grown', st.get('grown') is True and not st.get('controls'), st.get('grown'))
                check('phone: grown width = the row', abs(st.get('drawn', {}).get('width', 0) - span) <= 1, st.get('drawn'))
                check('phone: grown height = phi x row', abs(st.get('drawn', {}).get('height', 0) - round(row * PHI)) <= 1,
                      st.get('drawn'))
            else:
                check('landscape: no window -> the thin bar (not grown, one row tall, as wide as its content)',
                      st.get('grown') is False and st.get('surface', {}).get('height') == round(row)
                      and st.get('surface', {}).get('width', 1e9) <= round(st.get('content_width', 0)) + 1, (st.get('surface'), st.get('content_width')))
            check(f'{kind}: the frames per second show', st.get('modules', {}).get('fps') is True
                  and str(st.get('fps_text', '')).endswith(' FPS'), st.get('fps_text'))
            check(f'{kind}: remote connection is a module of the bar',
                  st.get('modules', {}).get('remote') is True and st.get('remote_text') == '\U000f011c'
                  and st.get('modules', {}).get('clock') is True,
                  st.get('remote_text'))
            check(f'{kind}: window opened', open_window())
            st = shot(f'{kind}-window')
            check(f'{kind}: the bar carries no window controls (each window has its own tab)',
                  not st.get('controls') and st.get('controls_in_bar') is False, st.get('controls'))
            check(f'{kind}: collapsed to its content', st.get('grown') is False
                  and st.get('drawn', {}).get('width', 0) <= span and round(st.get('drawn', {}).get('height', 0)) == round(row), st.get('drawn'))
            check(f'{kind}: the remote module stays in the collapsed bar',
                  st.get('modules', {}).get('remote') is True and st.get('remote_text') == '\U000f011c', st.get('dropped'))
            check(f'{kind}: the frames per second stay', st.get('modules', {}).get('fps') is True, st.get('dropped'))
            if phone:
                check('phone: the bar sits between the window\'s tabs', st.get('tabs_in_row') is True, st.get('tabs_in_row'))
                ipc(f'bar-{output}', 'openMenu')
                time.sleep(1.2)
                st = shot(f'{kind}-window-menu')
                check('phone: the window menu opens from the window\'s tab', st.get('popup') == 'controls', st.get('popup'))
                ipc(f'bar-{output}', 'close')
            close_all()
            st = shot(f'{kind}-closed-again')
            check(f'{kind}: grows again with the window gone only on the phone', st.get('grown') is phone, st.get('drawn'))
        # every module on: the phone bar still fits its row (modules drop out in drop_order)
        # (written into the private user tier only: never the operator's settings)
        user.write_text(user_tier(bridge / 'theme.json', '[desktop.topbar.visibility]\n' + ''.join(
            f'{k} = true\n' for k in ('network', 'sound', 'sysmon', 'fps', 'workspaces', 'date', 'batteries'))))
        ipc('topbar', 'reloadSettings')
        open_window()
        time.sleep(3)
        st = shot('phone-window-all-modules')
        check('phone, every module on: the bar fits the row', st.get('content_width', 1e9) <= 440 - 16 + 1,
              (st.get('content_width'), st.get('dropped')))
        close_all()
        # two outputs of this desktop (a second headless output of its own compositor): each bar's controls belong to
        # a window of ITS output -- with focus on the other output's window, the first bar keeps the window last
        # focused on it (each of two in turn, so one of them is not merely the last in the list), and the other bar
        # holds its own window
        hc('eval', f"hl.monitor({{output='{output}',mode='1920x1080',position='0x0',scale=1}})")
        hc('output', 'create', 'headless', 'TBSECOND')
        time.sleep(3)
        second = next((m['name'] for m in json.loads(hc('-j', 'monitors') or '[]') if m['name'] != output), None)
        check('a second output of the owned desktop', second is not None)
        if second:
            hc('eval', f"hl.monitor({{output='{second}',mode='1280x720',position='1920x0',scale=1}})")
            time.sleep(2)

            def spawn(cls, mon):
                hc('eval', f"hl.dispatch(hl.dsp.focus({{monitor='{mon}'}}))")
                time.sleep(1)
                hc('eval', f"hl.dispatch(hl.dsp.exec_cmd('alacritty --class {cls} -e sleep 600'))")
                for _ in range(80):
                    got = [c['address'] for c in clients() if c['class'] == cls and c['size'][0] > 0]
                    if got:
                        time.sleep(1.5)
                        return got[0]
                    time.sleep(0.25)
                return None
            here = [spawn('TBA', output), spawn('TBB', output)]
            there = spawn('TBC', second)
            check('two windows here, one on the other output', all(here) and there, (here, there))
            if all(here) and there:
                for w in here:
                    for a in (w, there):
                        hc('eval', f"hl.dispatch(hl.dsp.focus({{window='address:{a}'}}))")
                        time.sleep(1.5)
                    st, st2 = state() or {}, ipc(f'bar-{second}', 'state') or {}
                    check(f'focus on the other output: this bar keeps the window last focused here ({w})',
                          st.get('target') == w and st.get('focused') is False, (st.get('target'), st.get('focused')))
                    check('the other output\'s bar holds its own window', st2.get('target') == there, st2.get('target'))
            close_all()
    finally:
        if watch:
            watch.close()
        # the launcher first (it ends its desktop and clears its registry entry), then whatever is left of the group
        for sig, wait in ((signal.SIGTERM, 25), (signal.SIGKILL, 5)):
            try:
                os.kill(launcher.pid, sig) if sig == signal.SIGTERM else os.killpg(launcher.pid, sig)
            except ProcessLookupError:
                break
            try:
                launcher.wait(timeout=wait)
                break
            except subprocess.TimeoutExpired:
                pass
        try:
            os.killpg(launcher.pid, signal.SIGTERM)
        except ProcessLookupError:
            pass
        entry = Path(HOST_RT) / 'mios/nested-sessions' / f'{SEAT}.json'
        if entry.is_file() and f'md-{SEAT}' in entry.read_text():
            entry.unlink()
        for _ in range(10):   # the document portal's mount point goes a moment after the desktop
            shutil.rmtree(own, True)
            if not own.exists():
                break
            time.sleep(0.5)


main()
print(f"evidence: {OUT if KEEP else 'removed at exit; set MIOS_LIVE_OUT=<dir> to keep it'}")
failed = [n for n, ok in results if not ok]
print(f"{len(results) - len(failed)}/{len(results)} passed" + (f"; FAILED: {failed}" if failed else ''))
sys.exit(1 if failed or not results else 0)
