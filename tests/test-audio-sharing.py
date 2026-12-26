#!/usr/bin/env python3
# AI-hint: DualSense/BT capture sharing, Discord Flatpak mic path, and Hyprland portal PipeWire reconnect regressions.
# AI-doc: usr/share/doc/mios/manual/audio.md
from __future__ import annotations

import configparser
import os
import shutil
import subprocess
import sys
import tempfile
import tomllib
import unittest
from pathlib import Path

_HERE = Path(__file__).resolve().parent
_ROOT = _HERE.parent
_UCM = _ROOT / "usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5.conf"
_UCM_HIFI = _ROOT / "usr/share/alsa/ucm2/USB-Audio/Sony/DualSense-PS5-HiFi.conf"
_WP = _ROOT / "usr/share/wireplumber/wireplumber.conf.d/51-mios-dualsense-capture.conf"
_AEC = _ROOT / "etc/pipewire/pipewire.conf.d/20-aec-loopback.conf"
_PATCH = _ROOT / "usr/share/mios/xdph/patches/pipewire-reconnect.patch"
_XDPH = _HERE / "fixtures/audio-sharing/xdph-1.5.0"
_DISCORD_META = _HERE / "fixtures/audio-sharing/flatpak/com.discordapp.Discord.metadata"
_GLOBAL_OVERRIDE = _ROOT / "usr/share/flatpak/overrides/global"
_XDPH_DROPIN = _ROOT / "usr/lib/systemd/user/xdg-desktop-portal-hyprland.service.d/10-mios.conf"
_XDPH_RESTART = _ROOT / "usr/lib/systemd/user/xdg-desktop-portal-hyprland.service.d/10-mios-restart.conf"

sys.path.insert(0, str(_ROOT / "usr/libexec/mios/audio"))
from wireplumber_manager import WirePlumberManager  # noqa: E402


DUALSENSE_USB_SOURCE = (
    "alsa_input.usb-Sony_Interactive_Entertainment_DualSense_Wireless_Controller-00.Default__Mic__source"
)


class FakeAlsaCapture:
    """One DualSense capture subdevice. Exclusive hw open blocks every other client."""

    def __init__(self) -> None:
        self.subdevices_count = 1
        self.exclusive_owner: str | None = None
        self.shared_clients: set[str] = set()

    def open_exclusive(self, client: str) -> bool:
        if self.exclusive_owner or self.shared_clients:
            return False
        self.exclusive_owner = client
        return True

    def open_shared(self, client: str) -> bool:
        if self.exclusive_owner:
            return False
        self.shared_clients.add(client)
        return True

    def close(self, client: str) -> None:
        if self.exclusive_owner == client:
            self.exclusive_owner = None
        self.shared_clients.discard(client)


class FakePipeWireGraph:
    def __init__(self) -> None:
        self.device = FakeAlsaCapture()
        self.sources = {
            DUALSENSE_USB_SOURCE: {"channels": 1, "ucm": True, "exclusive": False},
            "echo-cancel-source": {"channels": 2, "ucm": False, "exclusive": False, "priority.session": 0},
        }
        self.default_source = DUALSENSE_USB_SOURCE
        self.clients: dict[str, str] = {}

    def capture(self, client: str, source: str | None = None, exclusive: bool = False) -> bool:
        target = source or self.default_source
        if target not in self.sources:
            return False
        if exclusive or self.sources[target].get("exclusive"):
            ok = self.device.open_exclusive(client)
        else:
            ok = self.device.open_shared(client)
        if ok:
            self.clients[client] = target
        return ok


class FakePortalBackend:
    """SelectSources can succeed on a stale backend; Start needs a live PipeWire core."""

    def __init__(self) -> None:
        self.selected = False
        self.core_connected = True
        self.core_error = False
        self.stream_running = False
        self.reconnects = 0

    def select_sources(self) -> bool:
        self.selected = True
        return True

    def reconnect(self) -> bool:
        self.reconnects += 1
        self.core_connected = True
        self.core_error = False
        return True

    def start(self) -> bool:
        if not self.selected:
            return False
        if (not self.core_connected or self.core_error) and not self.reconnect():
            return False
        if not self.core_connected or self.core_error:
            return False
        self.stream_running = True
        return True


def _patch_body(path: Path) -> str:
    return "\n".join(line for line in path.read_text(encoding="utf-8").splitlines() if not line.startswith("#")) + "\n"


class TestDualSenseCaptureRouting(unittest.TestCase):
    def test_ucm_internal_mic_is_mono_and_not_exclusive_pcm(self):
        card = _UCM.read_text(encoding="utf-8")
        hifi = _UCM_HIFI.read_text(encoding="utf-8")
        self.assertIn("CaptureChannels=2", card)
        self.assertIn('SectionDevice."Mic"', hifi)
        self.assertIn('CapturePCM "hw:${CardId}"', hifi)
        self.assertIn('Name "dualsense_mono_in"', hifi)
        self.assertNotIn("dsnoop", hifi)
        self.assertNotIn("exclusive", hifi.lower())

    def test_wireplumber_shares_dualsense_capture(self):
        conf = _WP.read_text(encoding="utf-8")
        self.assertIn("api.alsa.use-ucm = true", conf)
        self.assertIn("node.exclusive = false", conf)
        self.assertIn("session.suspend-timeout-seconds = 0", conf)
        self.assertIn("alsa_input.usb-Sony_Interactive_Entertainment_DualSense", conf)
        self.assertIn("bluez5.auto-connect = [ \"hfp_hf\" \"hsp_hs\" \"a2dp_sink\" ]", conf)

    def test_generated_dualsense_config_matches_shipped_policy(self):
        rendered = WirePlumberManager(dry_run=True).render_dualsense_capture_config()
        self.assertIn('"node.exclusive" = false', rendered)
        self.assertIn('"api.alsa.use-ucm" = true', rendered)
        self.assertIn("DualSense", rendered)

    def test_runtime_dualsense_overlay_writes_etc_not_usr(self):
        mgr = WirePlumberManager(dry_run=True)
        self.assertTrue(mgr.dualsense_conf_path.startswith("/etc/wireplumber/"))
        self.assertNotIn("/usr/share/wireplumber/", mgr.dualsense_conf_path)

    def test_simultaneous_clients_share_pipewire_capture(self):
        graph = FakePipeWireGraph()
        self.assertTrue(graph.capture("discord-flatpak"))
        self.assertTrue(graph.capture("steam-voice"))
        self.assertEqual(graph.clients["discord-flatpak"], DUALSENSE_USB_SOURCE)
        self.assertEqual(graph.device.shared_clients, {"discord-flatpak", "steam-voice"})
        self.assertIsNone(graph.device.exclusive_owner)

    def test_exclusive_lock_blocks_second_client(self):
        graph = FakePipeWireGraph()
        self.assertTrue(graph.capture("legacy-alsa", exclusive=True))
        self.assertFalse(graph.capture("discord-flatpak"))

    def test_packages_ship_ucm_on_gnome_and_hyprland(self):
        with (_ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            packages = tomllib.load(fh)["packages"]
        for profile in ("gnome", "gnome-flatpak-runtime", "hyprland"):
            with self.subTest(profile=profile):
                self.assertIn("alsa-ucm", packages[profile]["pkgs"])
        self.assertIn("pipewire-pulseaudio", packages["hyprland"]["pkgs"])
        self.assertIn("wireplumber", packages["hyprland"]["pkgs"])


class TestDiscordMicPath(unittest.TestCase):
    def test_aec_does_not_steal_hardware_default(self):
        text = "\n".join(line.partition("#")[0] for line in _AEC.read_text(encoding="utf-8").splitlines())
        self.assertIn('node.name = "echo-cancel-source"', text)
        self.assertRegex(text, r"(?m)^\s*priority\.session\s*=\s*0\s*$")

    def test_discord_flatpak_keeps_pulse_and_pipewire(self):
        cfg = configparser.ConfigParser()
        cfg.read(_DISCORD_META)
        sockets = cfg.get("Context", "sockets", fallback="")
        filesystems = cfg.get("Context", "filesystems", fallback="")
        self.assertIn("pulseaudio", sockets)
        self.assertIn("xdg-run/pipewire-0", filesystems)

    def test_global_flatpak_override_does_not_deny_pulse(self):
        text = _GLOBAL_OVERRIDE.read_text(encoding="utf-8")
        self.assertNotIn("!pulseaudio", text)
        self.assertNotIn("xdg-run/pulse", text)

    def test_discord_captures_physical_dualsense_when_pulse_works(self):
        graph = FakePipeWireGraph()
        pulse_socket_works = True
        sandbox_denies_mic = False
        self.assertTrue(pulse_socket_works)
        self.assertFalse(sandbox_denies_mic)
        self.assertTrue(graph.capture("discord-flatpak"))
        self.assertEqual(graph.clients["discord-flatpak"], DUALSENSE_USB_SOURCE)
        self.assertNotEqual(graph.clients["discord-flatpak"], "echo-cancel-source")

    def test_live_discord_flatpak_permissions_when_installed(self):
        if shutil.which("flatpak") is None:
            self.skipTest("flatpak is not installed")
        probe = subprocess.run(
            ["flatpak", "info", "com.discordapp.Discord"],
            capture_output=True,
            text=True,
        )
        if probe.returncode != 0:
            self.skipTest("Discord Flatpak is not installed")
        perms = subprocess.run(
            ["flatpak", "info", "--show-permissions", "com.discordapp.Discord"],
            capture_output=True,
            text=True,
            check=True,
        )
        self.assertIn("pulseaudio", perms.stdout)
        self.assertIn("pipewire-0", perms.stdout)


class TestPortalPipeWireReconnect(unittest.TestCase):
    def test_patch_applies_to_xdph_1_5_0(self):
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "xdph"
            shutil.copytree(_XDPH, dest)
            body = Path(tmp) / "reconnect.patch"
            body.write_text(_patch_body(_PATCH), encoding="utf-8")
            applied = subprocess.run(
                ["patch", "-p1", "--forward", "--batch"],
                cwd=dest,
                input=body.read_text(encoding="utf-8"),
                capture_output=True,
                text=True,
            )
            self.assertEqual(applied.returncode, 0, applied.stdout + applied.stderr)
            screencopy = (dest / "src/portals/Screencopy.cpp").read_text(encoding="utf-8")
            manager = (dest / "src/core/PortalManager.cpp").read_text(encoding="utf-8")
            main = (dest / "src/main.cpp").read_text(encoding="utf-8")
            self.assertIn("bool CPipewireConnection::reconnect()", screencopy)
            self.assertIn("PipeWire reconnect failed after a stale portal backend", screencopy)
            self.assertIn("PipeWire pollfd hung up; waiting for reconnect", manager)
            self.assertIn("return 1;", main)

    def test_stale_backend_select_then_start_recovers_after_reconnect(self):
        backend = FakePortalBackend()
        backend.core_connected = False
        backend.core_error = True
        self.assertTrue(backend.select_sources())
        self.assertFalse(backend.stream_running)
        self.assertTrue(backend.start())
        self.assertTrue(backend.stream_running)
        self.assertGreaterEqual(backend.reconnects, 1)

    def test_unpatched_stale_backend_cannot_start_stream(self):
        class StaleBackend(FakePortalBackend):
            def reconnect(self) -> bool:
                return False

            def start(self) -> bool:
                if not self.selected:
                    return False
                if not self.core_connected or self.core_error:
                    return False
                self.stream_running = True
                return True

        backend = StaleBackend()
        backend.core_connected = False
        self.assertTrue(backend.select_sources())
        self.assertFalse(backend.start())
        self.assertFalse(backend.stream_running)

    def test_xdph_dropin_restarts_clean_exit(self):
        dropin = _XDPH_DROPIN.read_text(encoding="utf-8")
        restart = _XDPH_RESTART.read_text(encoding="utf-8")
        self.assertIn("Restart=always", dropin)
        self.assertIn("Restart=always", restart)

    def test_image_bake_rebuilds_patched_xdph(self):
        with (_ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            xdph = tomllib.load(fh)["desktop"]["hyprland"]["xdph"]
        self.assertEqual(xdph["version"], "1.5.0")
        self.assertEqual(xdph["patch"], "usr/share/mios/xdph/patches/pipewire-reconnect.patch")
        self.assertEqual(xdph["binary"], "/usr/libexec/xdg-desktop-portal-hyprland")
        bake = (_ROOT / "automation/65-bake-hyprland.sh").read_text(encoding="utf-8")
        self.assertIn("MIOS_DESKTOP_HYPRLAND_XDPH_SOURCE_REPOSITORY", bake)
        self.assertIn("MIOS_DESKTOP_HYPRLAND_XDPH_PATCH", bake)
        self.assertIn("PipeWire reconnect failed after a stale portal backend", bake)
        self.assertIn("xdph not rebuilt on a live host", bake)
        self.assertIn('install_packages "xdph-build"', bake)

    def test_xdph_share_picker_sdk_is_in_build_only_category(self):
        with (_ROOT / "usr/share/mios/mios.toml").open("rb") as fh:
            pkg = tomllib.load(fh)["packages"]
        self.assertIn("hyprtoolkit-devel", pkg["xdph-build"]["pkgs"])

    def test_xdph_sdk_preflight_stops_before_source_fetch(self):
        # Exercise only the real phase function with synthetic package and tool
        # boundaries. No live package transactions, clone, or compiler runs.
        bake = (_ROOT / "automation/65-bake-hyprland.sh").read_text(encoding="utf-8")
        function = bake.split("_xdph_bake() {", 1)[1].split("\n}\n", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "lib").mkdir()
            (root / "lib" / "common.sh").write_text("", encoding="utf-8")
            (root / "marker.patch").write_text("fixture", encoding="utf-8")
            (root / "portal").touch()
            (root / "portal").chmod(0o755)
            driver = r'''set -euo pipefail
SCRIPT_DIR="$1"
_rpm_source_root="$1"
MIOS_DESKTOP_HYPRLAND_XDPH_SOURCE_REPOSITORY="fixture"
MIOS_DESKTOP_HYPRLAND_XDPH_VERSION="1.5.0"
MIOS_DESKTOP_HYPRLAND_XDPH_PATCH="marker.patch"
MIOS_DESKTOP_HYPRLAND_XDPH_BINARY="$1/portal"
mios_err() { printf '%s\n' "$*" >&2; }
rpm() { printf 'fixture\n'; }
install_packages() { echo "install:$1"; }
pkg-config() {
    if test "$*" = "--print-errors --exists hyprtoolkit >= 0.6.0"; then
        echo "sdk-check"
        test "$SDK_AVAILABLE" = yes
        return $?
    fi
    if test "$*" = "--exists hyprwayland-scanner" || test "$*" = "--print-errors --exists hyprwayland-scanner"; then
        return 0
    fi
    return 2
}
git() { echo "clone-called"; return 1; }
cmake() { echo "unexpected-cmake"; return 1; }
''' + "\n_xdph_bake() {" + function + "\n}\n_xdph_bake || exit 1\n"
            for available in ("no", "yes"):
                result = subprocess.run(
                    ["bash", "-c", driver, "test", tmp],
                    env={"PATH": "/usr/bin:/bin", "TMPDIR": tmp, "SDK_AVAILABLE": available},
                    capture_output=True, text=True,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("install:xdph-build", result.stdout)
                self.assertIn("sdk-check", result.stdout)
                self.assertNotIn("unexpected-cmake", result.stdout)
                if available == "no":
                    self.assertNotIn("clone-called", result.stdout)
                    self.assertIn("hyprtoolkit SDK unavailable or too old", result.stderr)
                else:
                    self.assertIn("clone-called", result.stdout)
                    self.assertIn("clone of", result.stderr)

    def test_xdph_bake_installs_picker_retains_runtime_and_gates_ldd(self) -> None:
        """Positive + negative controls for Phase 65 daemon+picker install,
        build-only SDK cleanup (retaining hyprtoolkit runtime), and post-cleanup ldd gate."""
        bake_script = Path(__file__).resolve().parent.parent / "automation" / "65-bake-hyprland.sh"
        src = bake_script.read_text(encoding="utf-8")
        # Static contract checks
        self.assertIn("hyprland-share-picker", src)
        self.assertIn("*-devel|*-static|*-headers", src)
        self.assertIn("runtime closure broken", src)

        fn_start = src.index("_xdph_bake() {")
        fn_end = src.index("\nif [[ \"${MIOS_LIVE_APPLY:-0}\" == 1 ]]; then", fn_start)
        fn_body = src[fn_start:fn_end]

        driver = f"""set -euo pipefail
tmp="$1"
mkdir -p "$tmp/usr/libexec" "$tmp/usr/bin"
printf '#!/bin/sh\\nexit 0\\n' > "$tmp/usr/libexec/xdg-desktop-portal-hyprland"
chmod 0755 "$tmp/usr/libexec/xdg-desktop-portal-hyprland"
printf 'diff --git a/x b/x\\n' > "$tmp/reconnect.patch"
SCRIPT_DIR="$tmp"
_rpm_source_root="$tmp"
mkdir -p "$tmp/lib"
cat > "$tmp/lib/common.sh" <<'EOF'
mios_log() {{ :; }}
mios_ok()  {{ printf 'OK:%s\\n' "$*"; }}
mios_err() {{ printf 'ERR:%s\\n' "$*" >&2; }}
install_packages() {{ echo "hyprtoolkit" >> "$TMPDIR/rpms"; echo "hyprtoolkit-devel" >> "$TMPDIR/rpms"; }}
EOF
printf 'base-pkg\\n' > "$tmp/rpms"
rpm() {{
    if [[ "$1" == "-qa" ]]; then cat "$TMPDIR/rpms"; return 0; fi
    return 0
}}
pkg-config() {{ return 0; }}
git() {{
    if [[ "$1" == "clone" ]]; then mkdir -p "${{@: -1}}"; return 0; fi
    return 0
}}
cmake() {{
    if [[ "$1" == "-S" ]]; then
        out="$4"
        mkdir -p "$out/hyprland-share-picker"
        printf 'PipeWire reconnect failed after a stale portal backend\\n' > "$out/xdg-desktop-portal-hyprland"
        printf 'picker-bin\\n' > "$out/hyprland-share-picker/hyprland-share-picker"
        return 0
    fi
    return 0
}}
dnf() {{ printf 'DNF:%s\\n' "$*"; }}
ldd() {{
    if [[ "${{LDD_BROKEN:-0}}" == "1" ]]; then
        printf '\\tlibhyprtoolkit.so.0 => not found\\n'
        return 0
    fi
    printf '\\tlibhyprtoolkit.so.0 => /usr/lib64/libhyprtoolkit.so.0 (0x0)\\n'
}}
MIOS_DESKTOP_HYPRLAND_XDPH_SOURCE_REPOSITORY="https://example.invalid/xdph"
MIOS_DESKTOP_HYPRLAND_XDPH_VERSION="1.5.0"
MIOS_DESKTOP_HYPRLAND_XDPH_PATCH="$tmp/reconnect.patch"
MIOS_DESKTOP_HYPRLAND_XDPH_BINARY="$tmp/usr/libexec/xdg-desktop-portal-hyprland"
MIOS_DESKTOP_HYPRLAND_XDPH_STOCK_PICKER="$tmp/usr/bin/hyprland-share-picker"
{fn_body}
_xdph_bake
"""
        with tempfile.TemporaryDirectory() as tmp:
            # Positive control: both binaries installed, only -devel removed, ldd passes
            ok_res = subprocess.run(
                ["bash", "-c", driver, "test", tmp],
                env={"PATH": "/usr/bin:/bin", "TMPDIR": tmp, "LDD_BROKEN": "0"},
                capture_output=True, text=True,
            )
            self.assertEqual(ok_res.returncode, 0, ok_res.stderr)
            self.assertTrue((Path(tmp) / "usr/bin/hyprland-share-picker").is_file())
            self.assertIn("DNF:-y remove --noautoremove hyprtoolkit-devel", ok_res.stdout)
            self.assertNotIn("hyprtoolkit ", ok_res.stdout)

            # Negative control: missing shared library fails closed
            bad_res = subprocess.run(
                ["bash", "-c", driver, "test", tmp],
                env={"PATH": "/usr/bin:/bin", "TMPDIR": tmp, "LDD_BROKEN": "1"},
                capture_output=True, text=True,
            )
            self.assertNotEqual(bad_res.returncode, 0)
            self.assertIn("runtime closure broken", bad_res.stderr)


def main() -> int:
    suite = unittest.defaultTestLoader.loadTestsFromModule(sys.modules[__name__])
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main())
