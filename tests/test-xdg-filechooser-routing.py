#!/usr/bin/env python3
# AI-hint: Opt-in check (MIOS_LIVE_FILECHOOSER=1) on a running MiOS Hyprland desktop: file and folder dialogs open as GTK portal windows. The routes themselves are checked in mios-tests.
# AI-related: etc/xdg/xdg-desktop-portal/portals.conf, src/mios-rs/mios-tests/src/hyprland_and_3d/bindings.rs
import json
import os
import subprocess
import time
import unittest
import uuid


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
