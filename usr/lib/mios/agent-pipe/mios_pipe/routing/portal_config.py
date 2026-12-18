# AI-hint: The Portal's configuration helpers, split out of portal.py: the background db-config re-seed after a settings save and the read-only config/theme status behind GET /portal/config/status.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py
# AI-functions: run_db_reseed_bg, portal_user_toml_path, portal_theme_check, portal_config_status

from __future__ import annotations

import logging
import os
import sys

log = logging.getLogger("mios-agent-pipe")

def run_db_reseed_bg():
    import tempfile
    import subprocess

    import mios_toml
    from mios_pipe.kernel.config import to_toml

    tmp_path = None
    try:
        merged = mios_toml.load_merged()
        with tempfile.NamedTemporaryFile(suffix=".toml", delete=False, mode="w", encoding="utf-8") as tmp:
            tmp.write(to_toml(merged))
            tmp_path = tmp.name

        env = os.environ.copy()
        env["MIOS_TOML"] = tmp_path
        env["MIOS_VENDOR_TOML"] = tmp_path

        seeder_path = os.environ.get("MIOS_SEED_DB_CONFIG", "/usr/libexec/mios/seed-db-config.py")

        subprocess.run([sys.executable, seeder_path], env=env, check=True)
    except Exception:
        log.error("Failed to run background db-config re-seed")
    finally:
        if tmp_path and os.path.exists(tmp_path):
            try:
                os.remove(tmp_path)
            except Exception:
                pass

_THEME_RENDER_BIN = os.environ.get(
    "MIOS_THEME_RENDER", "/usr/libexec/mios/mios-dotfiles-render")

def portal_user_toml_path() -> str:
    """The user-layer override path, resolved exactly like mios_toml's USER
    layer: $MIOS_USER_TOML, else $XDG_CONFIG_HOME/mios/mios.toml, else
    ~/.config/mios/mios.toml. Read-only -- used only to report presence."""
    return (os.environ.get("MIOS_USER_TOML")
            or os.path.join(
                os.environ.get("XDG_CONFIG_HOME",
                               os.path.expanduser("~/.config")),
                "mios", "mios.toml"))

def portal_theme_check() -> dict:
    """Run ``mios-theme-render check`` and report the projection state WITHOUT
    ever writing. Returns {state, exit, summary}: state is 'PASS' (exit 0),
    'FAIL' (non-zero exit), or 'unknown' (the check could not be run at all --
    degrade-open, never raises). summary is the first PASS/FAIL line emitted."""
    import subprocess
    try:
        proc = subprocess.run([_THEME_RENDER_BIN, "check"],
                              capture_output=True, text=True, timeout=12)
    except Exception:  # noqa: BLE001 -- binary absent / timeout -> unknown
        return {"state": "unknown", "exit": None, "summary": ""}
    blob = (proc.stdout or "") + "\n" + (proc.stderr or "")
    summary = ""
    for line in blob.splitlines():
        if "PASS:" in line or "FAIL:" in line:
            summary = line.strip()
            break
    return {"state": "PASS" if proc.returncode == 0 else "FAIL",
            "exit": proc.returncode, "summary": summary}

def portal_config_status(portal_toml=lambda: {}) -> dict:
    merged: dict = {}
    try:
        import mios_toml
        merged = mios_toml.load_merged() or {}
    except Exception:  # noqa: BLE001 -- fall back to the single-file tomllib read
        merged = portal_toml() or {}
    identity = merged.get("identity") if isinstance(
        merged.get("identity"), dict) else {}
    meta = merged.get("meta") if isinstance(merged.get("meta"), dict) else {}
    user = str(identity.get("mios_user") or identity.get("username") or "")
    version = str(meta.get("mios_version") or "")
    sections = sum(1 for v in merged.values() if isinstance(v, dict))
    user_path = portal_user_toml_path()
    try:
        override = os.path.isfile(user_path)
    except Exception:  # noqa: BLE001
        override = False
    theme = portal_theme_check()
    return {"user": user, "version": version, "sections": sections,
            "override": override, "override_path": user_path,
            "theme": theme.get("state", "unknown"),
            "theme_exit": theme.get("exit"),
            "theme_summary": theme.get("summary", "")}
