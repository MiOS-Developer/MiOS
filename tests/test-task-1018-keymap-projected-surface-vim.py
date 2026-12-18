#!/usr/bin/env python3
"""task_1018: [keymap] is the single SSOT for the three anchor bindings and the vim/emacs modes."""
import copy, tomllib, unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ANCHORS = {"close-window": "SUPER+q", "browser": "SUPER+b", "terminal": "SUPER+space"}


def load(path=ROOT / "usr/share/mios/mios.toml"):
    with open(path, "rb") as f:
        return tomllib.load(f)


def problems(km, known_actions):
    out = []
    if not km:
        return ["no [keymap]"]
    for a, chord in ANCHORS.items():
        b = km.get("bind", {}).get(a)
        if not b:
            out.append(f"anchor {a} missing")
        elif b.get("chord", "").lower() != chord.lower():
            out.append(f"anchor {a} chord {b.get('chord')}")
        elif b.get("action") not in known_actions:
            out.append(f"anchor {a} action unknown")
    for m in ("vim", "emacs"):
        if m not in km.get("modes", []) or not km.get("mode", {}).get(m, {}).get("move"):
            out.append(f"mode {m} incomplete")
    if set(km.get("anchors", [])) != set(ANCHORS):
        out.append("anchors list differs")
    return out


class Keymap(unittest.TestCase):
    def setUp(self):
        self.t = load()
        g = self.t["keybindings"]["global"]
        self.known = set(g["action_argv"]) | {"hypr:killactive", "exec:mios-terminal"}

    def test_shipped_keymap_is_complete(self):
        self.assertEqual(problems(self.t.get("keymap"), self.known), [])

    def test_removed_anchor_is_detected(self):
        for a in ANCHORS:
            km = copy.deepcopy(self.t["keymap"])
            del km["bind"][a]
            self.assertTrue(problems(km, self.known), a)

    def test_wrong_chord_and_missing_mode_detected(self):
        km = copy.deepcopy(self.t["keymap"])
        km["bind"]["close-window"]["chord"] = "SUPER+c"
        self.assertTrue(problems(km, self.known))
        km = copy.deepcopy(self.t["keymap"])
        del km["mode"]["vim"]
        self.assertTrue(problems(km, self.known))
        self.assertTrue(problems(None, self.known))


if __name__ == "__main__":
    unittest.main()
