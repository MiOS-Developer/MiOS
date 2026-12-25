#!/usr/bin/env python3
# AI-hint: Postcondition of image phase 65: the compiled Hypr3D plugin (MIOS_HYPR3D_SO) is an executable ELF that carries the CRT uniforms, settings and dispatchers. Skipped where no plugin was built.
# AI-related: automation/65-bake-hyprland.sh, Containerfile, usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch, src/mios-rs/mios-tests/src/hyprland_and_3d/room_effects.rs
# AI-doc: usr/share/doc/mios/manual/tests.md
import os
import stat
import unittest


# Set but empty is a broken build, not a skip.
@unittest.skipUnless("MIOS_HYPR3D_SO" in os.environ, "MIOS_HYPR3D_SO (the compiled plugin) not set")
class TestHypr3DCrtBinary(unittest.TestCase):
    def test_binary_installation_and_symbols(self):
        path = os.environ["MIOS_HYPR3D_SO"]
        self.assertTrue(os.path.isfile(path), f"hypr3d.so not found at {path!r}")
        self.assertEqual(stat.S_IMODE(os.stat(path).st_mode), 0o755, path)
        with open(path, "rb") as f:
            raw = f.read()
        self.assertEqual(raw[:4], b"\x7fELF", "the producer must supply a real ELF plugin")
        for term in (b"uCrtCurvature", b"uCrtRadius", b"uCrtScanlines", b"uCrtScanlineWeight", b"uCrtDotmask",
                     b"crt_curvature", b"crt_radius", b"crt_scanlines", b"crt_scanline_weight", b"crt_dotmask",
                     b"crt_default_on", b"hypr3d:crt", b"hypr3d:camera", b"hypr3d:move"):
            self.assertIn(term, raw, f"{path} must contain {term.decode()}")


if __name__ == "__main__":
    unittest.main()
