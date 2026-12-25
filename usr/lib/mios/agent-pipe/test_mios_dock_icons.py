# AI-hint: Checks the pixels of the capsule shape that an offscreen Quickshell draws with GlassSurface.
# AI-related: usr/share/mios/quickshell/GlassSurface.qml
"""Actual Qt capsule pixel checks."""
import os
import pathlib
import shutil
import subprocess
import tempfile
import time
import unittest
from PIL import Image

ROOT=pathlib.Path(__file__).resolve().parents[4]
SHELL=ROOT/"usr/share/mios/quickshell"

@unittest.skipUnless(shutil.which("quickshell"),"Quickshell required")
class CapsuleTest(unittest.TestCase):
    def test_actual_qt_capsule_alpha(self):
        with tempfile.TemporaryDirectory(prefix="mios-search-capsule-",dir="/var/tmp") as tmp:
            d=pathlib.Path(tmp);shutil.copytree(SHELL,d/"qs",symlinks=True);(d/"run").mkdir(mode=0o700)
            image=d/"capsule.png";shell=d/"qs/shell.qml"
            shell.write_text('''import QtQuick
import QtQuick.Window
import Quickshell
ShellRoot {
    property Window proof: Window {
        visible:true
        width:160
        height:70
        color:"transparent"
        GlassSurface {
            id:pill
            anchors.fill:parent
            radius:Glass.capsule(width,height)
            color:"red"
            Timer {
                interval:500
                running:true
                onTriggered:pill.grabToImage(result => result.saveToFile("FILE"))
            }
        }
    }
}'''.replace("FILE",str(image)))
            env={k:v for k,v in os.environ.items() if k not in ("WAYLAND_DISPLAY","DISPLAY","HYPRLAND_INSTANCE_SIGNATURE")}
            env.update(XDG_RUNTIME_DIR=str(d/"run"),HOME=str(d),QT_QPA_PLATFORM="offscreen",MIOS_TOML_GET="/usr/bin/mios-toml-get")
            with (d/"log").open("w") as out:
                proc=subprocess.Popen(["quickshell","--path",str(shell)],env=env,stdout=out,stderr=subprocess.STDOUT)
                try:
                    for _ in range(60):
                        if image.exists():break
                        if proc.poll() is not None:break
                        time.sleep(.1)
                    self.assertTrue(image.exists(),(d/"log").read_text()[-2000:])
                    with Image.open(image).convert("RGBA") as pixels:
                        self.assertEqual(pixels.size,(160,70))
                        self.assertLess(pixels.getpixel((24,0))[3],40)
                        self.assertGreater(pixels.getpixel((80,2))[3],220)
                        self.assertGreater(pixels.getpixel((1,35))[3],100)
                finally:
                    proc.terminate();proc.wait(timeout=8)
        source=(SHELL/"Search.qml").read_text()
        self.assertIn("radius: Glass.capsule(width, Math.min(height, searchWindow.theme.searchRowHeight + 2 * Glass.panelPad))",source)

if __name__=="__main__":unittest.main()
