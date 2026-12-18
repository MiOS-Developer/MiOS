#!/usr/bin/env python3
# AI-hint: task_1019: Hyprland+Quickshell ships as a second login session beside GNOME; both read the shared keymap tables; every Hyprland chord that is also a GNOME default is listed in [desktop.second_session].collisions with a resolution.
# AI-related: usr/share/mios/mios.toml [desktop.second_session], usr/share/mios/hyprland/hyprland.lua, usr/share/wayland-sessions/hyprland.desktop
import re
import tomllib
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# GNOME 50 default shortcuts that a Hyprland chord can collide with (normalised: modifiers upper, key lower-case).
GNOME_DEFAULTS = {
    "SUPER+space", "SUPER+v", "SUPER+p", "SUPER+escape", "SUPER+left", "SUPER+right", "SUPER+up", "SUPER+down",
    "SUPER+1", "SUPER+2", "SUPER+3", "SUPER+4", "SUPER+5", "SUPER+6", "SUPER+7", "SUPER+8", "SUPER+9",
    "print", "super+super_l",
}


def norm(chord):
    parts = [p.strip() for p in chord.split("+") if p.strip()]
    mods = sorted(p.upper() for p in parts[:-1])
    return "+".join(mods + [parts[-1].lower()]) if mods else parts[-1].lower()


GNOME_NORM = {norm(c) for c in GNOME_DEFAULTS}


def hyprland_chords(lua_text):
    out = set()
    for m in re.finditer(r'hl\.bind\("([^"]+)"', lua_text):
        out.add(norm(m.group(1).replace(" + ", "+").replace(" ", "")))
    return out


def audit(doc, lua_text, sessions_dir):
    """Return the list of problems; empty means the second session is complete."""
    problems = []
    ss = doc.get("desktop", {}).get("second_session")
    if not ss:
        return ["[desktop.second_session] is missing"]
    for sid in ss.get("hyprland_sessions", []) + [ss.get("gnome_session", "")]:
        if sid == ss.get("gnome_session"):
            continue  # GNOME's file ships with gnome-session, not this overlay
        if not (sessions_dir / f"{sid}.desktop").is_file():
            problems.append(f"no wayland-sessions file for {sid}")
    if not ss.get("hyprland_sessions"):
        problems.append("no Hyprland session listed")
    for table in ss.get("keymap_tables", []):
        node = doc
        for part in table.split("."):
            node = node.get(part) if isinstance(node, dict) else None
        if not node:
            problems.append(f"keymap table {table} is empty or missing")
    if not ss.get("keymap_tables"):
        problems.append("no keymap table named")
    listed = {}
    for row in ss.get("collisions", []):
        if not row.get("resolution", "").strip() or not row.get("gnome_default", "").strip():
            problems.append(f"collision {row.get('chord')} has no resolution")
        m = re.fullmatch(r"(.*\+)(\d)\.\.(\d)", row["chord"])
        chords = ([m.group(1) + str(n) for n in range(int(m.group(2)), int(m.group(3)) + 1)] if m else [row["chord"]])
        for c in chords:
            listed[norm(c)] = row
    for chord in sorted(hyprland_chords(lua_text) & GNOME_NORM):
        if chord not in listed:
            problems.append(f"Hyprland chord {chord} collides with a GNOME default and is not listed")
    return problems


class SecondSession(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        cls.lua = (ROOT / "usr/share/mios/hyprland/hyprland.lua").read_text()
        cls.sessions = ROOT / "usr/share/wayland-sessions"

    def test_complete(self):
        self.assertEqual(audit(self.doc, self.lua, self.sessions), [])

    def test_greeter_lists_session_dir(self):
        dirs = self.doc["desktop"]["greeter"]["session_dirs"]
        self.assertIn("/usr/share/wayland-sessions", dirs)
        self.assertIn(self.doc["desktop"]["second_session"]["gnome_session"], ("gnome",))

    def test_gnome_session_is_packaged(self):
        self.assertIn("gnome-session-wayland-session", (ROOT / "usr/share/mios/mios.toml").read_text())

    def test_missing_collision_row_is_caught(self):
        doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        rows = doc["desktop"]["second_session"]["collisions"]
        doc["desktop"]["second_session"]["collisions"] = [r for r in rows if r["chord"] != "SUPER+V"]
        self.assertTrue(any("super+v" in p.lower() for p in audit(doc, self.lua, self.sessions)))

    def test_empty_resolution_is_caught(self):
        doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        doc["desktop"]["second_session"]["collisions"][0]["resolution"] = " "
        self.assertTrue(audit(doc, self.lua, self.sessions))

    def test_unlisted_new_bind_is_caught(self):
        lua = self.lua + '\nhl.bind("SUPER + Tab", hl.dsp.focus({}))\nhl.bind("SUPER + 9", hl.dsp.focus({}))\n'
        doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        doc["desktop"]["second_session"]["collisions"] = [
            r for r in doc["desktop"]["second_session"]["collisions"] if r["chord"] != "SUPER+1..9"]
        self.assertTrue(any("super+2" in p.lower() for p in audit(doc, lua, self.sessions)))

    def test_absent_table_and_missing_session_file(self):
        self.assertTrue(audit({}, self.lua, self.sessions))
        doc = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())
        doc["desktop"]["second_session"]["hyprland_sessions"] = ["no-such-session"]
        self.assertTrue(audit(doc, self.lua, self.sessions))


if __name__ == "__main__":
    unittest.main()
