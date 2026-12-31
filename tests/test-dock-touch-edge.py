#!/usr/bin/env python3
# AI-hint: Touchscreen bottom-edge swipe (registry gesture touch:edge:bottom:up): runs the JavaScript of the shipped QML (the sensor's touch handlers in DockHotZone.qml, the arming expression in Sidebar.qml) in node against synthetic contacts and keymap lines, and checks the gesture name against the generated compositor policy and the gate. Negative controls: planted mutants of the same source must fail the same scenarios. It proves the decision logic only: no Qt, no compositor and no touch hardware are involved.
# AI-related: usr/share/mios/quickshell/DockHotZone.qml, usr/share/mios/quickshell/Sidebar.qml, usr/share/mios/hyprland/hyprland.lua, src/mios-rs/mios-gate/src/keybinds.rs, usr/share/mios/mios.toml [keybindings.global]
# AI-functions: Arming, Sensor, Wiring
import json
import pathlib
import re
import shutil
import subprocess
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
QS = ROOT / "usr/share/mios/quickshell"
ZONE = (QS / "DockHotZone.qml").read_text(encoding="utf-8")
SIDEBAR = (QS / "Sidebar.qml").read_text(encoding="utf-8")
NODE = shutil.which("node")
GESTURE = "touch:edge:bottom:up"


def balanced(src, start, opener="{", closer="}"):
    """The text from `start` (an opener) to its matching closer, inclusive."""
    depth, i = 0, start
    while i < len(src):
        depth += {opener: 1, closer: -1}.get(src[i], 0)
        i += 1
        if depth == 0:
            return src[start:i]
    raise AssertionError("unbalanced")


def arming_expression(sidebar):
    m = re.search(r"readonly property bool touchEdgeBound:\s*", sidebar)
    assert m, "Sidebar.qml states no touchEdgeBound"
    head = balanced(sidebar, m.end(), "(", ")")            # (theme.keymap || [])
    rest = sidebar[m.end() + len(head):]
    call = rest.index("(")
    return head + rest[:call] + balanced(rest, call, "(", ")")


def handler(zone, name):
    m = re.search(name + r":\s*(\(points\)\s*=>\s*)", zone)
    assert m, name
    body = zone[m.end():]
    return m.group(1) + (balanced(body, 0) if body.startswith("{") else body.split("\n", 1)[0])


def node(script):
    out = subprocess.run([NODE, "-e", script], capture_output=True, text=True, timeout=30)
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout)


def armed(lines, sidebar=SIDEBAR):
    token = re.search(r'readonly property string touchEdgeGesture:\s*"([^"]+)"', sidebar).group(1)
    return node(f"const theme={{keymap:{json.dumps(lines)}}};const touchEdgeGesture={json.dumps(token)};"
                f"console.log(JSON.stringify({arming_expression(sidebar)}))")


# Each scenario: events in order, [kind, [[startX, startY, x, y], ...]]. The strip is 8 px tall, so a contact
# starts at y 0..8 and a point above the strip has a negative y. swipeDistance is 56.
SCENARIOS = {
    "swipe": [["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 104, -60]]]],
    "short": [["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 100, -40]]]],
    "sideways": [["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 260, -60]]]],
    "downward": [["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 100, 70]]]],
    "cancelled": [["press", [[100, 4, 100, 4]]], ["cancel", [[100, 4, 100, -60]]]],
    "two_contacts": [["press", [[100, 4, 100, 4]]], ["press", [[300, 4, 300, 4]]],
                     ["release", [[300, 4, 300, -60]]], ["release", [[100, 4, 100, -60]]]],
    "two_at_once": [["press", [[100, 4, 100, 4], [300, 4, 300, 4]]],
                    ["release", [[100, 4, 100, -60], [300, 4, 300, -60]]]],
    "swipe_after_cancel": [["press", [[100, 4, 100, 4]]], ["cancel", [[100, 4, 100, -20]]],
                           ["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 100, -60]]]],
    "swipe_after_two": [["press", [[100, 4, 100, 4]]], ["press", [[300, 4, 300, 4]]],
                        ["release", [[300, 4, 300, -60]]], ["release", [[100, 4, 100, -60]]],
                        ["press", [[100, 4, 100, 4]]], ["release", [[100, 4, 100, -60]]]],
}
EXPECTED = {"swipe": 1, "short": 0, "sideways": 0, "downward": 0, "cancelled": 0, "two_contacts": 0,
            "two_at_once": 0, "swipe_after_cancel": 1, "swipe_after_two": 1}


def fired(zone=ZONE):
    """How often each scenario emits edgeSwipe(), driving the handlers of `zone` as written."""
    reset = re.search(r"function reset\(\)\s*", zone)
    assert reset, "DockHotZone.qml states no reset()"
    return node(f"""
const scenarios = {json.dumps(SCENARIOS)};
const out = {{}};
for (const [name, events] of Object.entries(scenarios)) {{
    let down = 0, single = false;
    const zone = {{ swipeDistance: 56, count: 0, edgeSwipe() {{ this.count++ }} }};
    function reset() {balanced(zone, reset.end())}
    const on = {{ press: {handler(zone, "onPressed")}, release: {handler(zone, "onReleased")},
                 cancel: {handler(zone, "onCanceled")} }};
    for (const [kind, points] of events)
        on[kind](points.map(p => ({{ startX: p[0], startY: p[1], x: p[2], y: p[3] }})));
    out[name] = zone.count;
}}
console.log(JSON.stringify(out));
""")


def line(touch):
    return {"keyboard": "SUPER + Space", "mouse": "none", "touch": touch, "touchpad": "none", "label": "App drawer"}


@unittest.skipUnless(NODE, "node runs the QML's JavaScript")
class Arming(unittest.TestCase):
    def test_a_row_that_states_the_gesture_arms_the_sensor(self):
        self.assertIs(armed([line("none"), line(GESTURE)]), True)
        self.assertIs(armed([line("touch:swipe:3:down / " + GESTURE)]), True)
        self.assertIs(armed([{"label": "nested", "devices": {"touch": GESTURE}}]), True)

    def test_none_on_every_row_leaves_no_sensor(self):
        self.assertIs(armed([line("none"), line("none")]), False)
        self.assertIs(armed([]), False)
        self.assertIs(armed([line("touch:edge:top:down"), line("touch:swipe:3:down"), {"label": "no column"}]), False)
        self.assertIs(armed([line("SUPER + " + GESTURE)]), False, "a modified touch chord is not this gesture")

    def test_planted_always_armed_sensor_is_detected(self):
        mutant = SIDEBAR.replace("t.trim() === touchEdgeGesture", "t.trim() !== ''")
        self.assertNotEqual(mutant, SIDEBAR)
        for unbound in ("none", "touch:swipe:3:down"):
            self.assertIs(armed([line(unbound)], mutant), True, "the mutant arms on any touch column")
            self.assertIs(armed([line(unbound)]), False)


@unittest.skipUnless(NODE, "node runs the QML's JavaScript")
class Sensor(unittest.TestCase):
    def test_one_contact_that_ends_a_dock_height_above_the_edge_is_the_swipe_and_nothing_else_is(self):
        self.assertEqual(fired(), EXPECTED)

    def test_planted_mutants_fail_the_same_scenarios(self):
        mutants = {
            "fires on a cancelled sequence": (ZONE.replace("onCanceled: (points) => reset()",
                                                           "onCanceled: (points) => zone.edgeSwipe()"), "cancelled"),
            "a cancel leaves the contact counted": (ZONE.replace("onCanceled: (points) => reset()",
                                                                  "onCanceled: (points) => undefined"), "swipe_after_cancel"),
            "two contacts count as one": (ZONE.replace("if (!one) return", ""), "two_contacts"),
            "any upward travel is enough": (ZONE.replace("up >= zone.swipeDistance && ", ""), "short"),
            "a sideways drag is a swipe": (ZONE.replace(" && up > across", ""), "sideways"),
        }
        for what, (mutant, scenario) in mutants.items():
            with self.subTest(what):
                self.assertNotEqual(mutant, ZONE, "the mutation must apply")
                self.assertNotEqual(fired(mutant)[scenario], EXPECTED[scenario])


class Wiring(unittest.TestCase):
    def test_the_sensor_exists_only_while_armed_and_reserves_nothing_of_its_own(self):
        self.assertRegex(ZONE, r"\n\s*visible: active \|\| touchEdge\n")
        self.assertRegex(ZONE, r"\n\s*enabled: zone\.touchEdge\n")
        self.assertRegex(ZONE, r"\n\s*mouseEnabled: false\n")
        self.assertRegex(ZONE, r"\n\s*exclusiveZone: active \? \(overlay \? 0 : theme\.edgeMargin\) : -1\n")
        self.assertRegex(ZONE, r"\n\s*implicitHeight: touchEdge && !overlay \? .* : revealHeight\n")
        self.assertRegex(SIDEBAR, r"\n\s*touchEdge: root\.touchEdgeBound && ")

    def test_the_shell_reports_the_gesture_to_the_compositor_policy_and_runs_nothing_itself(self):
        m = re.search(r"onEdgeSwipe:\s*(.*?\]\))", SIDEBAR, re.S)
        self.assertIsNotNone(m)
        call = m.group(1)
        self.assertIn('"/usr/bin/hyprctl", "eval"', call)
        self.assertIn("MIOS_INPUT_POLICY", call)
        self.assertIn("p.gesture('\" + root.touchEdgeGesture + \"')", call)
        for own in ("drawer", "shellState", "mios-inputd"):
            self.assertNotIn(own, call)

    def test_shell_gate_and_generated_policy_name_the_same_gesture(self):
        self.assertIn(f'readonly property string touchEdgeGesture: "{GESTURE}"', SIDEBAR)
        gate = (ROOT / "src/mios-rs/mios-gate/src/keybinds.rs").read_text(encoding="utf-8")
        self.assertIn(f'const SHELL_TOUCH_GESTURE: &str = "{GESTURE}";', gate)
        lua = (ROOT / "usr/share/mios/hyprland/hyprland.lua").read_text(encoding="utf-8")
        entries = re.findall(r'^ gestures\["(touch:[^"]+)"\]=', lua, re.M)
        self.assertEqual(entries, [GESTURE], "the vendor registry binds this one touchscreen gesture")
        self.assertIn("gesture=gesture", lua)
        self.assertNotIn(f'direction="up",action={{finish=function(e) if e and e.cancelled then return end gesture("{GESTURE}")',
                         lua, "a touchscreen gesture is never registered as a touchpad hl.gesture")


if __name__ == "__main__":
    unittest.main()
