#!/usr/bin/env python3
"""Task 1727: bare `except:` in the monitor must be typed. Run: python3 <file>."""
import ast, importlib.util, os, sys, unittest
from unittest import mock

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DIR = os.path.join(ROOT, "usr", "libexec", "mios")
PATH = next((os.path.join(DIR, n) for n in ("MiOS-Mon.py", "mios-mon.py")
             if os.path.exists(os.path.join(DIR, n))), None)


def load():
    sys.path.insert(0, DIR)
    spec = importlib.util.spec_from_file_location("mios_mon_t1727", PATH)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class T(unittest.TestCase):
    def test_no_bare_except(self):
        tree = ast.parse(open(PATH).read())
        bare = [n.lineno for n in ast.walk(tree)
                if isinstance(n, ast.ExceptHandler) and n.type is None]
        self.assertEqual(bare, [])

    def _reset(self, m):
        m._SYS_INFO_CACHE = None

    def test_missing_files_still_handled(self):
        m = load(); self._reset(m)
        m.IS_WINDOWS = False
        with mock.patch("builtins.open", side_effect=FileNotFoundError):
            info = m.get_sys_info()
        self.assertEqual(info["uptime"], "0h 0m")
        self.assertEqual(info["cpu_model"], "Unknown CPU")

    def test_keyboardinterrupt_propagates_sysinfo(self):
        m = load(); self._reset(m)
        m.IS_WINDOWS = False
        with mock.patch("builtins.open", side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                m.get_sys_info()

    def test_cached_uptime_paths(self):
        m = load(); self._reset(m)
        m.IS_WINDOWS = False
        m._SYS_INFO_CACHE = {"os": "x"}
        with mock.patch("builtins.open", side_effect=OSError):
            self.assertEqual(m.get_sys_info()["uptime"], "0h 0m")
        with mock.patch("builtins.open", side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                m.get_sys_info()

    def test_telemetry_disk_and_loadavg(self):
        m = load()
        if not m.TEXTUAL_AVAILABLE:
            self.skipTest("psutil/textual absent")
        m.IS_WINDOWS = False
        with mock.patch.object(m.psutil, "disk_usage", side_effect=OSError), \
             mock.patch.object(m.os, "getloadavg", side_effect=OSError):
            r = m.get_telemetry()
        self.assertEqual((r[2], r[3], r[4]), (0, 0, "-"))
        with mock.patch.object(m.psutil, "disk_usage", side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                m.get_telemetry()


if __name__ == "__main__":
    unittest.main()
