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
        with open(PATH, encoding="utf-8") as source:
            tree = ast.parse(source.read())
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

    def test_system_table_renders_when_disk_and_load_probes_are_unavailable(self):
        m = load(); self._reset(m)
        if not m.RICH_AVAILABLE or not m.TEXTUAL_AVAILABLE:
            self.skipTest("rich/textual/psutil absent")
        m.IS_WINDOWS = False
        console = m.Console(width=120, record=True, color_system=None, theme=m._rich_theme)
        with mock.patch.object(m, "get_sys_info", return_value={
                 "os": "Linux", "host": "test-node", "kernel": "Linux",
                 "user": "mios", "uptime": "0h 0m", "cpu_model": "Unknown CPU"}), \
             mock.patch.object(m.psutil, "cpu_percent", side_effect=OSError("CPU probe unavailable")), \
             mock.patch.object(m.psutil, "virtual_memory", side_effect=OSError("memory probe unavailable")), \
             mock.patch.object(m.psutil, "disk_usage", side_effect=OSError("disk probe unavailable")), \
             mock.patch.object(m.os, "getloadavg", side_effect=OSError("load probe unavailable")), \
             mock.patch.object(m.socket, "socket", side_effect=OSError("network probe unavailable")):
            console.print(m.get_sys_info_table())
        rendered = console.export_text()
        self.assertIn("Unknown CPU", rendered)
        self.assertIn("Memory", rendered)
        self.assertIn("Load", rendered)
        self.assertIn("0%", rendered)


if __name__ == "__main__":
    unittest.main()
