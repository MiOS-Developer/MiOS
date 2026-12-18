# AI-hint: Portal config handlers -- GET/POST /portal/config and /portal/config/status, split out of portal.py (task 1771); writes are schema-validated and a bad edit returns 422 with {field, line, message} spans.
# AI-doc: usr/share/doc/mios/manual/routing.md
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py

from __future__ import annotations

import asyncio
import logging
import os
from mios_pipe.kernel.config import env_str
import sys

from fastapi import APIRouter, BackgroundTasks, Request
from fastapi.responses import JSONResponse, Response

log = logging.getLogger("mios-agent-pipe")

config_router = APIRouter()


def _p():
    """portal.py, resolved lazily: it owns auth and the login settings and includes this router."""
    from mios_pipe.routing import portal
    return portal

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

        seeder_path = env_str("MIOS_SEED_DB_CONFIG", "/usr/libexec/mios/seed-db-config.py")

        subprocess.run([sys.executable, seeder_path], env=env, check=True)
    except Exception:
        log.error("Failed to run background db-config re-seed")
    finally:
        if tmp_path and os.path.exists(tmp_path):
            try:
                os.remove(tmp_path)
            except Exception:
                pass

@config_router.get("/portal/config")
async def get_portal_config(request: Request):
    """GET /portal/config -> the layered mios.toml, redacted like miosd's GET."""
    if not _p()._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)

    from mios_pipe.routing import portal_settings
    if getattr(request, "query_params", {}).get("about"):  # defaults and explanations for the Settings page
        return await asyncio.to_thread(portal_settings.about_response, request)
    try:
        text, mark = await asyncio.to_thread(portal_settings.in_use)
        return Response(content=text, media_type="text/plain", headers={"ETag": mark, "Cache-Control": "no-store"})
    except Exception:
        log.error("Failed to load/serialize layered config")
        return Response(content="Unable to load configuration", status_code=500, media_type="text/plain")

@config_router.post("/portal/config")
async def post_portal_config(request: Request, background_tasks: BackgroundTasks):
    """POST /portal/config -> Receive replacement TOML, write to USER TOML layer,
    and trigger db-config re-seeding in background."""
    if not _p()._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)

    from mios_pipe.kernel.config import (REDACTED_ARRAY_REFUSAL, UNRESOLVED_REFUSAL,
                                         AmbiguousRedactedArray, TiersUnresolved,
                                         portal_post_toml, validate_config, write_user_config,
                                         config_field_errors)
    toml_text = portal_post_toml(request.headers.get("content-type", ""), await request.body())
    if toml_text is None:
        return JSONResponse({"error": 'Invalid JSON envelope: expected {"toml": "<text>"}'}, status_code=400)

    try:
        import tomllib as _toml
    except ImportError:
        import tomli as _toml  # type: ignore

    try:
        parsed_config = _toml.loads(toml_text)
    except Exception:
        log.warning("Invalid TOML posted to /portal/config")
        return JSONResponse({"error": "Invalid TOML syntax"}, status_code=400)

    live_config = None
    try:
        import mios_toml
        from mios_pipe.routing import portal_settings
        if request.headers.get("if-match") not in (None, portal_settings.in_use()[1]):  # nothing awaits from here to the write
            return JSONResponse({"error": portal_settings.CHANGED_MEANWHILE}, status_code=412)
        live_config = mios_toml.load_merged()
    except Exception:
        log.warning("validate_config: could not load live config for drop-check")

    ok, errors = validate_config(toml_text, live_config)
    fields = config_field_errors(toml_text, live_config)
    if not ok or fields:
        log.warning("Rejected unsafe config POST (422): %d checks failed", len(errors) + len(fields))
        return JSONResponse({"error": "validation failed", "errors": errors or [f"[{f['field']}] {f['message']}" for f in fields],
                             "fields": fields}, status_code=422)

    try:
        write_user_config(parsed_config, live_config=live_config, proof=_p().PORTAL_REQUIRE_LOGIN and _p().PORTAL_PASSWORD)

        background_tasks.add_task(run_db_reseed_bg)

        return JSONResponse({"status": "ok"})
    except AmbiguousRedactedArray:
        log.warning("Refused ambiguous redacted array edit")
        return JSONResponse({"error": REDACTED_ARRAY_REFUSAL}, status_code=409)
    except Exception as e:  # TiersUnresolved: refused, nothing was written
        log.error("Failed to save configuration")
        return JSONResponse({"error": UNRESOLVED_REFUSAL if isinstance(e, TiersUnresolved) else "Unable to save configuration"}, status_code=500)

_THEME_RENDER_BIN = env_str(
    "MIOS_THEME_RENDER", "/usr/libexec/mios/mios-dotfiles-render")

def _portal_user_toml_path() -> str:
    """The user-layer override path, resolved exactly like mios_toml's USER
    layer: $MIOS_USER_TOML, else $XDG_CONFIG_HOME/mios/mios.toml, else
    ~/.config/mios/mios.toml. Read-only -- used only to report presence."""
    return (env_str("MIOS_USER_TOML")
            or os.path.join(
                env_str("XDG_CONFIG_HOME",
                               os.path.expanduser("~/.config")),
                "mios", "mios.toml"))

def _portal_theme_check() -> dict:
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

def _portal_config_status() -> dict:
    merged: dict = {}
    try:
        import mios_toml
        merged = mios_toml.load_merged() or {}
    except Exception:  # noqa: BLE001 -- fall back to the single-file tomllib read
        merged = _p()._portal_toml() or {}
    identity = merged.get("identity") if isinstance(
        merged.get("identity"), dict) else {}
    meta = merged.get("meta") if isinstance(merged.get("meta"), dict) else {}
    user = str(identity.get("mios_user") or identity.get("username") or "")
    version = str(meta.get("mios_version") or "")
    sections = sum(1 for v in merged.values() if isinstance(v, dict))
    user_path = _portal_user_toml_path()
    try:
        override = os.path.isfile(user_path)
    except Exception:  # noqa: BLE001
        override = False
    theme = _portal_theme_check()
    return {"user": user, "version": version, "sections": sections,
            "override": override, "override_path": user_path,
            "theme": theme.get("state", "unknown"),
            "theme_exit": theme.get("exit"),
            "theme_summary": theme.get("summary", "")}

@config_router.get("/portal/config/status")
async def get_portal_config_status(request: Request):
    if not _p()._portal_authed(request):
        return JSONResponse({"error": "auth required"}, status_code=401)
    try:
        status = await asyncio.to_thread(_portal_config_status)
        return JSONResponse(status)
    except Exception as e:  # noqa: BLE001 -- never crash the dashboard fetch
        log.warning("portal config status unavailable: %s", e)
        return JSONResponse({"error": "unavailable"})
