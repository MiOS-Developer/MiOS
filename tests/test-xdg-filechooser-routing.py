#!/usr/bin/env python3
# AI-hint: Guard native portal FileChooser/AppChooser routing under Hyprland. The installed GNOME backend advertises these interfaces in gnome.portal but can fail to implement them without a GNOME session. GTK implements both; preserve the Hyprland capture and independent Secret routes.
# AI-related: etc/xdg/xdg-desktop-portal/portals.conf
import configparser
import json
import os
from pathlib import Path
import subprocess
import time
import unittest
import uuid


ROOT = Path(__file__).resolve().parents[1]
CONFIG = ROOT / 'etc/xdg/xdg-desktop-portal/portals.conf'
PREFIX = 'org.freedesktop.impl.portal.'


class PortalRouting(unittest.TestCase):
    def setUp(self):
        parser = configparser.ConfigParser(interpolation=None)
        parser.optionxform = str
        parser.read(CONFIG)
        self.preferred = parser['preferred']

    def test_gtk_file_and_app_chooser(self):
        # An advertised interface is not proof a session-dependent backend
        # exports it. The GTK implementation must be selected explicitly.
        for interface in ('FileChooser', 'AppChooser'):
            with self.subTest(interface=interface):
                self.assertEqual(self.preferred.get(PREFIX + interface), 'gtk')

    def test_screen_capture_and_secret_routes_preserved(self):
        default = self.preferred['default'].split(';')
        self.assertEqual(default, ['hyprland', 'gnome', 'gtk'])
        for interface in ('ScreenCast', 'Screenshot', 'GlobalShortcuts'):
            with self.subTest(interface=interface):
                self.assertEqual(self.preferred.get(PREFIX + interface, default[0]).split(';')[0], 'hyprland')
        self.assertEqual(self.preferred[PREFIX + 'Secret'], 'gnome-keyring')


@unittest.skipUnless(os.environ.get('MIOS_LIVE_FILECHOOSER') == '1',
                     'opt in on a running MiOS Hyprland desktop')
class LiveChooser(unittest.TestCase):
    def test_file_and_folder_popup_windows(self):
        """Popup-only canary; no accepted selection, application chooser or drag/drop."""
        # Use the existing operator portal, not a second portal in its runtime
        # dir. Open only uniquely named disposable requests and close our handles.
        from gi.repository import Gio, GLib
        bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
        for directory in (False, True):
            with self.subTest(directory=directory):
                kind = 'folder' if directory else 'file'
                token = 'mios_canary_' + uuid.uuid4().hex
                title = 'MiOS disposable ' + kind + ' chooser ' + token
                opts = {'handle_token': GLib.Variant('s', token),
                        'directory': GLib.Variant('b', directory)}
                path, = bus.call_sync(
                    'org.freedesktop.portal.Desktop', '/org/freedesktop/portal/desktop',
                    'org.freedesktop.portal.FileChooser', 'OpenFile',
                    GLib.Variant('(ssa{sv})', ('', title, opts)),
                    GLib.VariantType.new('(o)'), Gio.DBusCallFlags.NONE, 5000, None).unpack()
                try:
                    for _ in range(40):
                        clients = json.loads(subprocess.check_output(
                            ['hyprctl', 'clients', '-j'], text=True, timeout=5))
                        if any(c.get('title') == title and c.get('class') == 'xdg-desktop-portal-gtk'
                               for c in clients):
                            break
                        time.sleep(0.25)
                    else:
                        self.fail(f'{kind} request did not produce a GTK portal dialog')
                finally:
                    bus.call_sync('org.freedesktop.portal.Desktop', path,
                                  'org.freedesktop.portal.Request', 'Close',
                                  None, None, Gio.DBusCallFlags.NONE, 5000, None)


if __name__ == '__main__':
    unittest.main()
