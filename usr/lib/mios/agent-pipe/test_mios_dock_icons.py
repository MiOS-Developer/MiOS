"""Bounded PNG proofs and actual Qt capsule pixel checks."""
import hashlib
import io
import json
import os
import pathlib
import runpy
import shutil
import subprocess
import tempfile
import time
import unittest
from PIL import Image

ROOT=pathlib.Path(__file__).resolve().parents[4]
M=runpy.run_path(str(ROOT/"usr/libexec/mios/mios-dock-icon-assets"))
SHELL=ROOT/"usr/share/mios/quickshell"

class IconTest(unittest.TestCase):
    def test_verified_agent_asset_and_corrupt_file_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            root=pathlib.Path(tmp);directory=root/"mios-agent-apps-icons";directory.mkdir(mode=0o700)
            out=io.BytesIO();Image.new("RGBA",(16,16),(255,0,0,255)).save(out,format="PNG")
            data=out.getvalue();sha=hashlib.sha256(data).hexdigest();asset=directory/("test-"+sha+".png");asset.write_bytes(data)
            receipt={"schema_version":1,"image_id":"sha256:"+"a"*64,"image_digest":"sha256:"+"b"*64,"apps":[
                {"id":"test","desktop_id":"mios-agent-apps.test.desktop","payload_present":True,
                 "icon_asset":{"file":asset.name,"sha256":sha,"width":16,"height":16}}]}
            (root/"mios-agent-apps-catalog.json").write_text(json.dumps(receipt))
            self.assertEqual(M["verify_agent_assets"](root)["test"]["sha256"],sha)
            asset.write_bytes(data+b"corrupt")
            self.assertEqual(M["verify_agent_assets"](root),{})
            asset.unlink();asset.symlink_to("/etc/passwd")
            self.assertEqual(M["verify_agent_assets"](root),{})

    def test_cross_origin_and_oversized_raster_rejected(self):
        with self.assertRaises(ValueError):
            M["bounded_get"]("https://other.tail.ts.net/favicon.ico",("https","correct.tail.ts.net",None),32,"image/png")
        stream=io.BytesIO();Image.new("RGBA",(2048,1)).save(stream,format="PNG")
        with self.assertRaises(ValueError):M["raster"](stream.getvalue())

    def test_shared_front_door_cannot_borrow_other_app_icon(self):
        cfg={"tailscale":{"services":{"alpha":{"routes":["portal"]},"beta":{"routes":["portal"]}},
             "serve":{"routes":{"portal":{"upstream":"portal_port","front_door":True,"proto":"https"}}}},
             "ports":{"portal_port":8700},"desktop":{"launchers":{}}}
        _,_,allow,_=M["service_meta"](cfg,"alpha",{"icon":"applications-internet","local_port":8700})
        self.assertFalse(allow)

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
