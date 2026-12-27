#!/usr/bin/env python3
"""Task 3625: the [terminal.desktop] SSOT family exists with one coherent schema."""
import pathlib, tomllib, unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SSOT = ROOT / "usr/share/mios/mios.toml"
ENVS = ["sysrescue", "vm", "wsl", "cloud", "windows"]


def load(text=None):
    return tomllib.loads(text if text is not None else SSOT.read_text())


def problems(d):
    out = []
    td = d.get("terminal", {}).get("desktop")
    if not td:
        return ["terminal.desktop missing"]
    if "layout" not in td:
        out.append("terminal.desktop.layout missing")
    views = td.get("views", {})
    order = td.get("layout", {}).get("views_order", [])
    for v in order:
        if v not in views:
            out.append("view %s listed but not defined" % v)
    for e in td.get("environments", []):
        if e not in td.get("env", {}):
            out.append("env %s has no table" % e)
    if ("monitor" in d.get("terminal", {}) or any(k in d.get("terminal", {}) for k in ("socket_root", "start_directory", "default_action")) or any(k in d.get("keybindings", {}) for k in ("socket_name", "terminal_session")) or any(k in d.get("terminal", {}).get("windows", {}) for k in ("socket_name", "session_name")) or "window_name" in d.get("mcp", {}).get("agents", {}).get("observation", {}) or "dashboard" in d or "btop" in d or "layout" in (ws := d.get("mcp", {}).get("tmux", {}).get("workspace", {})) or any(k in ws for k in ("head_percent", "desktop_head_percent", "desktop_min_columns", "desktop_min_rows", "portrait_ratio_percent", "minimum_head_rows", "worker_layout", "worker_min_columns", "worker_min_rows", "workers_window_name", "window_name"))): out.append("legacy desktop keys or workspace geometry remain")
    return out


class T(unittest.TestCase):
    def test_family_present_and_consistent(self):
        d = load()
        self.assertEqual(problems(d), [])
        self.assertEqual(d["terminal"]["desktop"]["environments"], ENVS)

    def test_views_match_panel_options(self):
        d = load()
        v = d["terminal"]["desktop"]["views"]
        self.assertIn(d["terminal"]["desktop"]["views"]["agents"]["panel"]["default_view"], v)

    def test_configurator_exposes_keys(self):
        self.assertIn('"terminal.desktop.views.agents.order"', SSOT.read_text())

    def test_negative_missing_family(self):
        d = load(); del d["terminal"]["desktop"]
        self.assertTrue(problems(d))

    def test_negative_undefined_view_and_env(self):
        d = load()
        d["terminal"]["desktop"]["layout"]["views_order"].append("ghost")
        del d["terminal"]["desktop"]["env"]["vm"]
        p = problems(d)
        self.assertIn("view ghost listed but not defined", p)
        self.assertIn("env vm has no table", p)

    def test_negative_duplicated_head_percent(self):
        d = load()
        d["mcp"]["tmux"]["workspace"]["head_percent"] = 38
        self.assertIn("legacy desktop keys or workspace geometry remain", problems(d))


if __name__ == "__main__":
    unittest.main()
