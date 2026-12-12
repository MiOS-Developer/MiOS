#!/usr/bin/env python3
# AI-hint: Opt-in end-to-end check of a remote connection's own MiOS desktop (MIOS_REMOTE_DESKTOP_LIVE=1): the real `mios-gen remote-desktop vnc-serve`, wayvnc, the headless desktop and an RFB client on 127.0.0.1 -- nothing starts before sign-in, the display takes the client's size, pointer and keys arrive in it, a second connection comes back to the same windows, and neither input devices nor the user manager of the machine change.
# AI-related: tools/native/mios-gen/src/nested_headless.rs, tools/native/mios-gen/src/remote_desktop.rs, tests/fixtures/mios-vnc/rfb.py, usr/share/doc/mios/remote-desktop.md
# AI-functions: outer, Desk
# Runs as a normal user in a sandbox with its own /tmp (X11 sockets included) and process table; needs a graphics device,
# about 1 GB of memory, Hyprland, Quickshell, wayvnc and alacritty. MIOS_GEN_BIN and MIOS_WAYVNC_BIN select candidates
# (the wayvnc of automation/70-bake-wayvnc-upstream.sh: an older one keeps the desktop's own size on the first connection).
import json, os, shutil, subprocess, sys, tempfile, time, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests/fixtures/mios-vnc'))
GEN = os.environ.get('MIOS_GEN_BIN') or shutil.which('mios-gen')
WAYVNC = os.environ.get('MIOS_WAYVNC_BIN') or '/usr/libexec/mios/wayvnc/wayvnc'
LIVE = os.environ.get('MIOS_REMOTE_DESKTOP_LIVE') == '1'
PASSWORD = 'only-for-this-test'


def outer():
    """This file again, where its desktop can neither see nor leave anything in the machine's /tmp."""
    with tempfile.TemporaryDirectory(prefix='mios-rd-', dir=os.environ.get('TMPDIR')) as d:
        os.makedirs(d + '/.X11-unix')
        rc = subprocess.run(['bwrap', '--die-with-parent', '--unshare-pid', '--dev-bind', '/', '/', '--proc', '/proc',
                             '--bind', d, '/tmp', '--setenv', 'MIOS_RD_INNER', '1', '--setenv', 'TMPDIR', '/tmp',
                             '--', sys.executable, *sys.argv]).returncode
        time.sleep(1)  # the last programs of the desktop leave with the sandbox
        return rc


def machine():
    """What a remote desktop must not change: the input devices and the live session's environment."""
    names = sorted(l for l in Path('/proc/bus/input/devices').read_text().splitlines() if l.startswith('N:'))
    # Over the bus: systemctl's own connection does not work from another process table.
    env = subprocess.run(['busctl', '--user', '--json=short', 'get-property', 'org.freedesktop.systemd1',
                          '/org/freedesktop/systemd1', 'org.freedesktop.systemd1.Manager', 'Environment'],
                         capture_output=True, text=True, check=True,
                         env={**os.environ, 'XDG_RUNTIME_DIR': f'/run/user/{os.getuid()}'}).stdout
    return names, sorted(json.loads(env)['data'])


@unittest.skipUnless(LIVE and GEN and os.path.exists(WAYVNC), 'set MIOS_REMOTE_DESKTOP_LIVE=1 (needs a graphics device and 1 GB of memory)')
class Desk(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        base = cls.base = Path('/tmp/d')
        cls.rt, cls.desk = Path('/tmp/r'), Path('/tmp/r/md-remote')
        for p in (base / 'home/.config/mios', base / 'bin', base / 'root/usr/share', base / 'root/usr/libexec/mios/wayvnc', cls.rt):
            p.mkdir(parents=True, mode=0o700)
        (base / 'root/usr/share/mios').symlink_to(ROOT / 'usr/share/mios')
        (base / 'root/usr/lib').symlink_to(ROOT / 'usr/lib')
        (base / 'home/.config/mios/mios.toml').write_text('[remote.vnc]\nlisten_address = "127.0.0.1"\n[ports]\nstack_id = 2\n')
        # The account's password is not for tests: a throw-away one takes PAM's place in the rendered config.
        cls.script(base / 'root/usr/libexec/mios/wayvnc/wayvnc',
                   f'sed -i "s/^enable_pam=true/username=test\\npassword={PASSWORD}/" "$3"\nexec {WAYVNC} "$@"')
        # The user manager: the unit's own command, with what the unit takes away.
        cls.script(base / 'bin/systemctl', f'[ "$2" = start ] || exit 1\necho "$3" >> {base}/started\n'
                   f'setsid {GEN} nested-session --root {base}/root --target headless --seat remote > {base}/desk.log 2>&1 < /dev/null &')
        cls.env = {'PATH': f'{base}/bin:{Path(GEN).parent}:/usr/local/bin:/usr/bin', 'HOME': f'{base}/home', 'USER': 'test',
                   'LANG': 'C.UTF-8', 'XDG_RUNTIME_DIR': str(cls.rt), 'MIOS_HOST_TOML': '/nonexistent',
                   'MIOS_THEME_ROOT': str(ROOT), 'XDG_DATA_DIRS': f'{ROOT}/usr/share:/usr/local/share:/usr/share'}
        cls.before = machine()
        cls.log = open(base / 'vnc.log', 'w')
        cls.serve = subprocess.Popen([GEN, 'remote-desktop', 'vnc-serve', '--root', f'{base}/root'], env=cls.env,
                                     stdout=cls.log, stderr=subprocess.STDOUT)
        cls.ca = base / 'home/.local/state/mios/vnc/cert.pem'
        cls.wait(lambda: 'listening on' in (base / 'vnc.log').read_text(), 30)

    @classmethod
    def tearDownClass(cls):
        cls.serve.terminate()
        cls.serve.wait()
        cls.log.close()

    @staticmethod
    def script(path, body):
        path.write_text('#!/bin/bash\n' + body + '\n')
        path.chmod(0o755)

    @staticmethod
    def wait(ready, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if ready():
                return True
            time.sleep(0.2)
        return False

    def connect(self, password=PASSWORD):
        import rfb
        return rfb.Client('127.0.0.1', 28350, str(self.ca), 'test', password)

    def hyprctl(self, *args):
        d = json.loads((self.desk / 'session.json').read_text())
        env = {**self.env, 'XDG_RUNTIME_DIR': str(self.desk), 'HYPRLAND_INSTANCE_SIGNATURE': d['serve']['hypr_instance']}
        return subprocess.run(['hyprctl', *args], capture_output=True, text=True, env=env, timeout=10).stdout

    def test_a_connection_gets_a_desktop_of_its_own_and_comes_back_to_it(self):
        with self.assertRaises(PermissionError):
            self.connect('wrong')
        self.wait(lambda: False, 2)
        self.assertFalse((self.base / 'started').exists(), 'a desktop started before anybody signed in')

        c = self.connect()
        c.pump(40, on_layout=lambda c: c.want(1180, 700))
        self.assertEqual((self.base / 'started').read_text(), 'mios-desktop-session@remote.service\n')
        monitors = json.loads(self.hyprctl('-j', 'monitors'))
        self.assertEqual([(m['name'], m['width'], m['height']) for m in monitors], [('HEADLESS-MIOS', 1180, 700)])
        self.assertEqual(c.size, (1180, 700))

        # Pointer and keys arrive here.
        self.assertEqual(self.hyprctl('eval', "hl.exec_cmd('alacritty --class rd-test -e bash --norc')").strip(), 'ok')
        self.assertTrue(self.wait(lambda: 'rd-test' in self.hyprctl('-j', 'clients'), 20), 'no terminal')
        # (The app menu takes the keyboard when it appears with the first window, until the pointer enters the window.)
        c.pump(3)
        c.pointer(20, 600)
        c.pump(1)
        c.pointer(590, 350)
        c.pump(1)
        x, y = map(int, self.hyprctl('cursorpos').split(','))
        self.assertLessEqual(abs(x - 590) + abs(y - 350), 2)
        c.pump(2)
        c.type('touch /tmp/typed\n')
        self.assertTrue(self.wait(lambda: Path('/tmp/typed').exists(), 10), 'the keys did not arrive')

        # Nobody looks: nothing is drawn. The next connection finds the same windows.
        c.close()
        self.assertTrue(self.wait(lambda: not json.loads(self.hyprctl('-j', 'monitors'))[0]['dpmsStatus'], 20))
        c = self.connect()
        c.pump(4)
        self.assertEqual(c.size, (1180, 700))
        self.assertIn('rd-test', self.hyprctl('-j', 'clients'))
        self.assertEqual((self.base / 'started').read_text().count('\n'), 1)
        c.close()

        self.assertEqual(machine(), self.before)


if __name__ == '__main__':
    if LIVE and not os.environ.get('MIOS_RD_INNER'):
        sys.exit(outer())
    unittest.main(verbosity=2, warnings='ignore')
