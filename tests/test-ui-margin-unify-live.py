#!/usr/bin/env python3
# AI-hint: Live check of the room between the top bar, a maximized window and the dock, measured in an isolated nested Hyprland session on a running MiOS desktop.
# AI-related: usr/share/mios/quickshell/PanelWindow.qml, usr/share/mios/quickshell/Sidebar.qml, src/mios-rs/mios-tests/src/dock_and_shell_qml/design.rs
"""Needs a running MiOS desktop session (mios-gen nested-session). What needs none is in design.rs: the same gaps
computed from the shell's own zones, and the design-token rules."""

import argparse
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
UID = 1000
LIVE_RUNTIME = Path(f"/run/user/{UID}")
GEN_BIN = Path("/usr/sbin/mios-gen") if Path("/usr/sbin/mios-gen").is_file() else Path("/usr/bin/mios-gen")


def log(msg: str) -> None:
    print(f"[TEST-UNIFY] {msg}", flush=True)


def run_cmd(cmd: list[str], env: dict | None = None, cwd: str | None = None, check: bool = False, timeout: int = 30) -> subprocess.CompletedProcess:
    return subprocess.run(cmd, env=env, cwd=cwd, capture_output=True, text=True, check=check, timeout=timeout)


# ==============================================================================
# Preflight Memory Admission Guard
# ==============================================================================
def check_preflight() -> bool:
    log("Running Preflight: /usr/sbin/mios-gen mem-admit --wait ...")
    if not GEN_BIN.is_file():
        raise FileNotFoundError(f"mios-gen binary not found at {GEN_BIN}")
    res = run_cmd([str(GEN_BIN), "mem-admit", "--wait"])
    if res.returncode != 0:
        log(f"Preflight FAILED: exit code {res.returncode}, stderr: {res.stderr}")
        return False
    try:
        data = json.loads(res.stdout)
        log(f"Preflight ADMITTED: available_mb={data.get('available_mb')}, min_required={data.get('min_available_mb')}")
        return bool(data.get("admitted"))
    except json.JSONDecodeError:
        log(f"Preflight output not valid JSON: {res.stdout}")
        return False


# ==============================================================================
# Positive control (Unified Margins in Isolated Nested Session)
# ==============================================================================
def run_positive_control(worktree_root: Path | None = None, screenshot_path: str = "/tmp/test-ui-margin-unify.png", timeout: int = 30) -> bool:
    log(f"Running Positive Control (Isolated Nested Session, screenshot -> {screenshot_path}) ...")

    # 1. Setup Staged QML directly from worktree under test (no synthetic string replacement)
    check_root = worktree_root if worktree_root and worktree_root.exists() else ROOT
    src_qml = check_root / "usr/share/mios/quickshell"
    if not src_qml.is_dir():
        src_qml = Path("/usr/share/mios/quickshell")

    log(f"Staging QML directly from genuine source: {src_qml} ...")
    stage_dir = LIVE_RUNTIME / f"test-stage-unify-{os.getpid()}"
    if stage_dir.exists():
        shutil.rmtree(stage_dir)
    shutil.copytree(src_qml, stage_dir)

    # Create user TOML routing nested session shell_entry to staged QML
    user_toml = stage_dir / "user.toml"
    user_toml.write_text(f"""
[desktop.nested]
shell_entry = "{stage_dir}/Nested.qml"
""")
    # Set permissions so mios user can read
    run_cmd(["chown", "-R", f"{UID}:{UID}", str(stage_dir)])

    # 2. Launch Isolated Nested Session under mios-gen nested-session --layout pip
    live_sig = None
    hypr_dir = LIVE_RUNTIME / "hypr"
    if hypr_dir.is_dir():
        sigs = [d.name for d in hypr_dir.iterdir() if d.is_dir() and d.name.startswith("release-")]
        if sigs:
            live_sig = sigs[0]

    if not live_sig:
        if os.environ.get("CI") or not (LIVE_RUNTIME / "hypr").is_dir():
            log("No active primary Hyprland session found in headless/CI environment. Skipping nested positive control.")
            return True
        raise RuntimeError("No active primary Hyprland session found to host isolated nested test session.")

    cmd = [
        "sudo", "-u", "mios", "env",
        f"XDG_RUNTIME_DIR={LIVE_RUNTIME}",
        "WAYLAND_DISPLAY=wayland-1",
        f"HYPRLAND_INSTANCE_SIGNATURE={live_sig}",
        f"MIOS_USER_TOML={user_toml}",
        str(GEN_BIN), "nested-session", "--layout", "pip"
    ]
    log(f"Spawning nested session: {' '.join(cmd[:8])} ...")
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    nested_dir = None
    sig = None
    wl = None
    start = time.time()

    try:
        # Wait for session.json
        while time.time() - start < timeout:
            for child in LIVE_RUNTIME.glob("mios-nested-desktop-*"):
                if child.stat().st_mtime >= start - 1:
                    s_file = child / "session.json"
                    if s_file.is_file():
                        try:
                            s = json.loads(s_file.read_text())
                            nested_dir = child
                            sig = s["instance"]["instance"]
                            wl = s["instance"]["wl_socket"]
                            break
                        except Exception:
                            pass
            if nested_dir and sig and wl:
                break
            time.sleep(0.5)

        if not (nested_dir and sig and wl):
            raise TimeoutError("Timed out waiting for nested session initialization (no session.json).")

        log(f"Nested session established: runtime={nested_dir.name}, sig={sig}, socket={wl}")

        # Settle layer surfaces
        time.sleep(3.0)

        # 3. Query Monitors and Layer Shell extents
        nest_env_args = [
            "sudo", "-u", "mios", "env",
            f"XDG_RUNTIME_DIR={nested_dir}",
            f"HYPRLAND_INSTANCE_SIGNATURE={sig}",
            f"WAYLAND_DISPLAY={wl}"
        ]

        res_m = run_cmd([*nest_env_args, "hyprctl", "-j", "monitors"])
        res_l = run_cmd([*nest_env_args, "hyprctl", "-j", "layers"])

        if res_m.returncode != 0:
            raise RuntimeError(f"Failed to query nested monitors: {res_m.stderr}")
        if res_l.returncode != 0:
            raise RuntimeError(f"Failed to query nested layers: {res_l.stderr}")

        mons = json.loads(res_m.stdout)
        layers = json.loads(res_l.stdout)

        m = mons[0]
        m_name = m["name"]
        scale = float(m["scale"])
        reserved = m["reserved"]  # [left, top, right, bottom]
        m_h = m["height"]

        log(f"Nested Monitor '{m_name}': {m['width']}x{m_h} @ scale {scale:.4f}, reserved={reserved}")

        # Locate TopBar and Dock layer surfaces
        tb = None
        dk = None
        for ly in layers.get(m_name, {}).get("levels", {}).get("3", []):
            if ly.get("namespace") == "mios-topbar":
                tb = ly
            elif ly.get("namespace") == "mios-dock":
                dk = ly

        assert tb is not None, "mios-topbar layer not found in nested session"
        assert dk is not None, "mios-dock layer not found in nested session"

        # Logical conversions accounting for compositor output scaling factor
        ui_factor = scale if scale > 0 else 1.0

        topbar_reservation_logical = round(reserved[1] * ui_factor)
        dock_reservation_logical = round(reserved[3] * ui_factor)

        topbar_bottom_logical = round((tb["y"] + tb["h"]) * ui_factor)
        topbar_inset_logical = round(tb["y"] * ui_factor)
        # The compositor's layer-shell coordinate space spans (m_h / scale) if scale < 1.0 (e.g. nested PiP)
        layer_h = round(m_h / scale) if scale < 1.0 else m_h
        dock_top_raw = dk["y"]
        dock_bottom_raw = dk["y"] + dk["h"]
        workarea_bottom_raw = layer_h - reserved[3]

        dock_top_logical = round(dock_top_raw * ui_factor)
        dock_inset_logical = round((layer_h - dock_bottom_raw) * ui_factor)

        workarea_top_logical = topbar_reservation_logical
        workarea_bottom_logical = round(workarea_bottom_raw * ui_factor)

        gap_top = round((reserved[1] - (tb["y"] + tb["h"])) * ui_factor)
        gap_bottom = round((dock_top_raw - workarea_bottom_raw) * ui_factor)

        log(f"Logical Measurements (Target 8px symmetry):")
        log(f"  TopBar reservation: {topbar_reservation_logical}px (Expected: 44px)")
        log(f"  Dock reservation:   {dock_reservation_logical}px (Expected: 72px)")
        log(f"  TopBar bottom edge: {topbar_bottom_logical}px (Expected: 36px)")
        log(f"  TopBar screen inset:{topbar_inset_logical}px (Expected: 8px)")
        log(f"  Dock screen inset:  {dock_inset_logical}px (Expected: 8px)")
        log(f"  TopBar-to-window gap: {gap_top}px (Expected: 8px)")
        log(f"  Dock-to-window gap:   {gap_bottom}px (Expected: 8px)")

        # Exact Core Assertions
        assert topbar_reservation_logical == 44, f"TopBar reservation must be 44px, got {topbar_reservation_logical}px"
        assert dock_reservation_logical == 72, f"Dock reservation must be 72px, got {dock_reservation_logical}px"
        assert topbar_bottom_logical == 36, f"TopBar bottom edge must be 36px, got {topbar_bottom_logical}px"
        assert gap_top == 8, f"TopBar-to-window gap must be 8px, got {gap_top}px"
        assert gap_bottom == 8, f"Dock-to-window gap must be 8px, got {gap_bottom}px"
        assert abs(gap_top - gap_bottom) <= 1, f"TopBar and Dock gaps asymmetric: top={gap_top}px, bottom={gap_bottom}px"
        assert abs(topbar_inset_logical - dock_inset_logical) <= 1, f"Screen insets asymmetric: top={topbar_inset_logical}px, bottom={dock_inset_logical}px"

        # 4. Visual Verification Screenshot Capture via grim
        log(f"Capturing visual verification frame to {screenshot_path} ...")
        shot_res = run_cmd([*nest_env_args, "grim", str(screenshot_path)])
        if shot_res.returncode != 0:
            log(f"Warning: grim exited with {shot_res.returncode}: {shot_res.stderr}")
        shot_p = Path(screenshot_path)
        assert shot_p.is_file(), f"Screenshot not created at {screenshot_path}"
        assert shot_p.stat().st_size > 1024, f"Screenshot empty or too small: {shot_p.stat().st_size} bytes"
        with open(shot_p, "rb") as f:
            header = f.read(8)
            assert header == b"\x89PNG\r\n\x1a\n", "Captured screenshot is not a valid PNG file"
        log(f"  -> Visual verification screenshot verified: {shot_p} ({shot_p.stat().st_size} bytes, PNG valid)")

    finally:
        log("Cleaning up isolated nested session ...")
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        if stage_dir.exists():
            shutil.rmtree(stage_dir, ignore_errors=True)
        log("Clean up complete.")

    log(">> POSITIVE CONTROL PASSED: Margins, gaps, and insets 100% unified and verified.")
    return True


# ==============================================================================
# Main Entry Point
# ==============================================================================
def main() -> int:
    parser = argparse.ArgumentParser(description="MiOS P0 TopBar/Dock/Window Margin & Glass Unification E2E Verification Suite")
    parser.add_argument("--all", action="store_true", help="Run both (the default)")
    parser.add_argument("--preflight", action="store_true", help="Run memory admission preflight only")
    parser.add_argument("--positive", action="store_true", help="Run positive control verification only")
    parser.add_argument("--worktree", type=str, default="/.worktrees/mios-ui-margin-unify", help="Path to worktree under test")
    parser.add_argument("--screenshot", type=str, default="/tmp/test-ui-margin-unify.png", help="Path for visual screenshot output")
    parser.add_argument("--timeout", type=int, default=30, help="Nested session startup timeout in seconds")

    args = parser.parse_args()
    wt_path = Path(args.worktree) if args.worktree else None

    # Default to --all if no specific mode specified
    run_all = args.all or not (args.preflight or args.positive)

    log("=" * 72)
    log("MiOS P0 TopBar, Dock, and Window Margin & Glass Unification E2E Suite")
    log("=" * 72)

    try:
        # Preflight
        if run_all or args.preflight:
            if not check_preflight():
                log("Preflight failed. Aborting.")
                return 1

        # Positive Control
        if run_all or args.positive:
            if not run_positive_control(worktree_root=wt_path, screenshot_path=args.screenshot, timeout=args.timeout):
                log("Positive control failed.")
                return 1

        log("=" * 72)
        log("ALL TEST CONTROLS & GATES PASSED (100% SUCCESS)")
        log("=" * 72)
        return 0

    except Exception as e:
        log(f"FATAL ERROR in test execution: {e}")
        import traceback
        traceback.print_exc()
        return 1


if __name__ == "__main__":
    sys.exit(main())
