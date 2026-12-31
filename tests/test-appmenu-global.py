#!/usr/bin/env python3
# AI-hint: Global application menus for EVERY app that has menus (operator: "menu blobs need to work FOR ALL GLOBAL APPS
# THAT HAVE APPLICATION MENU OPTIONS--system-wide. Not just OBS"). What needs no compositor is tested by
# src/mios-rs/mios-tests/src/dock_and_shell_qml/app_menus.rs; here:
#   live    (MIOS_LIVE_NESTED=1): an owned nested PiP session on a PRIVATE D-Bus bus (its XDG_RUNTIME_DIR is the nested
#           session's, never the operator's). Per-source fixtures (Qt 6 on Wayland, GTK 3 GtkMenuBar on Wayland, GTK 4
#           GMenuModel menubar, GTK 4 hamburger, an Electron-like KDE-appmenu dbusmenu exporter) and REAL apps from the
#           host matrix are launched inside it, focused, and the exporter's appmenu.json is checked; one item per case is
#           activated through `miosd appmenu activate` and the app's reaction is observed. Run it with MIOS_MIOSD =
#           main's /usr/bin/miosd and MIOS_APPMENU_PLUGIN=none for the "before" matrix (negative controls), and with the
#           lane's miosd + plugin for "after". MIOS_APPMENU_CASES picks cases (comma list; default all).
# AI-related: src/mios-rs/miosd/src/appmenu.rs, usr/share/mios/hyprland/plugins/mios-appmenu/main.cpp,
# AI-related: usr/share/mios/quickshell/AppMenu.qml, tests/fixtures/appmenu-global, usr/share/mios/mios.toml
# AI-functions: main, live_tier, check
"""Usage:
  MIOS_LIVE_NESTED=1 MIOS_MIOSD=... MIOS_APPMENU_PLUGIN=... MIOS_APPMENU_FIXTURES=<dir with kde_dbusmenu> \
    env -u MIOS_TOML python3 tests/test-appmenu-global.py live
Optional: MIOS_LIVE_OUT (evidence dir, kept; default: a temp dir removed at exit), MIOS_APPMENU_CASES, MIOS_APPMENU_EXPECT=before|after (default after)."""
import atexit
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

TREE = Path(__file__).resolve().parents[1]
FIX = TREE / 'tests/fixtures/appmenu-global'
results = []


def check(name, ok, detail=''):
    results.append((name, bool(ok), str(detail)[:900]))
    print(f"{'PASS' if ok else 'FAIL'} {name} {str(detail)[:900]}", flush=True)


def sh(a, env=None, timeout=30):
    return subprocess.run(a, capture_output=True, text=True, env=env, timeout=timeout)


# ---------------------------------------------------------------------------------------------------------------------
# live tier

UID_RUNTIME = os.environ.get('XDG_RUNTIME_DIR', f'/run/user/{os.getuid()}')
HOME = Path.home()


def in_runtime(runtime):
    """PIDs whose environment names this nested runtime dir (our helpers and everything activated on our bus)."""
    out = []
    for p in Path('/proc').iterdir():
        if not p.name.isdigit() or int(p.name) == os.getpid():
            continue
        try:
            if f'XDG_RUNTIME_DIR={runtime}'.encode() in p.joinpath('environ').read_bytes().split(b'\0'):
                out.append(int(p.name))
        except OSError:
            pass
    return out


def primary_signature():
    """The parent (primary) compositor's instance: the inherited signature goes stale across compositor restarts, so
    take the instance whose lock names a live `Hyprland --watchdog-fd ...` (the login session), else the newest live one."""
    hypr = Path(UID_RUNTIME) / 'hypr'
    live = []
    for d in sorted(hypr.glob('*/'), key=lambda p: p.stat().st_mtime, reverse=True):
        try:
            pid = (d / 'hyprland.lock').read_text().split()[0]
            cmd = Path(f'/proc/{pid}/cmdline').read_bytes().replace(b'\0', b' ').decode()
        except (OSError, IndexError):
            continue
        if '--watchdog-fd' in cmd:
            return d.name
        live.append(d.name)
    return live[0] if live else None


APP_ENV_KEEP = ('PATH', 'HOME', 'USER', 'LOGNAME', 'SHELL', 'LANG', 'LC_ALL', 'TERM', 'XDG_DATA_DIRS', 'XDG_CONFIG_DIRS',
                'XDG_CURRENT_DESKTOP', 'XDG_SESSION_TYPE', 'XDG_SESSION_DESKTOP', 'XCURSOR_THEME', 'XCURSOR_SIZE')


def app_env(env, extra, case):
    """A desktop-session-sized environment for the apps (the resolver's thousands of MIOS_* values overflow
    bwrap's argument limit in `flatpak run`). MIOS_APPMENU_CASE tags every process the case spawns -- sandboxed
    ones too -- so the case can be swept completely afterwards."""
    out = {k: env[k] for k in APP_ENV_KEEP if k in env}
    for k in ('XDG_RUNTIME_DIR', 'WAYLAND_DISPLAY', 'DBUS_SESSION_BUS_ADDRESS', 'HYPRLAND_INSTANCE_SIGNATURE', 'DISPLAY'):
        if env.get(k):
            out[k] = env[k]
    out.update(extra, MIOS_APPMENU_CASE=case)
    return out


def tagged(case):
    out = []
    for p in Path('/proc').iterdir():
        if p.name.isdigit():
            try:
                if f'MIOS_APPMENU_CASE={case}'.encode() in p.joinpath('environ').read_bytes().split(b'\0'):
                    out.append(int(p.name))
            except OSError:
                pass
    return out


def a11y_buttons(address, pid):
    """Diagnostic: the push/toggle/menu buttons and menu bars the app with `pid` exposes on the accessibility bus
    (role, name, description, has-popup), so a case without pills shows what the app actually offers."""
    try:
        import gi
        gi.require_version('Gio', '2.0')
        from gi.repository import Gio, GLib
        c = Gio.DBusConnection.new_for_address_sync(address, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT |
                                                    Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)

        def call(dest, path, iface, method, args=None, rtype=None):
            return c.call_sync(dest, path, iface, method, args, rtype, Gio.DBusCallFlags.NONE, 1500, None).unpack()
        apps = call('org.a11y.atspi.Registry', '/org/a11y/atspi/accessible/root', 'org.a11y.atspi.Accessible', 'GetChildren')[0]
        out = []
        for name, _root in apps:
            try:
                p = call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'GetConnectionUnixProcessID',
                         GLib.Variant('(s)', (name,)))[0]
            except GLib.Error:
                continue
            if p != pid:
                continue
            try:
                rows = call(name, '/org/a11y/atspi/cache', 'org.a11y.atspi.Cache', 'GetItems')[0]
            except GLib.Error as e:
                return [f'cache: {e.message}']
            for r in rows:
                role, label, states = r[-3], r[-4], r[-1]
                if role in (34, 43, 62, 129):
                    popup = len(states) > 1 and bool(states[1] & (1 << 10))
                    out.append((role, label, popup))
        return out[:40]
    except Exception as e:  # noqa: BLE001 - diagnostic only
        return [repr(e)[:200]]


def qt_binding():
    """The Qt fixture is Python: it needs PySide6 or PyQt6 importable by the interpreter that launches it."""
    probe = 'import importlib.util as u, sys; sys.exit(0 if u.find_spec("PySide6") or u.find_spec("PyQt6") else 1)'
    return sh(['python3', '-I', '-c', probe]).returncode == 0


def cases(fixtures, tmp):
    """(name, kind, argv, class regex, extra env, activation (label path, expect)) -- expect: 'marker:<text>',
    'new-client' or 'pressed'. kind is the matrix row."""
    py = ['python3', '-I']
    zen_prof = HOME / '.var/app/app.zen_browser.zen/cache/mios-appmenu-test/profile'
    chrome_dir = HOME / '.var/app/com.google.ChromeDev/cache/mios-appmenu-test'
    code_dir = Path(tmp) / 'code'
    code_native = Path(tmp) / 'code-native'
    return [
        # ---- per-source fixtures -----------------------------------------------------------------------------------
        ('fixture-qt6', 'Qt 6 Widgets, native Wayland (dbusmenu /MenuBar + KDE appmenu)',
         [*py, str(FIX / 'qt_menubar.py'), 'org.mios.AppmenuQt', '{marker}', '--tool-window'], r'^org\.mios\.AppmenuQt$',
         {'QT_QPA_PLATFORM': 'wayland'}, (['View', 'Show Grid'], 'marker:Show Grid off')),
        ('fixture-gtk3', 'GTK 3 GtkMenuBar widget, native Wayland (AT-SPI only)',
         [*py, str(FIX / 'gtk3_menubar.py'), 'org.mios.AppmenuGtk3', '{marker}'], r'^org\.mios\.AppmenuGtk3$',
         {'GDK_BACKEND': 'wayland'}, (['File', 'Recent', 'one.txt'], 'marker:one.txt')),
        ('fixture-gtk4', 'GTK 4 GtkApplication menubar (org.gtk.Menus, stateful actions)',
         [*py, str(FIX / 'gtk4_menus.py'), 'org.mios.AppmenuGtk4', '{marker}'], r'^org\.mios\.AppmenuGtk4$',
         {'GDK_BACKEND': 'wayland'}, (['View', 'Zoom 200%'], 'marker:Zoom 200%')),
        ('fixture-gtk4-hamburger', 'GTK 4 header-bar menu button only (AT-SPI menu-button pill)',
         [*py, str(FIX / 'gtk4_menus.py'), 'org.mios.AppmenuGtk4Burger', '{marker}', '--hamburger'],
         r'^org\.mios\.AppmenuGtk4Burger$', {'GDK_BACKEND': 'wayland'}, (['Main Menu'], 'pressed')),
        ('fixture-electron-like', 'Electron/Chromium-shaped dbusmenu exporter, Wayland, KDE appmenu only',
         [f'{fixtures}/kde_dbusmenu', 'org.mios.AppmenuElectron', '{marker}'], r'^org\.mios\.AppmenuElectron$',
         {}, (['View', 'Full Screen'], 'marker:10 Full Screen')),
        # ---- real apps of this host (RPM + Flatpak), isolated profiles ----------------------------------------------
        ('obs', 'OBS Studio (Qt 6, RPM, Wayland)', ['obs', '--disable-shutdown-check', '--disable-updater'],
         r'^com\.obsproject\.Studio$', {'XDG_CONFIG_HOME': f'{tmp}/obs-config', 'QT_QPA_PLATFORM': 'wayland'},
         (['View', 'Stats'], 'new-client')),
        ('zen', 'Zen (Gecko, Flatpak, Wayland, widget.gtk.global-menu)',
         ['flatpak', 'run', 'app.zen_browser.zen', '--no-remote', '--profile', str(zen_prof)],
         r'^app\.zen_browser\.zen$', {}, (['File', 'New Window'], 'new-client')),
        ('chrome-dev', 'Chrome Dev (Chromium, Flatpak, ozone Wayland)',
         ['flatpak', 'run', 'com.google.ChromeDev', f'--user-data-dir={chrome_dir}', '--no-first-run',
          '--no-default-browser-check', '--ozone-platform=wayland'],
         r'^(google-chrome-unstable|com\.google\.ChromeDev|google-chrome|chrome)', {}, (['File', 'New Window'], 'new-client')),
        ('chrome-dev-x11', 'Chrome Dev (Chromium, Flatpak, ozone X11 -> XWayland, registrar)',
         ['flatpak', 'run', 'com.google.ChromeDev', f'--user-data-dir={chrome_dir}-x11', '--no-first-run',
          '--no-default-browser-check', '--ozone-platform=x11'],
         r'^(google-chrome-unstable|com\.google\.ChromeDev|google-chrome|chrome|Google-chrome-unstable)', {}, (['File', 'New Window'], 'new-client')),
        ('vscode', 'VS Code (Electron, RPM, Wayland, default custom title bar)',
         ['code', f'--user-data-dir={code_dir}', f'--extensions-dir={code_dir}/ext', '--disable-extensions',
          '--new-window', '--ozone-platform=wayland', '--disable-gpu', '--verbose'], r'^(code|Code|code-url-handler)$', {}, (['File', 'New Window'], 'new-client')),
        ('vscode-native', 'VS Code (Electron, RPM, Wayland, window.titleBarStyle=native)',
         ['code', f'--user-data-dir={code_native}', f'--extensions-dir={code_native}/ext', '--disable-extensions',
          '--new-window', '--ozone-platform=wayland', '--disable-gpu', '--verbose'], r'^(code|Code|code-url-handler)$', {}, (['File', 'New Window'], 'new-client')),
        ('virt-manager', 'virt-manager (GTK 3 GtkMenuBar, Flatpak, Wayland)',
         ['flatpak', 'run', 'org.virt_manager.virt-manager', '--no-fork'], r'^(org\.virt_manager\.virt-manager|virt-manager)$',
         {}, (['Help', 'About'], 'new-client')),
        ('podman-desktop', 'Podman Desktop (Electron, Flatpak, X11 only -> XWayland)',
         ['flatpak', 'run', 'io.podman_desktop.PodmanDesktop'], r'(?i)podman', {}, None),
        ('nautilus', 'Files/Nautilus (GTK 4 + libadwaita, RPM)', ['nautilus', '--new-window', str(tmp)],
         r'^org\.gnome\.Nautilus$', {'GDK_BACKEND': 'wayland'}, (['Main Menu'], 'pressed')),
        ('ptyxis', 'Ptyxis (GTK 4 + libadwaita, RPM)', ['ptyxis', '--new-window'], r'^org\.gnome\.Ptyxis', {'GDK_BACKEND': 'wayland'},
         (['Main Menu'], 'pressed')),
        ('ghostty', 'Ghostty (GTK 4, RPM)', ['ghostty'], r'^com\.mitchellh\.ghostty$', {'GDK_BACKEND': 'wayland'}, None),
        ('gearlever', 'Gear Lever (GTK 4 + libadwaita, Flatpak)', ['flatpak', 'run', 'it.mijorus.gearlever'],
         r'^it\.mijorus\.gearlever$', {}, (['Main Menu'], 'pressed')),
        ('showtime', 'Showtime (GTK 4 + libadwaita, Flatpak)', ['flatpak', 'run', 'org.gnome.Showtime'], r'^org\.gnome\.Showtime$', {},
         None),
        ('moonlight', 'Moonlight (Qt 6 Quick, Flatpak)', ['flatpak', 'run', 'com.moonlight_stream.Moonlight'],
         r'(?i)moonlight', {}, None),
        ('blender', 'Blender (own GHOST UI, Flatpak)', ['flatpak', 'run', 'org.blender.Blender', '--factory-startup'],
         r'(?i)blender', {}, None),
        ('alacritty', 'Alacritty (no menus, RPM)', ['alacritty'], r'^Alacritty$', {}, None),
        ('wine-notepad', 'Wine notepad (Win32 menus drawn by Wine, XWayland)', ['wine', 'notepad'], r'(?i)notepad',
         {'WINEPREFIX': os.environ.get('MIOS_APPMENU_WINEPREFIX', f'{tmp}/wine'), 'WINEDEBUG': '-all', 'WINEDLLOVERRIDES': 'mscoree,mshtml='}, None),
    ]


def find_item(menus, path):
    """The item (or menu) at label path, matching labels by prefix after stripping ellipses/case."""
    norm = lambda s: re.sub(r'[….]+$', '', (s or '')).strip().lower()  # noqa: E731
    level = [{'label': m.get('label'), 'id': m.get('id'), 'action': m.get('action'), 'submenu': m.get('items')} for m in menus]
    node = None
    for want in path:
        node = next((n for n in level if norm(n.get('label')) == norm(want)), None) or \
            next((n for n in level if norm(n.get('label')).startswith(norm(want))), None)
        if node is None:
            return None
        level = node.get('submenu') or []
    return node


def summarize(menus):
    items = []

    def walk(xs):
        for x in xs or []:
            items.append(x)
            walk(x.get('submenu'))
    for m in menus:
        walk(m.get('items'))
    return {'menus': [m.get('label') for m in menus], 'items': len(items),
            'disabled': sum(1 for i in items if i.get('enabled') is False),
            'toggles': sum(1 for i in items if i.get('toggle')), 'checked': sum(1 for i in items if i.get('checked')),
            'shortcuts': sum(1 for i in items if i.get('shortcut')),
            'submenus': sum(1 for i in items if i.get('submenu')),
            'action_pills': sum(1 for m in menus if m.get('action'))}


def live_tier():
    # Evidence is opt-in: a caller-supplied MIOS_LIVE_OUT is kept; the temporary
    # default is removed when the run exits.
    keep_out = bool(os.environ.get('MIOS_LIVE_OUT'))
    out = Path(os.environ.get('MIOS_LIVE_OUT') or tempfile.mkdtemp(prefix='mios-appmenu-global-'))
    if not keep_out:
        atexit.register(shutil.rmtree, out, True)
    out.mkdir(parents=True, exist_ok=True)
    miosd = os.environ.get('MIOS_MIOSD', '/usr/bin/miosd')
    plugin = os.environ.get('MIOS_APPMENU_PLUGIN', 'none')
    fixtures = os.environ.get('MIOS_APPMENU_FIXTURES', '')
    expect = os.environ.get('MIOS_APPMENU_EXPECT', 'after')
    want = [c for c in os.environ.get('MIOS_APPMENU_CASES', '').split(',') if c]
    tmp = tempfile.mkdtemp(prefix='mios-appmenu-apps-', dir=os.environ.get('MIOS_APPMENU_TMP') or None)
    launch_env = dict(os.environ, MIOS_VENDOR_TOML=str(TREE / 'usr/share/mios/mios.toml'))
    launch_env.pop('MIOS_TOML', None)
    parent = primary_signature()
    if parent:
        launch_env['HYPRLAND_INSTANCE_SIGNATURE'] = parent
        try:   # hyprland.lock: "<pid>\n<wayland socket>"
            sock = (Path(UID_RUNTIME) / 'hypr' / parent / 'hyprland.lock').read_text().split()[1]
            launch_env.setdefault('WAYLAND_DISPLAY', sock) if launch_env.get('WAYLAND_DISPLAY') else launch_env.update(WAYLAND_DISPLAY=sock)
        except (OSError, IndexError):
            pass
    launcher = subprocess.Popen(['/usr/bin/mios-gen', 'nested-session', '--layout', 'pip'], env=launch_env,
                                stdout=open(out / 'launcher.log', 'w'), stderr=subprocess.STDOUT, start_new_session=True)
    d = Path(UID_RUNTIME) / f'mios-nested-desktop-{launcher.pid}'
    env = nested_pid = bus_pid = None
    helpers = []
    matrix = []
    try:
        for _ in range(300):
            if (d / 'session.json').is_file():
                s = json.loads((d / 'session.json').read_text())
                nested_pid = s['instance']['pid']
                env = dict(launch_env, XDG_RUNTIME_DIR=str(d), HYPRLAND_INSTANCE_SIGNATURE=s['instance']['instance'],
                           WAYLAND_DISPLAY=s['instance']['wl_socket'])
                break
            time.sleep(0.2)
        check('owned nested PiP session', env is not None, d.name)
        if env is None:
            return out
        for k in ('DISPLAY', 'AT_SPI_BUS_ADDRESS', 'NO_AT_BRIDGE', 'GTK_MODULES', 'QT_QPA_PLATFORM', 'GDK_BACKEND'):
            env.pop(k, None)
        # Private session bus with the NESTED runtime dir (tests/test-document-portal-isolation.py): everything it
        # activates (a11y bus, portals, flatpak helpers) lives in the nested runtime, never the operator's.
        r = sh(['dbus-daemon', '--session', '--fork', '--print-address=1', '--print-pid=1', f'--address=unix:path={d}/appmenu-bus'], env=env)
        lines = r.stdout.split()
        check('private D-Bus session bus', r.returncode == 0 and len(lines) >= 2, r.stderr[:200])
        if r.returncode != 0:
            return out
        bus_pid = int(lines[-1])
        env['DBUS_SESSION_BUS_ADDRESS'] = lines[0]
        # The accessibility bus of the private session (the AT-SPI menus source). Started here, not by bus
        # activation: a bare dbus-daemon may not exec the launcher (SELinux denies the activation transition).
        launcher_a11y = shutil.which('at-spi-bus-launcher') or '/usr/libexec/at-spi-bus-launcher'
        if Path(launcher_a11y).is_file():
            helpers.append(subprocess.Popen([launcher_a11y, '--launch-immediately'], env=env, stdout=open(out / 'a11y-bus.log', 'w'),
                                            stderr=subprocess.STDOUT))
            for _ in range(50):
                if sh(['gdbus', 'call', '--session', '--dest', 'org.freedesktop.DBus', '--object-path', '/org/freedesktop/DBus',
                       '--method', 'org.freedesktop.DBus.NameHasOwner', 'org.a11y.Bus'], env=env).stdout.strip() == '(true,)':
                    break
                time.sleep(0.1)
        a11y = sh(['gdbus', 'call', '--session', '--dest', 'org.a11y.Bus', '--object-path', '/org/a11y/bus',
                   '--method', 'org.a11y.Bus.GetAddress'], env=env)
        # ... and its registry daemon (activated through systemd on a login session, so started here as well).
        m = re.search(r"'([^']+)'", a11y.stdout)
        if m and Path('/usr/libexec/at-spi2-registryd').is_file():
            helpers.append(subprocess.Popen(['/usr/libexec/at-spi2-registryd'], env=dict(env, AT_SPI_BUS_ADDRESS=m.group(1)),
                                            stdout=open(out / 'a11y-registry.log', 'w'), stderr=subprocess.STDOUT))
            time.sleep(1.0)
        check('private accessibility bus (AT-SPI) for the private session', a11y.returncode == 0, (a11y.stdout + a11y.stderr).strip()[:200])
        a11y_addr = (re.search(r"'([^']+)'", a11y.stdout) or [None, None])[1]

        def hc(*a):
            return sh(['hyprctl', *a], env=env).stdout

        def clients():
            try:
                return json.loads(hc('-j', 'clients') or '[]')
            except ValueError:
                return []

        # Xwayland of the nested session (XWayland cases): the compositor's own DISPLAY.
        try:
            xdisp = next((l.split('=', 1)[1] for l in Path(f'/proc/{nested_pid}/environ').read_bytes().decode(errors='replace').split('\0')
                          if l.startswith('DISPLAY=')), None)
        except OSError:
            xdisp = None
        if not xdisp:   # the nested compositor hands its Xwayland DISPLAY to the clients it starts (its terminal)
            for _ in range(50):
                for pid in in_runtime(str(d)):
                    try:
                        e = dict(l.split('=', 1) for l in Path(f'/proc/{pid}/environ').read_bytes().decode(errors='replace').split('\0') if '=' in l)
                    except OSError:
                        continue
                    if e.get('DISPLAY') and e.get('WAYLAND_DISPLAY') == env['WAYLAND_DISPLAY']:
                        xdisp = e['DISPLAY']
                        break
                if xdisp:
                    break
                time.sleep(0.2)
        check('nested Xwayland display found for XWayland apps', bool(xdisp), xdisp)
        if plugin != 'none':
            r = sh(['hyprctl', 'plugin', 'load', plugin], env=env)
            table = hc('-j', 'mios-appmenu')
            try:
                ok = json.loads(table).get('version') == 1
            except ValueError:
                ok = False
            check('mios-appmenu plugin loads in the nested compositor and answers hyprctl mios-appmenu', ok, (r.stdout.strip(), table[:200]))
        else:
            check('NEGATIVE CONTROL baseline: no KDE appmenu protocol in the nested compositor',
                  'org_kde_kwin_appmenu' not in sh(['hyprctl', 'plugin', 'list'], env=env).stdout, 'plugin=none')
        exporter = subprocess.Popen([miosd, 'appmenu', 'serve'], env=env, stdout=open(out / 'exporter.log', 'w'),
                                    stderr=subprocess.STDOUT)
        helpers.append(exporter)
        time.sleep(1.5)
        # The shell under test (this tree's Nested.qml): pills + dropdown driven by a REAL virtual keyboard.
        qml = os.environ.get('MIOS_APPMENU_SHELL_QML', '')
        qs = os.environ.get('MIOS_QUICKSHELL', '/usr/bin/quickshell')
        vkbd = f'{fixtures}/vkbd' if fixtures and Path(f'{fixtures}/vkbd').is_file() else None

        def ipc(*call):
            r = sh([qs, 'ipc', '--path', qml, '--any-display', 'call', *call], env=env)
            try:
                return json.loads(r.stdout)
            except ValueError:
                return None if r.returncode else r.stdout.strip()
        if qml:
            for _ in range(100):
                if any(x.get('class') == 'mios-nested-terminal' for x in clients()):
                    break
                time.sleep(0.2)
            desk = out / 'desktop-outputs.json'
            try:
                j = json.loads((d / 'mios-mobile-outputs.json').read_text())
            except (OSError, ValueError):
                j = {'version': 1, 'outputs': {}, 'config': {}}
            for o in j.get('outputs', {}).values():
                o['mobile'] = False
            desk.write_text(json.dumps(j))
            senv = dict(env, MIOS_NESTED_TOPBAR_ITEMS='clock,workspaces,app_menu', MIOS_MOBILE_OUTPUTS_JSON=str(desk), MIOS_MIOSD=miosd)
            shell = subprocess.Popen([qs, '--no-duplicate', '--path', qml], env=senv, stdout=open(out / 'shell.log', 'w'),
                                     stderr=subprocess.STDOUT)
            helpers.append(shell)
            for _ in range(150):
                if ipc('appmenu', 'state') is not None:
                    break
                time.sleep(0.2)
            check('shell under test answers appmenu IPC', isinstance(ipc('appmenu', 'state'), dict), qml)

        def snapshot():
            try:
                return json.loads((d / 'mios' / 'appmenu.json').read_text())
            except (OSError, ValueError):
                return {}

        def focus(c):
            hc('eval', f"hl.dispatch(hl.dsp.focus({{window='address:{c['address']}'}}))")

        def kill_tree(p):
            try:
                os.killpg(p.pid, signal.SIGTERM)
            except (ProcessLookupError, PermissionError):
                pass
            try:
                p.wait(timeout=8)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except (ProcessLookupError, PermissionError):
                    pass

        Path(tmp, 'code-native/User').mkdir(parents=True, exist_ok=True)
        Path(tmp, 'code-native/User/settings.json').write_text(json.dumps(
            {'window.titleBarStyle': 'native', 'window.menuBarVisibility': 'classic', 'workbench.startupEditor': 'none'}))
        Path(tmp, 'code/User').mkdir(parents=True, exist_ok=True)
        Path(tmp, 'code/User/settings.json').write_text(json.dumps({'workbench.startupEditor': 'none'}))
        zen_prof = HOME / '.var/app/app.zen_browser.zen/cache/mios-appmenu-test/profile'
        zen_prof.mkdir(parents=True, exist_ok=True)
        (zen_prof / 'user.js').write_text('user_pref("widget.gtk.global-menu.enabled", true);\n'
                                          'user_pref("widget.gtk.global-menu.wayland.enabled", true);\n'
                                          'user_pref("browser.shell.checkDefaultBrowser", false);\n')
        for name, kind, argv, cls, extra, act in cases(fixtures, tmp):
            if want and name not in want:
                continue
            if argv[0].startswith('/') and not Path(argv[0]).is_file() or not argv[0].startswith('/') and not shutil.which(argv[0]):
                matrix.append({'case': name, 'kind': kind, 'skipped': f'{argv[0]} not available'})
                check(f'[{name}] available', False if name.startswith('fixture') else True, f'skipped: {argv[0]} missing')
                continue
            if name == 'fixture-qt6' and not qt_binding():
                matrix.append({'case': name, 'kind': kind, 'skipped': 'no Python Qt 6 binding (PySide6 or PyQt6)'})
                check(f'[{name}] available', False, 'skipped: no Python Qt 6 binding (PySide6 or PyQt6)')
                continue
            marker = Path(tmp) / f'marker-{name}.txt'
            marker.unlink(missing_ok=True)
            argv = [a.replace('{marker}', str(marker)) for a in argv]
            aenv = app_env(dict(env, DISPLAY=xdisp or ''), extra, name)
            before = {c['address'] for c in clients()}
            p = subprocess.Popen(argv, env=aenv, stdout=open(out / f'app-{name}.log', 'w'), stderr=subprocess.STDOUT,
                                 start_new_session=True)
            row = {'case': name, 'kind': kind}
            c = None
            for _ in range(int(float(os.environ.get('MIOS_APPMENU_MAP_S', '45')) * 5)):
                mine = [x for x in clients() if x['address'] not in before and re.search(cls, x.get('class', ''))]
                if mine:
                    time.sleep(1.5 if name.startswith('fixture') else 4)   # let the app finish its main window
                    mine = [x for x in clients() if x['address'] not in before and re.search(cls, x.get('class', ''))]
                    mine.sort(key=lambda x: -x['size'][0] * x['size'][1])
                    c = mine[0]
                    others = mine[1:4]
                    break
                time.sleep(0.2)
            row['mapped'] = bool(c)
            others = others if c else []
            if not c:
                matrix.append(row | {'error': 'no window mapped', 'exit': p.poll()})
                check(f'[{name}] window mapped in the nested session', False, f'{kind}: no window (exit {p.poll()})')
                kill_tree(p)
                for pid in tagged(name):
                    try:
                        os.kill(pid, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                continue
            row.update(cls=c['class'], xwayland=c['xwayland'], address=c['address'])
            focus(c)
            snap = {}
            deadline = time.time() + float(os.environ.get('MIOS_APPMENU_SNAP_S', '20'))
            while time.time() < deadline:
                snap = snapshot()
                if snap.get('address') == c['address'] and snap.get('menus'):
                    time.sleep(1.0)   # one settle round: lazily populated menus refresh once
                    snap = snapshot()
                    break
                if snap.get('address') != c['address']:
                    focus(c)
                time.sleep(0.5)
            menus = snap.get('menus') or [] if snap.get('address') == c['address'] else []
            # An app with several toplevels (a first-run wizard beside the main window): the window that has menus.
            for o in others:
                if menus:
                    break
                focus(o)
                for _ in range(30):
                    s2 = snapshot()
                    if s2.get('address') == o['address'] and s2.get('menus'):
                        time.sleep(1.0)
                        snap, c, menus = snapshot(), o, snapshot().get('menus') or []
                        break
                    time.sleep(0.3)
            row.update(address=c['address'], title=c.get('title', '')[:60], windows=1 + len(others))
            row.update(source=snap.get('source') if menus else 'none', binding=snap.get('binding'), **summarize(menus))
            try:
                kde = [m for m in json.loads(hc('-j', 'mios-appmenu') or '{}').get('menus', []) if m.get('address') == c['address']]
            except ValueError:
                kde = []
            row['kde_appmenu'] = kde[0] if kde else None
            (out / f'snapshot-{name}.json').write_text(json.dumps(snap, indent=1))
            if not menus and a11y_addr:
                row['a11y_buttons'] = a11y_buttons(a11y_addr, c.get('pid', 0))
            # Activation of one real item through the exporter's own activation path.
            if act and menus:
                path, how = act
                node = find_item(menus, path)
                row['activate'] = {'path': path, 'found': bool(node)}
                if node:
                    target = node.get('action') or node.get('id')
                    before_act = {x['address'] for x in clients()}
                    focus(c)
                    time.sleep(0.3)
                    r = sh([miosd, 'appmenu', 'activate', snap['app_id'], str(target), '--window', snap['address']], env=env)
                    ok = r.returncode == 0
                    seen = None
                    for _ in range(40):
                        if how.startswith('marker:'):
                            seen = marker.is_file() and how[7:] in marker.read_text()
                        elif how == 'new-client':
                            seen = bool({x['address'] for x in clients()} - before_act)
                        else:
                            seen = ok
                        if seen:
                            break
                        time.sleep(0.25)
                    row['activate'].update(rc=r.returncode, stderr=r.stderr.strip()[:200], observed=bool(seen))
                    # a toggle's new state comes back from the app itself
                    if how.startswith('marker:') and node.get('toggle'):
                        row['activate']['state_before'] = bool(node.get('checked'))
                        time.sleep(1.5)
                        n2 = find_item(snapshot().get('menus') or [], path)
                        row['activate']['state_after'] = bool(n2.get('checked')) if n2 else None
            # A second toplevel of the same process without a menubar must get no pills (not the main window's).
            tool = next((x for x in clients() if x['address'] not in before and x['address'] != c['address']
                         and re.search(cls, x.get('class', '')) and 'tool' in x.get('title', '').lower()), None)
            if tool:
                focus(tool)
                ts = {}
                for _ in range(40):
                    ts = snapshot()
                    if ts.get('address') == tool['address']:
                        time.sleep(1.0)
                        ts = snapshot()
                        break
                    time.sleep(0.25)
                row['tool_window_menus'] = [m.get('label') for m in ts.get('menus') or []] if ts.get('address') == tool['address'] else 'no snapshot'
                row['tool_window_source'] = (ts.get('source'), ts.get('binding'))
            if qml and menus and name in ('fixture-qt6', 'fixture-gtk3', 'fixture-electron-like', 'fixture-gtk4'):
                focus(c)
                st = None
                for _ in range(40):
                    st = ipc('appmenu', 'state')
                    if isinstance(st, dict) and st.get('menus') == row['menus'] and st.get('visible'):
                        break
                    time.sleep(0.25)
                view = (row['menus'] or []).index('View') if 'View' in (row['menus'] or []) else -1
                ipc('appmenu', 'openMenu', str(view))
                time.sleep(0.8)
                opened = ipc('appmenu', 'state')
                rows_ = ipc('appmenu', 'rows')
                if isinstance(rows_, str):
                    try:
                        rows_ = json.loads(rows_)
                    except ValueError:
                        rows_ = []
                rows_ = rows_ if isinstance(rows_, list) else []
                lines0 = marker.read_text().count('\n') if marker.is_file() else 0
                down = vkbd and sh([vkbd, 'down'], env=env)
                time.sleep(0.4)
                after_down = ipc('appmenu', 'state')
                keyed = down and down.returncode == 0 and sh([vkbd, 'enter'], env=env).returncode == 0
                for _ in range(30):
                    if marker.is_file() and marker.read_text().count('\n') > lines0:
                        break
                    time.sleep(0.2)
                lines1 = marker.read_text().count('\n') if marker.is_file() else 0
                after_keys = ipc('appmenu', 'state')
                row['shell'] = {'pills': st.get('menus') if isinstance(st, dict) else st,
                                'opened': opened.get('open_menu') if isinstance(opened, dict) else opened,
                                'cursor_after_down': after_down.get('cursor') if isinstance(after_down, dict) else after_down,
                                'vkbd_err': (down.stderr.strip()[:120] if down else 'no vkbd'),
                                'rows': [(r['label'], r['toggle'], r['checked'], r['shortcut']) for r in rows_],
                                'keys_activated': bool(keyed) and lines1 > lines0,
                                'closed_after_enter': isinstance(after_keys, dict) and after_keys.get('open_menu') == -1}
                ipc('appmenu', 'close')
            matrix.append(row)
            print(json.dumps(row), flush=True)
            kill_tree(p)
            for _ in range(2):
                for pid in tagged(name):
                    try:
                        os.kill(pid, signal.SIGTERM)
                    except ProcessLookupError:
                        pass
                time.sleep(1.0)
            for pid in tagged(name):
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
            for _ in range(25):
                if not [x for x in clients() if x['address'] not in before and re.search(cls, x.get('class', ''))]:
                    break
                time.sleep(0.2)
        (out / 'matrix.json').write_text(json.dumps(matrix, indent=1))
        judge(matrix, expect)
    except Exception as e:  # noqa: BLE001 - report, then always clean up
        check('driver', False, repr(e))
    finally:
        signal.signal(signal.SIGINT, signal.SIG_IGN)   # an interrupt never cuts the cleanup short
        for p in reversed(helpers):
            if p.poll() is None:
                p.terminate()
        for p in helpers:
            try:
                p.wait(timeout=5)
            except subprocess.TimeoutExpired:
                p.kill()
        if bus_pid:
            try:
                os.kill(bus_pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if nested_pid:
            try:
                os.kill(nested_pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        try:
            launcher.wait(timeout=20)
        except subprocess.TimeoutExpired:
            os.killpg(launcher.pid, signal.SIGTERM)
        time.sleep(1)
        for pid in in_runtime(str(d)):
            try:
                os.kill(pid, signal.SIGTERM)
            except ProcessLookupError:
                pass
        if (d / 'doc').is_dir():
            sh(['fusermount3', '-u', '-z', str(d / 'doc')])
        shutil.rmtree(tmp, ignore_errors=True)
        for p in (HOME / '.var/app/app.zen_browser.zen/cache/mios-appmenu-test', HOME / '.var/app/com.google.ChromeDev/cache/mios-appmenu-test',
                  HOME / '.var/app/com.google.ChromeDev/cache/mios-appmenu-test-x11'):
            shutil.rmtree(p, ignore_errors=True)
        (out / 'result.json').write_text(json.dumps([{'name': n, 'ok': o, 'detail': t} for n, o, t in results], indent=1))
        print(f'evidence: {out}' if keep_out else
              'evidence: removed at exit; set MIOS_LIVE_OUT=<dir> to keep it')
    return out


def judge(matrix, expect):
    """Assertions over the matrix. after: every fixture kind shows its menus with the right states, shortcuts and a
    real activation; before (main's exporter, no plugin): the NEWLY covered kinds yield no menu / no states."""
    rows = {r['case']: r for r in matrix}

    def row(n):
        return rows.get(n) or {}
    if expect == 'after':
        for n in ('fixture-qt6', 'fixture-gtk3', 'fixture-electron-like'):
            sh_ = row(n).get('shell')
            if sh_ is None:
                continue
            check(f'[{n}] shell: pills match the export, the dropdown shows the app\'s toggle states and shortcuts',
                  sh_.get('pills') == ['File', 'View'] and any(r[1] for r in sh_.get('rows', [])) and any(r[3] for r in sh_.get('rows', [])), sh_)
            check(f'[{n}] shell: REAL keys (virtual keyboard Down, Enter) activate the first View item and close the menu',
                  sh_.get('keys_activated') and sh_.get('closed_after_enter'), sh_)
        q = row('fixture-qt6')
        check('Qt 6 Wayland: menus bound to the exact window through the compositor (kde-appmenu), toggles + shortcuts',
              q.get('binding') == 'kde-appmenu' and q.get('menus') == ['File', 'View'] and q.get('toggles', 0) >= 3
              and q.get('shortcuts', 0) >= 2 and q.get('disabled', 0) >= 1 and (q.get('activate') or {}).get('observed')
              and (q.get('activate') or {}).get('state_after') is False, q)
        check('Qt 6: the process\'s second toplevel without a menubar gets no pills (exact per-window binding)',
              q.get('tool_window_menus') == [], q.get('tool_window_menus'))
        g3 = row('fixture-gtk3')
        check('GTK 3 GtkMenuBar on Wayland: accessible menu bar with submenu, check/radio state, accelerators, activation',
              g3.get('source') == 'accessibility' and g3.get('menus') == ['File', 'View'] and g3.get('toggles', 0) >= 3
              and g3.get('checked', 0) >= 2 and g3.get('shortcuts', 0) >= 2 and (g3.get('activate') or {}).get('observed'), g3)
        g4 = row('fixture-gtk4')
        check('GTK 4 GMenuModel menubar: stateful check/radio from org.gtk.Actions, accels, radio activation',
              g4.get('source') == 'gtk' and g4.get('menus') == ['File', 'View'] and g4.get('toggles', 0) >= 3
              and g4.get('shortcuts', 0) >= 1 and (g4.get('activate') or {}).get('observed'), g4)
        hb = row('fixture-gtk4-hamburger')
        check('GTK 4 menu-button-only app: its native menu button becomes a pill that presses it',
              hb.get('source') == 'accessibility' and hb.get('action_pills', 0) >= 1 and (hb.get('activate') or {}).get('observed'), hb)
        el = row('fixture-electron-like')
        check('Electron/Chromium-shaped KDE-appmenu exporter: bound by the compositor, toggles, shortcuts, submenu, activation',
              el.get('binding') == 'kde-appmenu' and el.get('menus') == ['File', 'View'] and el.get('toggles', 0) >= 5
              and el.get('shortcuts', 0) >= 3 and el.get('submenus', 0) >= 1 and (el.get('activate') or {}).get('observed'), el)
    elif expect == 'before':
        el = row('fixture-electron-like')
        check('NEGATIVE CONTROL (main): the Electron-shaped exporter offers no menu without the compositor protocol',
              el.get('mapped') and not el.get('menus'), el)
        for n in ('fixture-qt6', 'fixture-gtk3', 'fixture-gtk4'):
            r = row(n)
            check(f'NEGATIVE CONTROL (main): {n} has no toggle state or shortcut in the pills',
                  r.get('mapped') and r.get('toggles', 0) == 0 and r.get('shortcuts', 0) == 0, r)
        q = row('fixture-qt6')
        check('NEGATIVE CONTROL (main): the Qt fixture is paired by bus discovery, never by the compositor', q.get('binding') in (None, 'bus', 'registrar'), q)
        check('NEGATIVE CONTROL (main): the Qt tool window (no menubar) is handed the main window\'s menus',
              q.get('tool_window_menus') not in ([], None), q.get('tool_window_menus'))


def main():
    if 'live' not in sys.argv[1:] or os.environ.get('MIOS_LIVE_NESTED') != '1':
        print('SKIP: run with "live" and MIOS_LIVE_NESTED=1 against an owned nested MiOS session')
        return
    live_tier()
    print(f"{sum(o for _, o, _ in results)}/{len(results)} passed")
    sys.exit(0 if results and all(o for _, o, _ in results) else 1)


if __name__ == '__main__':
    main()
