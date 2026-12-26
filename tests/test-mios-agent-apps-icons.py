#!/usr/bin/env python3
"""Bounded official icon projection tests; no Podman or vendor payload execution."""
import io
from pathlib import Path
import runpy
import struct
import unittest

M = runpy.run_path(str(Path(__file__).resolve().parents[1] / "tools/mios-agent-apps-dock-catalog.py"))
normalize = M["normalize_png"]
association = M["validate_icon_association"]

class IconTests(unittest.TestCase):
    def test_vendor_metadata_matches_exact_png(self):
        association("/usr/share/applications/a.desktop","foo","/usr/share/icons/foo.png",
                    b"[Desktop Entry]\nIcon=foo\n")
        for icon, path in [("bar","/usr/share/icons/foo.png"),("foo","/usr/share/icons/bar.png")]:
            with self.assertRaises(ValueError):
                association("/usr/share/applications/a.desktop",icon,path,b"[Desktop Entry]\nIcon=foo\n")
        association("/opt/mios-agent-apps/a/resources/app/product.json","ide",
                    "/opt/mios-agent-apps/a/resources/app/resources/linux/code.png",b'{"linuxIconName":"ide"}')
        with self.assertRaises(ValueError):
            association("/opt/mios-agent-apps/a/resources/app/product.json","ide",
                        "/opt/mios-agent-apps/a/icon.png",b'{"linuxIconName":"ide"}')

    def test_outside_paths_and_svg_refused(self):
        cfg={"agent_cli":{"desktop_apps":{"apps":{"sample":{"vendor_icon_metadata":"/usr/share/applications/sample.desktop",
            "vendor_icon_name":"sample","vendor_icon_asset":"/home/sample.png"}}}}}
        doc={"apps":[{"id":"sample"}]}
        with self.assertRaises(ValueError): M["vendor_paths"](cfg,doc)
        cfg["agent_cli"]["desktop_apps"]["apps"]["sample"]["vendor_icon_asset"]="/usr/share/icons/sample.svg"
        with self.assertRaises(ValueError): M["vendor_paths"](cfg,doc)

    def test_png_raster_bounds_and_metadata_strip(self):
        try:
            from PIL import Image, PngImagePlugin
        except ImportError:
            self.skipTest("optional developer Pillow rasterizer unavailable")
        pnginfo=PngImagePlugin.PngInfo(); pnginfo.add_text("private","not propagated")
        b=io.BytesIO(); Image.new("RGBA",(512,512),(120,50,50,255)).save(b,format="PNG",pnginfo=pnginfo)
        raw,size=normalize(b.getvalue())
        self.assertEqual(size,(256,256))
        self.assertNotIn(b"private",raw)
        self.assertLessEqual(len(raw),256*1024)
        off=8; chunks=[]
        while off+12<=len(raw):
            n,kind=struct.unpack(">I4s",raw[off:off+8]); chunks.append(kind);off+=12+n
        self.assertEqual(set(chunks),{b"IHDR",b"IDAT",b"IEND"})
        fake=bytearray(b.getvalue());fake[16:20]=struct.pack(">I",8192)
        with self.assertRaises(ValueError): normalize(bytes(fake))
        with self.assertRaises(ValueError): normalize(b"<svg/>")

if __name__=="__main__": unittest.main()
