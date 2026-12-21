# AI-hint: What the Portal's Settings page reads: the settings in use without their secrets, with a mark by which a save notices that somebody else saved in between (ETag and If-Match of /portal/config); GET /portal/config?about=1 returns the shipped mios.toml with its comments (the page's explanations; secrets masked) and every value the person's own layer changed, with the value below it. Gated and saved by the routes in portal.py.
# AI-related: /usr/lib/mios/ts/portal/setpage.ts, /usr/lib/mios/agent-pipe/mios_pipe/routing/portal.py, /usr/lib/mios/agent-pipe/mios_pipe/kernel/config.py, /usr/lib/mios/agent-pipe/test_mios_portal_home.py
# AI-functions: fresh, in_use, own_values, masked, about, about_response

from __future__ import annotations

import functools
import gzip
import hashlib
import json
import logging
import os
import re
from typing import Any

from fastapi import Request
from fastapi.responses import JSONResponse, Response

from mios_pipe.kernel import config

log = logging.getLogger("mios-agent-pipe")

CHANGED_MEANWHILE = "The settings changed while this was being saved; nothing was written."
_files: list = []       # the settings files as the settings in use were read from them


def fresh() -> None:
    """Read the settings again when one of their files changed: what another program wrote is not overwritten."""
    import mios_toml

    def state(path: str) -> tuple:
        try:
            st = os.stat(path)
            return path, st.st_ino, st.st_mtime_ns, st.st_size
        except OSError:
            return (path,)
    now = [state(p) for p in mios_toml.layer_paths()]
    if now != _files:
        _files[:] = now
        mios_toml.clear_cache()


def in_use() -> tuple[str, str]:
    """The settings in use as TOML without their secrets, and their mark."""
    import mios_toml
    fresh()
    text = config.to_toml(config.redact_secrets(config.overlay_operator_toggles(mios_toml.load_merged())))
    return text, '"' + hashlib.sha256(text.encode("utf-8")).hexdigest() + '"'


def own_values(own: dict, merged: Any, base: Any, below: Any, path: tuple = ()) -> list[dict]:
    """[{path, below}] of each value in the person's own layer that changes something; below is the value without that
    layer as TOML, None where there is none. merged and below hide their secrets, base and own compare the real ones."""
    out: list[dict] = []
    for key, value in own.items():
        at, has = path + (str(key),), isinstance(base, dict) and key in base
        if not isinstance(merged, dict) or key not in merged:
            continue
        if isinstance(value, dict) and (value or not has):
            out += own_values(value, merged[key], base[key] if has else None, below[key] if has else None, at)
        elif not has or not config._same_config_value(value, base[key]):
            out.append({"path": list(at), "below": config._toml_inline(below[key]) if has else None})
    return out


def masked(text: str, merged: dict) -> str:
    """The shipped file without the values of its secrets: only its comments and defaults are read from it."""
    secret = (merged.get("security") or {}).get("secret_keys") or {}
    names = (
        {str(k).lower().removeprefix("mios_") for k in secret.get("keys") or []}
        | {str(p).rsplit(".", 1)[-1] for p in secret.get("paths") or []}
        | {"api_key", "password", "secret"}
    )
    return re.sub(
        r'(?m)^(\s*(?:' + "|".join(map(re.escape, sorted(names))) + r')\s*=\s*)(?:"[^"\n]+"|\'[^\'\n]+\')',
        r'\1"' + config.REDACTED + '"',
        text,
    )


def about() -> dict:
    import mios_toml
    merged = config.overlay_operator_toggles(mios_toml.load_merged())
    tiers = config.lower_tiers()
    own: dict = {}
    for path in [tiers.user] + mios_toml._frags(tiers.user_d):
        mios_toml.deep_merge(own, mios_toml._load_one(path))
    for dotted, value in config.operator_toggles_view(merged).items():  # kept for the person by the root helper
        mios_toml.deep_merge(own, functools.reduce(lambda inner, key: {key: inner}, reversed(dotted.split(".")), value))
    base = config.redact_secrets(tiers.base)
    with open(mios_toml._tier_dirs()[0], encoding="utf-8") as fh:
        shipped = masked(fh.read(), merged)
    return {"shipped": shipped, "own": own_values(own, config.redact_secrets(merged), tiers.base, base)}


def about_response(request: Request) -> Response:
    try:
        body = json.dumps(about(), separators=(",", ":")).encode("utf-8")
    except Exception:  # noqa: BLE001 -- the page works without it, only defaults and explanations are missing
        log.error("The settings' defaults could not be read")
        return JSONResponse({"error": "unavailable"}, status_code=500)
    headers = {"Cache-Control": "no-store", "Vary": "Accept-Encoding"}
    if "gzip" in request.headers.get("accept-encoding", ""):
        body, headers["Content-Encoding"] = gzip.compress(body, 5), "gzip"
    return Response(body, media_type="application/json", headers=headers)
