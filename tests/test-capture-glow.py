#!/usr/bin/env python3
"""Native capture glow: deterministic layer order, actual Qt shader pixels, shared palette."""
import json
import os
import pathlib
import shutil
import subprocess
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
QS = ROOT / "usr/share/mios/quickshell"


class CaptureGlow(unittest.TestCase):
    def test_layer_order_and_input_transparency(self):
        config = (QS / "Config.qml").read_text()
        block = config[config.index("id: captureGlow"):]
        self.assertIn("WlrLayershell.layer: WlrLayer.Top", block)
        self.assertIn("mask: QS.Region { width: 0; height: 0 }", block)
        self.assertIn("WlrLayershell.keyboardFocus: WlrKeyboardFocus.None", block)
        self.assertIn("shellRoot.flatFeedbackAllowed(shellRoot.feedbackNow)", block)
        for file in ("Sidebar.qml", "Search.qml", "PanelWindow.qml"):
            self.assertIn("WlrLayershell.layer: WlrLayer.Overlay", (QS / file).read_text())

    def test_palette_is_resolved_from_shared_agent_spec(self):
        glass = (QS / "Glass.qml").read_text()
        start = glass.index("function capturePalette(")
        stop = glass.index("\n    }", start) + len("\n    }")
        source = glass[start:stop]
        self.assertIn('table("nanokvm.ai_mode.agent_glow")', glass)
        self.assertIn('capturePalette(captureGlowSpec.palette, palette)', glass)
        script = '''
const assert = require("assert"), vm = require("vm");
const resolve = vm.runInNewContext("(" + SOURCE + ")");
const palette = {cursor:"#123456", accent:"#abcdef", ansi_12_bright_blue:"#0000ff"};
assert.deepStrictEqual(Array.from(resolve(["cursor","ansi_12_bright_blue","accent"],palette)),["#123456","#0000ff","#abcdef"]);
for (const invalid of [[],["cursor"],["cursor","missing"],["cursor","#xxff00"],"cursor"]) {
  assert.deepStrictEqual(Array.from(resolve(invalid,palette)),[]);
}
assert.deepStrictEqual(Array.from(resolve(["cursor","#11223344"],palette)),["#123456","#11223344"]);
'''.replace("SOURCE", json.dumps(source))
        subprocess.run(["node", "-e", script], check=True)

    def test_real_shader_pixels(self):
        # Xvfb is a throwaway display; this never screenshots the user's real Wayland session.
        qmlscene = shutil.which("qmlscene") or "/usr/lib64/qt6/bin/qmlscene"
        if not pathlib.Path(qmlscene).is_file() or not shutil.which("xvfb-run"):
            self.skipTest("Qt Quick scene runner/Xvfb unavailable")
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("Pillow unavailable")
        with tempfile.TemporaryDirectory(prefix="mios-capture-glow-") as tmp:
            p = pathlib.Path(tmp)
            (p / "Probe.qml").write_text(f'''
import QtQuick
import QtQuick.Window
import "{QS.as_uri()}" as MiOS
Window {{
    visible: true; width: 200; height: 120; color: "transparent"
    MiOS.CaptureGlow {{
        id: glow
        windowWidth: 160; windowHeight: 80; rounding: 12
        glowWidth: 4; bloomWidth: 20; phase: 0
        paletteStops: ["#FF0000", "#0000FF", "#00FF00"]
    }}
    Timer {{ interval: 350; running: true; onTriggered: glow.grabToImage(function(result) {{
        if (!result.saveToFile("{p}/red.png")) Qt.exit(2)
        glow.phase=1/3; next.start()
    }}) }}
    Timer {{ id: next; interval: 250; onTriggered: glow.grabToImage(function(result) {{
        if (!result.saveToFile("{p}/blue.png")) Qt.exit(3)
        Qt.quit()
    }}) }}
    Timer {{ interval: 10000; running: true; onTriggered: Qt.exit(4) }}
}}
''')
            env = dict(os.environ, QT_QPA_PLATFORM="xcb", QSG_RHI_BACKEND="opengl", LIBGL_ALWAYS_SOFTWARE="1")
            result = subprocess.run(["xvfb-run", "-a", qmlscene, str(p / "Probe.qml")],
                                    env=env, timeout=15, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            red = Image.open(p / "red.png").convert("RGBA")
            blue = Image.open(p / "blue.png").convert("RGBA")
            self.assertEqual(red.size, (200, 120))
            # Zero interior coverage, exact outer boundary zero, monotonic outward feather.
            for pt in [(100, 60), (100, 21), (100, 0), (0, 60), (199, 60)]:
                self.assertEqual(red.getpixel(pt)[3], 0)
            self.assertGreater(red.getpixel((100, 18))[3], red.getpixel((100, 12))[3])
            self.assertGreater(red.getpixel((100, 12))[3], red.getpixel((100, 5))[3])
            self.assertGreater(red.getpixel((100, 18))[0], red.getpixel((100, 18))[2])
            self.assertGreater(blue.getpixel((100, 18))[2], blue.getpixel((100, 18))[0])


if __name__ == "__main__":
    unittest.main()
