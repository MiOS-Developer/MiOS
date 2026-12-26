"""Desktop-spec visibility and generated app provenance without user mutation."""
import pathlib
import runpy
import tempfile
import unittest
import hashlib

ROOT=pathlib.Path(__file__).resolve().parents[4]
M=runpy.run_path(str(ROOT/"usr/libexec/mios/mios-dock-app-inventory"))

class InventoryTest(unittest.TestCase):
    def test_visibility_on_actual_desktop_not_name_dedup(self):
        with tempfile.TemporaryDirectory() as d:
            p=pathlib.Path(d)/"app.desktop"
            def entry(extra):
                p.write_text("[Desktop Entry]\nType=Application\nName=Same Name\n"+extra)
                return M["read_desktop"](p)
            self.assertFalse(M["visible"](entry("OnlyShowIn=Phosh;\n"),{"Hyprland"}))
            self.assertTrue(M["visible"](entry("OnlyShowIn=Phosh;\n"),{"Phosh"}))
            self.assertTrue(M["visible"](entry("NotShowIn=Phosh;\n"),{"Hyprland"}))
            self.assertFalse(M["visible"](entry("NotShowIn=Phosh;\n"),{"Phosh"}))
            self.assertFalse(M["visible"](entry("Hidden=true\n"),{"Hyprland"}))

    def test_xdg_precedence_and_source_receipt_generated_bytes(self):
        with tempfile.TemporaryDirectory() as d:
            root=pathlib.Path(d); a=root/"usr/share/applications";a.mkdir(parents=True)
            src="[Desktop Entry]\nType=Application\nName=Native\nCategories=System;\n"
            (a/"native.desktop").write_text(src)
            (root/"automation").mkdir()
            (root/"automation/77-test.sh").write_text("install -Dm0644 /dev/stdin \"$DESTDIR/usr/share/applications/generated.desktop\" <<'DESK'\n"+src+"DESK\n")
            rec=M["source_receipt"](root)
            self.assertEqual(rec["source_files"],{"native.desktop":hashlib.sha256(src.encode()).hexdigest(),
                "generated.desktop":hashlib.sha256(src.encode()).hexdigest()})
            user=root/"user/applications";user.mkdir(parents=True)
            (user/"native.desktop").write_text(src+"Hidden=true\n")
            rows=dict(M["desktop_paths"]([root/"user",root/"usr/share"]))
            self.assertEqual(rows["native.desktop"],user/"native.desktop")

    def test_declared_packages_and_flatpaks_are_generated(self):
        cfg={"packages":{"base":{"pkgs":["root-capability"]},"disabled":{"enable":False,"pkgs":["operator"]}},
             "desktop":{"flatpaks":["fedora:org.test.App"],"apps":[{"id":"org.test.Other"}],"launchers":{"generated-app":{}}}}
        pkgs,flatpaks,native=M["sources"](cfg)
        self.assertEqual(pkgs,{"root-capability":{"base"}})
        self.assertEqual(flatpaks,{"org.test.App","org.test.Other"})
        self.assertEqual(native,{"generated-app"})

if __name__=="__main__": unittest.main()
