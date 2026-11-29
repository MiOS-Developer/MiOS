# AI-hint: OS-control evidence helpers: launch-receipt and execution-target reading, the window snapshot/diff and target matching, process-presence probes, and the registered desktop executor endpoints. Pure functions of their inputs; moved verbatim out of routing/oscontrol.py, which re-exports every name.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/oscontrol.py, usr/lib/mios/agent-pipe/test_mios_oscontrol.py, usr/lib/mios/agent-pipe/server.py
# AI-functions: _normalize_target_text, _execution_target, _launch_receipt, _receipt_target, _receipt_has_contradiction, _is_dispatched_unconfirmed, _target_snapshot, _probe_windows, _is_loopback_url, _should_use_windows_interop, _load_oscontrol_endpoints, _window_key, _window_diff, _win_titles, _window_delta_text, _os_target, _win_hay, _launch_proc_patterns, _proc_present, _command_succeeded
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import asyncio
import ipaddress
import json
import logging
import os
import re
import urllib.parse
from typing import Any, AsyncGenerator, Optional

log = logging.getLogger("mios-agent-pipe")


_OSCONTROL_ENDPOINTS_CACHE: Optional[list] = None


def _load_oscontrol_endpoints() -> list:
    """Refresh existing registrations for every invocation; presence is not cached."""
    try:
        import mios_db_config
        import urllib.parse
        out = []
        for section in ("os_control", "computer_use"):
            table = mios_db_config.section(None, section)
            if not isinstance(table, dict):
                continue
            rows = [(f"{section}.executor_endpoint", "local-executor" if section == "os_control" else "computer-use-executor",
                     table.get("executor_endpoint"))]
            nodes = table.get("nodes") or {}
            if isinstance(nodes, dict):
                rows.extend((f"{section}.nodes.{name}", str(name), node.get("endpoint"))
                            for name, node in nodes.items() if isinstance(node, dict))
            for registration, label, value in rows:
                if not isinstance(value, str) or not value.strip():
                    continue
                url = value.strip().rstrip("/")
                parsed = urllib.parse.urlsplit(url)
                if (parsed.scheme not in ("http", "https") or not parsed.hostname
                        or parsed.username is not None or parsed.password is not None
                        or parsed.query or parsed.fragment or parsed.port == 0
                        or any(char.isspace() or ord(char) < 32 for char in url)):
                    continue
                out.append({"label": label, "url": url, "registration_id": registration})
        return out
    except Exception:
        log.warning("registered desktop discovery failed")
        return []


_URI_SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]+:")


_UNICODE_DASH_RE = re.compile(r"[\u2010\u2011\u2012\u2013\u2014\u2015\u2212\ufe58\ufe63\uff0d]")


def _normalize_target_text(text: str) -> str:
    if not text or "://" in text or _URI_SCHEME_RE.match(text):
        return text
    return _UNICODE_DASH_RE.sub("-", text).replace("\u00ad", "")


def _execution_target(data: dict) -> Optional[dict]:
    """Only an authoritative receipt can identify the actual destination session."""
    target = data.get("execution_target") if isinstance(data, dict) else None
    keys = ("id", "platform", "session_id", "backend")
    if not isinstance(target, dict) or not all(
            isinstance(target.get(key), str) and target[key].strip() for key in keys):
        return None
    return {key: target[key].strip() for key in keys}


def _launch_receipt(result: dict) -> Optional[dict]:
    out = str((result or {}).get("output") or "").strip()
    if not out:
        return None
    try:
        parsed = json.loads(out)
        if isinstance(parsed, dict):
            return parsed
    except (TypeError, ValueError):
        pass
    for line in reversed(out.splitlines()):
        s = line.strip()
        if not s:
            continue
        candidate = None
        if s.startswith("{") and s.endswith("}"):
            candidate = s
        elif "{" in s and "}" in s:
            candidate = s[s.find("{"):s.rfind("}") + 1]
        if candidate:
            try:
                parsed = json.loads(candidate)
                if isinstance(parsed, dict):
                    return parsed
            except (TypeError, ValueError):
                continue
    return None


def _receipt_target(result: dict) -> Optional[dict]:
    return _execution_target(_launch_receipt(result) or {})


def _receipt_has_contradiction(receipt: Optional[dict]) -> bool:
    if not isinstance(receipt, dict):
        return False
    if receipt.get("status") in ("not_dispatched", "unresolved", "unknown"):
        return True
    if receipt.get("dispatched") is False or receipt.get("fired") is False:
        return True
    if receipt.get("ok") is False or receipt.get("success") is False:
        return True
    if receipt.get("error") or receipt.get("fire_error"):
        return True
    if receipt.get("failure_kind") in ("unresolved", "dispatch_error"):
        return True
    return False


def _is_dispatched_unconfirmed(result: dict) -> bool:
    if not isinstance(result, dict):
        return False
    try:
        exit_code = int(result.get("exit_code", -1))
    except (TypeError, ValueError):
        return False
    if exit_code != 69:
        return False
    receipt = _launch_receipt(result)
    if not isinstance(receipt, dict):
        return False
    if _execution_target(receipt) is None:
        return False
    if _receipt_has_contradiction(receipt):
        return False
    return bool(
        receipt.get("status") == "dispatched_unconfirmed"
        or receipt.get("dispatched") is True
        or receipt.get("fired") is True
    )


def _target_snapshot(snapshot: dict, target: Optional[dict]) -> dict:
    snapshot = snapshot or {}
    known = (snapshot.get("targets") or {}).get((target or {}).get("id"))
    available = bool(snapshot.get("ok") and target and known == target)
    windows = [window for window in snapshot.get("windows") or []
               if available and window.get("_execution_target_id") == target["id"]]
    errors = list(snapshot.get("errors") or [])
    if not available:
        errors.append("The launch destination session could not be matched to this window probe")
    return dict(snapshot, ok=available, count=len(windows), windows=windows, errors=errors)


def _probe_windows(data: dict, source: str) -> dict:
    if (not isinstance(data, dict) or not isinstance(data.get("windows"), list)
            or data.get("ok") is False or data.get("success") is False):
        raise ValueError("window probe returned no successful windows array")
    target = _execution_target(data)
    targets = {target["id"]: target} if target else {}
    windows = [dict(window, _source=source,
                    _execution_target_id=(target or {}).get("id"))
               for window in data["windows"] if isinstance(window, dict)]
    inventory = data.get("session_inventory")
    if isinstance(inventory, dict) and inventory.get("ok") is True:
        for session in inventory.get("sessions") or []:
            destination = _execution_target(session)
            if (not destination or session.get("available") is not True
                    or not isinstance(session.get("windows"), list)):
                continue
            previous = targets.get(destination["id"])
            if previous and previous != destination:
                raise ValueError("session inventory contains conflicting execution identities")
            targets[destination["id"]] = destination
            windows.extend(dict(window, _source=source,
                                _execution_target_id=destination["id"])
                           for window in session["windows"] if isinstance(window, dict))
    def _win_dedup_id(w: dict) -> str:
        hw = w.get("hwnd")
        wid = hw if hw not in (None, "", 0) else w.get("id")
        return str(wid).strip() if wid not in (None, "", 0) else ""

    unique = {(window.get("_execution_target_id"), _win_dedup_id(window),
               window.get("pid"), window.get("title")): window for window in windows}
    return {"ok": True, "execution_target": target, "targets": targets,
            "session_inventory": inventory if isinstance(inventory, dict) else None,
            "windows": list(unique.values())}


def _is_loopback_url(url: str) -> bool:
    try:
        parsed = urllib.parse.urlsplit(url or "")
        host = parsed.hostname
        if not host:
            return False
        if host == "localhost":
            return True
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def _should_use_windows_interop(ep: dict) -> bool:
    reg = str((ep or {}).get("registration_id") or "")
    if not reg.startswith("os_control."):
        return False
    if not _is_loopback_url(str((ep or {}).get("url") or "")):
        return False
    try:
        import mios_oscontrol_client
        return mios_oscontrol_client.executor_transport() == "windows-interop"
    except Exception:  # noqa: BLE001
        return False


def _window_key(w: dict) -> tuple:
    """Stable identity for diffing snapshots: prefer hwnd, else (title, proc)."""
    if not isinstance(w, dict):
        return ("?", str(w))
    hw = w.get("hwnd")
    if hw not in (None, "", 0):
        return (w.get("_execution_target_id") or w.get("_source"), "hwnd", str(hw))
    if w.get("id") not in (None, "", 0):
        return (w.get("_execution_target_id") or w.get("_source"), "id", str(w["id"]))
    return (w.get("_source"), "tp", str(w.get("title", "")), str(w.get("proc", "")))


def _window_diff(before: dict, after: dict) -> dict:
    """opened = windows in AFTER not in BEFORE; closed = the reverse."""
    before = before or {}
    after = after or {}
    b = {_window_key(w): w for w in (before.get("windows") or [])}
    a = {_window_key(w): w for w in (after.get("windows") or [])}
    opened = [a[k] for k in (a.keys() - b.keys())]
    closed = [b[k] for k in (b.keys() - a.keys())]
    return {"opened": opened, "closed": closed}


def _win_titles(wins: Optional[list]) -> str:
    out = []
    for w in (wins or [])[:12]:
        if isinstance(w, dict):
            t = str(w.get("title", "")).strip() or str(w.get("proc", "")).strip()
            if t:
                out.append(t)
    return ", ".join(out)


def _window_delta_text(diff: dict) -> str:
    bits = []
    if diff.get("opened"):
        bits.append(f"opened: {_win_titles(diff['opened'])}")
    if diff.get("closed"):
        bits.append(f"closed: {_win_titles(diff['closed'])}")
    return "; ".join(bits) or "no visible window change detected"


def _os_target(args: dict) -> str:
    if not isinstance(args, dict):
        return ""
    raw = str(args.get("app") or args.get("title") or args.get("name")
              or args.get("url") or "").strip()
    return _normalize_target_text(raw).lower()


def _win_hay(w: dict) -> str:
    raw = " ".join(str(w.get(key) or "") for key in
                   ("title", "proc", "class", "app_id", "initialClass"))
    return _normalize_target_text(raw).lower()


def _launch_proc_patterns(args: dict, result: dict) -> list:
    pats: list = []
    blob = str(result.get("output") or "") + " " + str(result.get("stderr") or "")
    for m in re.finditer(r'(?:launching|fired|run|exec)\s+([A-Za-z][A-Za-z0-9._+-]{2,})', blob):
        ref = m.group(1).strip().strip('"\'')
        if "." in ref:
            leaf = ref.split(".")[-1].lower()
            if len(leaf) >= 3 and leaf not in pats:
                pats.append(leaf)
            if ref.lower() not in pats:
                pats.append(ref.lower())
        elif len(ref) >= 3 and ref.lower() not in pats:
            pats.append(ref.lower())
    t = _os_target(args)
    if t and len(t) >= 3 and t not in pats:
        pats.append(t)
    return pats


async def _proc_present(patterns: list) -> bool:
    """True if ANY pattern matches a running process command line (global
    `pgrep -if` or Windows host `tasklist.exe`). /proc is world-readable, so the
    agent uid sees EVERY user's process cmdlines -- including the operator's flatpak
    GUIs running under bwrap. On WSL2, also queries tasklist.exe for host processes."""
    is_wsl = os.path.exists("/mnt/c/Windows/System32/tasklist.exe")
    for pat in patterns:
        if not pat or len(pat) < 3:
            continue
        try:
            p = await asyncio.create_subprocess_exec(
                "pgrep", "-if", pat,
                stdout=asyncio.subprocess.DEVNULL,
                stderr=asyncio.subprocess.DEVNULL)
            rc = await asyncio.wait_for(p.wait(), timeout=4)
            if rc == 0:
                return True
        except Exception:  # noqa: BLE001
            pass
        if is_wsl:
            try:
                exe_name = pat if pat.lower().endswith(".exe") else f"{pat}.exe"
                p = await asyncio.create_subprocess_exec(
                    "/mnt/c/Windows/System32/tasklist.exe", "/FI", f"IMAGENAME eq {exe_name}",
                    stdout=asyncio.subprocess.PIPE,
                    stderr=asyncio.subprocess.DEVNULL)
                out, _ = await asyncio.wait_for(p.communicate(), timeout=4)
                out_str = out.decode("utf-8", errors="replace")
                if exe_name.lower() in out_str.lower() and "INFO:" not in out_str:
                    return True
            except Exception:  # noqa: BLE001
                pass
    return False


def _command_succeeded(result: dict) -> bool:
    try:
        if not (bool(result.get("success")) and int(result.get("exit_code", -1)) == 0):
            return False
    except (TypeError, ValueError):
        return False
    receipt = _launch_receipt(result)
    if _receipt_has_contradiction(receipt):
        return False
    return True
