# AI-hint: Guacamole browser-desktop gating for the Portal home's desktop rows: which held roles a Windows peer may serve in the browser, the connection id/datasource bound in a client link, the secret-free connection catalog rendered by this host's Guacamole, and the private same-origin handoff to a Linux peer's own Portal. Pure helpers; imports nothing from the Portal.
# AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/agent-pipe/test_mios_portal_home.py, usr/share/mios/mios.toml
# AI-functions: guacamole_target_roles, guacamole_client_binding, guacamole_bindings, guacamole_own_binding, private_browser_host_portal, guacamole_target_available, portal_desktop_href

from __future__ import annotations

import base64
import binascii
import json
import os
import re
from typing import Any, Optional
from urllib.parse import quote, unquote, urlsplit

Json = dict[str, Any]
# A fixed safety bound on the catalog read back, matching portal_home's snapshot bound.
_MAX_SNAPSHOT = 1 << 20
_ID = re.compile(r"[a-z0-9][a-z0-9_-]{0,63}")


def guacamole_target_roles(catalogue: Json, host: Json, held: list[str]) -> list[str]:
    """A Windows peer's tag can describe its WSL guest, but cannot make Windows serve Linux desktops."""
    if not host.get("self") and str(host.get("os") or "").lower() == "windows":
        native = {r.get("id") for r in catalogue.get("roles") or []
                  if isinstance(r, dict) and "windows" in (r.get("tailscale_os") or [])}
        return [role for role in held if role in native]
    return held


def guacamole_client_binding(cid: str) -> Optional[tuple[str, str]]:
    """Read the exact Guacamole connection id and datasource embedded in the client link."""
    if not isinstance(cid, str) or not re.fullmatch(r"[A-Za-z0-9+/]{1,510}={0,2}", cid):
        return None
    try:
        ident, kind, source = base64.b64decode(cid + "=" * (-len(cid) % 4), validate=True).decode().split("\0")
    except (binascii.Error, UnicodeError, ValueError):
        return None
    return (ident, source) if ident and kind == "c" and source else None


def guacamole_bindings(merged: Json, runtime_root: str = "/run") -> set[tuple[str, str]]:
    """Read only the secret-free catalog rendered by the same local Guacamole as this Portal."""
    guac = merged.get("guacamole") if isinstance(merged, dict) else None
    guac = guac if isinstance(guac, dict) else {}
    runtime_dir = guac.get("runtime_dir")
    configured_source = guac.get("data_source")
    if not isinstance(runtime_dir, str) or not _ID.fullmatch(runtime_dir) \
            or not isinstance(configured_source, str) or not configured_source:
        return set()
    try:
        with open(os.path.join(runtime_root, runtime_dir, "connections.json"), "rb") as fh:
            raw = fh.read(_MAX_SNAPSHOT + 1)
        doc = json.loads(raw) if len(raw) <= _MAX_SNAPSHOT else None
    except (OSError, ValueError, UnicodeError):
        return set()
    if not isinstance(doc, dict) or doc.get("data_source") != configured_source or not isinstance(doc.get("data"), list):
        return set()
    return {(row["id"], configured_source) for row in doc["data"]
            if isinstance(row, dict) and isinstance(row.get("id"), str) and row["id"]}


def guacamole_own_binding(bindings: set[tuple[str, str]], labels: set[str]) -> Optional[tuple[str, str]]:
    """This machine's own MiOS desktop (mios@<one of its names>) in its catalogue. Two matches, or none, pick nothing."""
    want = {f"mios@{label.strip().lower()}" for label in labels if isinstance(label, str) and label.strip()}
    found = [b for b in bindings if b[0].lower() in want]
    return found[0] if len(found) == 1 else None


def private_browser_host_portal(target: Json, host: Json, facts: Json) -> str:
    """Keep private MiOS VNC on the target's authenticated Portal and local gateway."""
    if (target.get("entry") != "mios" or target.get("transport") != "guacamole-browser"
            or host.get("self") or host.get("online") is False
            or str(host.get("os") or "").lower() != "linux"):
        return ""
    tailnet = (facts.get("probes") or {}).get("tailnet") or {}
    suffix = str(tailnet.get("suffix") or "").lower().rstrip(".")
    dns = str(host.get("dns_name") or "").lower().rstrip(".")
    name = str(host.get("name") or "").lower()
    # Accept only a current tailnet peer's exact DNS name, not an arbitrary URL.
    if not re.fullmatch(r"[a-z0-9-]{1,100}\.ts\.net", suffix) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{0,62}", name):
        return ""
    if dns != f"{name}.{suffix}":
        return ""
    # A second, same-origin click keeps the destination's cross-site guard intact.
    return f"https://{dns}/#/@{name}/desktops"


def guacamole_target_available(target: Json, bindings: set[tuple[str, str]]) -> bool:
    """Stale browser rows must not suppress the target's other ways of connecting."""
    if target.get("transport") != "guacamole-browser":
        return True
    browser = target.get("browser")
    if not isinstance(browser, str):
        return False
    try:
        fragment = urlsplit(browser).fragment
        match = re.fullmatch(r"/client/([^?/]+)", fragment)
        return bool(match and guacamole_client_binding(unquote(match[1])) in bindings)
    except ValueError:
        return False


def portal_desktop_href(target: Json) -> str:
    """A local Guacamole stream opens in the Portal's own full-screen desktop page (portal_app: same origin, signed in to
    Guacamole by the Portal), not on Guacamole's own address, where a phone gets Guacamole's login instead of the desktop."""
    if target.get("transport") != "guacamole-browser" or not isinstance(target.get("browser"), str):
        return ""
    try:
        match = re.fullmatch(r"/client/([^?/]+)", urlsplit(target["browser"]).fragment)
    except ValueError:
        return ""
    cid = unquote(match[1]) if match else ""
    return f"/portal/desktop?c={quote(cid, safe='')}" if guacamole_client_binding(cid) else ""
