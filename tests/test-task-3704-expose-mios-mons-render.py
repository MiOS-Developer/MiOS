#!/usr/bin/env python3
"""Task 3704: every [mons] / [mons.game] setting has a configurator field with its allowed values."""
import copy
import pathlib
import tomllib
import unittest

ROOT = pathlib.Path(__file__).resolve().parent.parent
SSOT = tomllib.loads((ROOT / "usr/share/mios/mios.toml").read_text())


def field_table():
    out = {}
    def walk(n):
        if isinstance(n, dict):
            if isinstance(n.get("fields"), list):
                for f in n["fields"]:
                    if isinstance(f, dict) and "key" in f:
                        out[f["key"]] = f
            for v in n.values():
                walk(v)
    walk(SSOT)
    return out


FIELDS = field_table()


def check(key, value):
    """Return an error string when the configurator field forbids value."""
    f = FIELDS.get("mons." + key)
    if f is None:
        return "no field"
    if "options" in f and value not in f["options"]:
        return "not an option"
    if isinstance(value, int) and not isinstance(value, bool):
        if "min" in f and value < f["min"]:
            return "below min"
        if "max" in f and value > f["max"]:
            return "above max"
    return None


def apply(settings, key, value):
    """Apply an edit; on rejection return the settings untouched."""
    if check(key, value):
        return settings
    new = copy.deepcopy(settings)
    new[key] = value
    return new


class MonsFields(unittest.TestCase):
    def test_every_scalar_setting_has_a_field(self):
        mons = SSOT["mons"]
        for scope, table in (("", mons), ("game.", mons["game"])):
            for k, v in table.items():
                if isinstance(v, (dict, list)) and not (scope == "" and k == "palette"):
                    if k not in ("palette",):
                        continue
                self.assertIn("mons." + scope + k, FIELDS, scope + k)

    def test_defaults_satisfy_their_fields(self):
        for k, v in SSOT["mons"].items():
            if isinstance(v, (int, str)) and "mons." + k in FIELDS:
                self.assertIsNone(check(k, v), k)
        for k, v in SSOT["mons"]["game"].items():
            if isinstance(v, int):
                self.assertIsNone(check("game." + k, v), k)

    def test_valid_edits_round_trip(self):
        s = {k: v for k, v in SSOT["mons"].items() if not isinstance(v, (dict, list))}
        for key, val in (("renderer", "braille"), ("color", "rgb"), ("scale", 8), ("tick_ms", 16)):
            s = apply(s, key, val)
            self.assertEqual(s[key], val)

    def test_invalid_edits_change_nothing(self):
        s = {k: v for k, v in SSOT["mons"].items() if not isinstance(v, (dict, list))}
        for key, val in (("renderer", "sixel"), ("color", "neon"), ("tick_ms", 0), ("scale", 3 + 99)):
            self.assertIsNotNone(check(key, val), key)
            self.assertEqual(apply(s, key, val), s)


if __name__ == "__main__":
    unittest.main()
