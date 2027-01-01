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


class TestRoomDefaults(unittest.TestCase):
    def test_vr_walk_bob_disabled_and_mios_global_notifications_routing(self):
        """Two-sided controls for VR-native walk_bob=false and MiOS Global Notification glass island routing."""
        from pathlib import Path
        import tomllib

        repo_root = Path(__file__).resolve().parents[1]
        with open(repo_root / "usr/share/mios/mios.toml", "rb") as f:
            ssot = tomllib.load(f)

        # 1. Positive & Negative control: SSOT [desktop.hyprland.hypr3d.config.player] walk_bob == False
        player_cfg = ssot["desktop"]["hyprland"]["hypr3d"]["config"].get("player", {})
        self.assertIs(
            player_cfg.get("walk_bob"),
            False,
            "VR-native locomotion requires [desktop.hyprland.hypr3d.config.player] walk_bob = false",
        )

        # 2. Positive & Negative control: hypr3d-mios-crt.patch defaults g_cfgWalkBob = false and routes notify() to MiOS Global Notifications
        patch_text = (repo_root / "usr/share/mios/hyprland/patches/hypr3d-mios-crt.patch").read_text(encoding="utf-8")
        self.assertIn("g_cfgWalkBob       = false;", patch_text)
        self.assertNotIn("+static bool        g_cfgWalkBob       = true;", patch_text)
        self.assertIn("if (!g_cfgWalkBob)", patch_text)
        self.assertIn("/usr/bin/notify-send -p -a 'Hypr3D'", patch_text)
        self.assertIn("call notifications post", patch_text)

        # 3. Positive & Negative control: mios-pacing hooks CNotificationOverlay::addNotification & draw and dismisses default Hyprland corner overlay
        pacing_src = (repo_root / "usr/share/mios/hyprland/plugins/mios-pacing/main.cpp").read_text(encoding="utf-8")
        self.assertIn("CNotificationOverlay::addNotification(", pacing_src)
        self.assertIn("CNotificationOverlay::draw(", pacing_src)
        self.assertIn("self->dismissNotifications(-1);", pacing_src)
        self.assertIn("call notifications post", pacing_src)


if __name__ == "__main__":
    unittest.main()
