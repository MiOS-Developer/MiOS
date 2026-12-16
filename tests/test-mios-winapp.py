#!/usr/bin/env python3
"""Regression checks for PortableApps on the MiOS desktop."""
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

app = runpy.run_path(str(Path(__file__).resolve().parents[1]/"usr/bin/mios-winapp"))


class MenuTest(unittest.TestCase):
    def test_display_only(self):
        text = "[DisplayOptions]\r\nWindows7TaskbarIcon=True\r\nTheme=Blue\r\n[Other]\r\nWindows7TaskbarIcon=True\r\n"
        for encoding in ("latin1", "utf-8-sig", "utf-16"):
            new = app["linux_menu"](text.encode(encoding))
            self.assertEqual(new, text.replace("True", "False", 1).encode(encoding))
            self.assertEqual(app["linux_menu"](new), new)

    def test_missing(self):
        for raw in (b"", b"[Other]\n", b"[DisplayOptions]"):
            new = app["linux_menu"](raw)
            self.assertEqual(new.count(b"Windows7TaskbarIcon=False"), 1)
            self.assertEqual(app["linux_menu"](new), new)

    @patch("shutil.which", return_value="/usr/bin/bwrap")
    def test_shared(self, _):
        with tempfile.TemporaryDirectory() as tmp:
            data = Path(tmp)
            exe = data/"usb/PortableApps/PortableApps.com/PortableAppsPlatform.exe"
            ini = exe.parent/"Data/PortableAppsMenu.ini"
            ini.parent.mkdir(parents=True)
            original = b"[DisplayOptions]\nWindows7TaskbarIcon=True\n"
            ini.write_bytes(original)
            wrap = app["field_profile"](exe, data)
            self.assertEqual(ini.read_bytes(), original)
            self.assertEqual(wrap[-2], str(ini.parent))
            self.assertIn(b"Icon=False", (Path(wrap[-3])/ini.name).read_bytes())
            self.assertEqual(app["field_profile"](exe.with_name("7z.exe"), data), [])


if __name__ == "__main__":
    unittest.main()
