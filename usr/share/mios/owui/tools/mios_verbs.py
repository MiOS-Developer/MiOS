# AI-hint: Provides typed Python tools for the LLM to directly invoke MiOS shell verbs (launch_app, everything_search, mios_apps, mios_find) via a local Unix sock...
# AI-doc: usr/share/doc/mios/manual/tools.md
"""
title: MiOS Verbs
author: MiOS
version: 1.1.0
description: |
  Native typed tools exposing the MiOS shell verbs (launch_app,
  everything_search, mios_apps, mios_find) to the chat model. The
  model sees them in its tool_calls schema and invokes them
  directly -- no more `terminal: mios-launch beamng` indirection
  through the generic shell tool.

  Dispatch goes through the OPERATOR-side launcher broker (unix
  socket at /run/mios-launcher/launcher.sock, mode 0666, mounted
  into the OWUI container by the Quadlet). The broker runs in
  user@<uid>.service so it inherits full WSLg env (WAYLAND_DISPLAY,
  WSL2_GUI_APPS_ENABLED=1, WSL_INTEROP=/run/WSL/<pid>_interop, the
  whole DBUS session). Without that, in-container subprocess of
  /mnt/m/Programs/Everything/es.exe just returns "no match" -- WSL
  interop only works in the operator's exec context, not inside
  podman's isolated namespace.

  Broker protocol (per mios-launcher-daemon docstring):
    "<one line of shell>\\n"           -> fire-and-forget, "OK\\n" reply
    "CAPTURE: <one line of shell>\\n"  -> sync run, raw stdout+stderr reply

  Operator directive "AI-stack native (Hermes
  tools???!!)". This is the OWUI-native answer; a parallel follow-up
  could expose the same verbs as a stdio MCP server.

  Each tool returns structured JSON the model can reason over
  ({success, target, paths, output, stderr}) so a failure is
  unambiguous -- prior chats had the model claiming "I tried to
  launch X" while the shell call had silently failed.

requirements:
  pydantic
"""

from __future__ import annotations

import asyncio
import datetime
import json
import os
import re
import shlex
import socket
import urllib.error
import urllib.request
from typing import Literal, Optional

from pydantic import BaseModel, Field

PositionLiteral = Literal[
    "default",
    "as-is",
    "center", "left", "right", "top", "bottom",
    "top-left", "top-right", "bottom-left", "bottom-right",
    "maximize",
]
CloseModeLiteral = Literal["graceful", "force"]
ScreenshotTargetLiteral = Literal["primary", "active-window", "all-monitors"]
ScreenshotActionLiteral = Literal["save", "clipboard", "open"]

LAUNCHER_SOCKET = os.environ.get(
    "MIOS_LAUNCHER_SOCK", "/run/mios-launcher/launcher.sock"
)

def _broker_send(line: str, timeout: float, capture: bool, max_stdout: int = 12000) -> dict:
    """Talk to the operator-side launcher broker. Returns a dict the
    model can reason over deterministically. Never raises."""
    if not line.strip():
        return {"success": False, "exit_code": -1,
                "stdout": "", "stderr": "empty command"}
    if not os.path.exists(LAUNCHER_SOCKET):
        return {"success": False, "exit_code": -1, "stdout": "",
                "stderr": f"launcher broker socket not present at {LAUNCHER_SOCKET} "
                          "(mios-launcher.service down? container missing the mount?)"}
    if capture:
        payload = (f"CAPTURE_JSON: {line}").encode("utf-8") + b"\n"
    else:
        payload = line.encode("utf-8") + b"\n"
    timed_out = False
    try:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.settimeout(timeout)
        s.connect(LAUNCHER_SOCKET)
        s.sendall(payload)
        chunks: list[bytes] = []
        try:
            while True:
                buf = s.recv(65536)
                if not buf:
                    break
                chunks.append(buf)
        except socket.timeout:
            timed_out = True
        finally:
            s.close()
    except OSError as e:
        return {"success": False, "exit_code": -1,
                "stdout": "", "stderr": f"broker connect: {e}"}
    raw = b"".join(chunks).decode("utf-8", errors="replace").strip()
    if capture:
        if timed_out and not raw:
            return {"success": False, "exit_code": -1,
                    "stdout": "", "stderr": f"broker timed out after {timeout}s"}
        if not raw:
            return {"success": False, "exit_code": -1,
                    "stdout": "", "stderr": "broker returned empty reply"}
        try:
            j = json.loads(raw)
        except (json.JSONDecodeError, ValueError):
            j = None
        if not isinstance(j, dict) or not j:
            if timed_out:
                return {"success": False, "exit_code": -1,
                        "stdout": raw[:max_stdout] if max_stdout > 0 else raw,
                        "stderr": f"broker timed out after {timeout}s with incomplete reply"}
            if raw.startswith("ERROR:"):
                return {"success": False, "exit_code": -1,
                        "stdout": "", "stderr": raw}
            return {"success": True, "exit_code": 0,
                    "stdout": raw[:max_stdout] if max_stdout > 0 else raw, "stderr": ""}
        exit_code = int(j.get("exit_code", -1))
        stdout_val = j.get("stdout") or ""
        return {
            "success": exit_code == 0,
            "exit_code": exit_code,
            "stdout": stdout_val[:max_stdout] if max_stdout > 0 else stdout_val,
            "stderr": (j.get("stderr") or "")[:4000],
        }
    if raw.startswith("OK"):
        return {"success": True, "exit_code": 0,
                "stdout": "", "stderr": ""}
    if timed_out and not raw:
        return {"success": False, "exit_code": -1,
                "stdout": "", "stderr": f"broker timed out after {timeout}s"}
    return {"success": False, "exit_code": -1,
            "stdout": "", "stderr": raw or "broker returned no reply"}


async def _broker_send_async(line: str, timeout: float, capture: bool, max_stdout: int = 12000) -> dict:
    """Run blocking broker socket I/O off the Open WebUI asyncio event loop.

    Prevents starving UI SSE heartbeats and avoids self-call deadlocks when a
    brokered CLI (such as mios-knowledge-search) queries Open WebUI's HTTP API.
    """
    return await asyncio.to_thread(_broker_send, line, timeout, capture, max_stdout)


# Open WebUI holds a spec list for this tool that mios-owui-install-tools DERIVES from
# mios.toml [ai.tool_catalogue] and [owui.verbs_tool]; it appends the name -> verb map
# below to the installed copy. A listed name without its own method in Tools runs
# through agent-pipe /v1/dispatch: the dispatcher, approval gate and unavailable
# reasons every MiOS AI entry point shares.
_CATALOGUE_DISPATCH: dict = {}


def _agent_pipe_base() -> str:
    """agent-pipe's origin: explicit, else Open WebUI's own OpenAI connection."""
    explicit = os.environ.get("MIOS_AGENT_PIPE_URL", "").strip().rstrip("/")
    if explicit:
        return explicit
    base = os.environ.get("OPENAI_API_BASE_URL", "").strip().rstrip("/")
    return base[:-3] if base.endswith("/v1") else base


def _dispatch_verb(verb: str, args: dict, conversation: str, timeout: float) -> dict:
    """One verb through agent-pipe /v1/dispatch. Never raises."""
    base = _agent_pipe_base()
    if not base:
        return {"success": False, "stderr": "agent-pipe endpoint unknown (OPENAI_API_BASE_URL unset)"}
    body = {"tool": verb, "args": args}
    if conversation:
        body["conversation"] = conversation
    headers = {"Content-Type": "application/json", "Accept": "application/json"}
    key = os.environ.get("OPENAI_API_KEY", "").strip()
    if key:
        headers["Authorization"] = "Bearer " + key
    request = urllib.request.Request(base + "/v1/dispatch", data=json.dumps(body).encode("utf-8"),
                                     headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            reply = json.loads(response.read().decode("utf-8", errors="replace") or "{}")
    except urllib.error.HTTPError as error:
        error.close()
        return {"success": False, "stderr": f"agent-pipe dispatch: HTTP {error.code}"}
    except (OSError, ValueError) as error:
        return {"success": False, "stderr": f"agent-pipe dispatch: {type(error).__name__}"}
    return reply if isinstance(reply, dict) else {"success": False, "stderr": "agent-pipe dispatch: bad reply"}

def _parse_launch_receipt(out: str) -> Optional[dict]:
    """Extract the structured JSON launch receipt from broker stdout, if present."""
    for line in reversed((out or "").splitlines()):
        s = line.strip()
        if s.startswith("{") and s.endswith("}"):
            try:
                parsed = json.loads(s)
                if isinstance(parsed, dict):
                    return parsed
            except (json.JSONDecodeError, ValueError):
                continue
    return None


def _format_launch_result(result: dict) -> dict:
    """Build an accurate, non-retry-inducing launch result from mios-launch/mios-windows."""
    out = (result.get("stdout") or "").strip()
    stderr = result.get("stderr", "")
    receipt = _parse_launch_receipt(out)
    target = ""
    verdict = None
    status = None
    dispatched = None
    confirmed = None
    if isinstance(receipt, dict):
        target = str(receipt.get("target") or receipt.get("app") or "").strip()
        verdict = receipt.get("verdict")
        status = receipt.get("status")
        if isinstance(receipt.get("dispatched"), bool):
            dispatched = receipt["dispatched"]
        elif isinstance(receipt.get("fired"), bool):
            dispatched = receipt["fired"]
        if isinstance(receipt.get("confirmed"), bool):
            confirmed = receipt["confirmed"]
        elif isinstance(receipt.get("launched"), bool):
            confirmed = receipt["launched"]
    if not target:
        for line in out.splitlines():
            if line.startswith("mios-launch:") and " -> " in line:
                target = line.split(" -> ", 1)[1].strip()
                break
            if "launched" in line.lower() or " -> " in line:
                target = line.strip()[:300]
                break

    # A dispatched-but-unconfirmed launch (e.g., protocol handler / launcher such as
    # steam:// or an already-running single-instance app) already fired on the OS.
    # Surface dispatch truthfully and instruct the model NOT to retry in a loop.
    dispatched_unconfirmed = (
        status == "dispatched_unconfirmed"
        or (dispatched is True and confirmed is False)
    )
    success = bool(result.get("success")) or dispatched_unconfirmed
    payload: dict = {
        "success": success,
        "target": target,
        "broker_output": out[:600],
        "stderr": stderr,
    }
    if status:
        payload["status"] = status
    elif confirmed is True:
        payload["status"] = "confirmed"
    elif dispatched_unconfirmed:
        payload["status"] = "dispatched_unconfirmed"
    if dispatched is not None:
        payload["dispatched"] = dispatched
    if confirmed is not None:
        payload["confirmed"] = confirmed
    if verdict is not None:
        payload["verdict"] = verdict
    if dispatched_unconfirmed:
        payload["note"] = (
            "Launch command was dispatched to the OS/launcher, but a new foreground "
            "window was not confirmed within the verification timeout (for example, "
            "a game launcher or background app is still starting, or it is already open). "
            "Do NOT call launch_app or open_app again; report this dispatched status honestly."
        )
    return payload


_MD_IMG_RE = re.compile(r"!\[[^\]]*\]\([^)]*\)")
_EMPTY_LINK_RE = re.compile(r"\[\s*\]\([^)]*\)")
_NAV_BULLET_RE = re.compile(r"(?m)^\s*[\*\-+]\s*(?:__\s*)?\[[^\]]*\]\([^)]*\)\s*$")
_NAV_DROPDOWN_RE = re.compile(r"(?m)^\s*[\*\-+]\s*(?:__\s*)?[^\n]{1,60}[▼▲]\s*$")
_INLINE_LINK_RE = re.compile(r"\[([^\]]+)\]\((?:https?|ftp|mailto|javascript)[^)]*\)")
_DATA_URI_RE = re.compile(r"\(data:[^)]*\)")
_EMPTY_BULLET_RE = re.compile(r"(?m)^\s*[\*\-+]\s*[)_\]\s]*$")
_MULTI_BLANK_RE = re.compile(r"\n{3,}")
_H1_RE = re.compile(r"(?m)^#\s+\S+")

_INTERSTITIAL_MARKERS = (
    "performing security verification",
    "enable javascript and cookies to continue",
    "checking your browser before accessing",
    "verify you are human",
    "attention required! | cloudflare",
    "just a moment...",
)


def _parse_json_stdout(raw: str) -> Optional[dict]:
    """Parse structured JSON object from broker stdout, tolerating stray log
    lines before or after the JSON payload."""
    text = (raw or "").strip()
    if not text:
        return None
    try:
        parsed = json.loads(text)
        if isinstance(parsed, dict):
            return parsed
    except (json.JSONDecodeError, ValueError):
        pass
    for line in reversed(text.splitlines()):
        s = line.strip()
        if s.startswith("{") and s.endswith("}"):
            try:
                parsed = json.loads(s)
                if isinstance(parsed, dict):
                    return parsed
            except (json.JSONDecodeError, ValueError):
                continue
    return None


def _is_bot_interstitial(text: str) -> bool:
    """Detect short anti-bot / security-verification interstitial pages so
    fetch_page never mistakes a challenge screen for real article content."""
    low = (text or "").strip().lower()
    if not low or len(low) > 2500:
        return False
    hits = sum(1 for m in _INTERSTITIAL_MARKERS if m in low)
    if hits >= 2:
        return True
    return hits == 1 and ("ray id" in low or "cloudflare" in low or len(low) < 600)


def _clean_page_text(text: str) -> str:
    """Strip structural site/navbar markdown chrome (language bars, link-only nav
    menus, embedded images) so the char budget holds actual page content."""
    if not text:
        return ""
    s = _MD_IMG_RE.sub("", text)
    s = _EMPTY_LINK_RE.sub("", s)
    s = _NAV_BULLET_RE.sub("", s)
    s = _NAV_DROPDOWN_RE.sub("", s)
    s = _INLINE_LINK_RE.sub(r"\1", s)
    s = _DATA_URI_RE.sub("", s)
    s = _EMPTY_BULLET_RE.sub("", s)
    # If a large leading nav header precedes the first H1 heading, skip straight
    # to the article heading so the char budget starts with real content.
    m_h1 = _H1_RE.search(s)
    if m_h1 and m_h1.start() >= 200:
        prefix_lines = [ln.strip() for ln in s[:m_h1.start()].splitlines() if ln.strip()]
        if prefix_lines:
            nav_like = sum(
                1 for ln in prefix_lines
                if len(ln) < 60 and not any(ch in ln for ch in ".!?")
            )
            if nav_like / len(prefix_lines) >= 0.55:
                s = s[m_h1.start():]
    # Drop short link-menu chrome lines (single bare menu words before real paragraphs)
    lines = [ln.rstrip() for ln in s.splitlines()]
    kept: list[str] = []
    seen_substantive = False
    for ln in lines:
        stripped = ln.strip()
        if not stripped:
            if seen_substantive:
                kept.append("")
            continue
        if stripped in ("__", "Back", "__Back __"):
            continue
        if not seen_substantive and not stripped.startswith("#") and len(stripped) < 28 and not any(ch in stripped for ch in ".!?:0123456789"):
            continue
        seen_substantive = True
        kept.append(ln)
    cleaned = _MULTI_BLANK_RE.sub("\n\n", "\n".join(kept)).strip()
    return cleaned or s.strip()


class Tools:
    class Valves(BaseModel):
        ENABLED: bool = Field(
            default=True,
            description="Master on/off for all MiOS verbs.",
        )
        LAUNCH_TIMEOUT_S: float = Field(
            default=45.0,
            description="Timeout for launch_app/open_app dispatch and executor window verification (matches mios-windows executor 45s verify budget for Steam/UWP/GUI apps).",
        )
        SEARCH_TIMEOUT_S: float = Field(
            default=20.0,
            description="Timeout for everything_search (Voidtools es.exe; sub-100ms typical).",
        )
        INVENTORY_TIMEOUT_S: float = Field(
            default=60.0,
            description="Timeout for mios_apps inventory (rebuilds Windows app cache on first call after wipe; can take ~30s).",
        )
        DISPATCH_TIMEOUT_S: float = Field(
            default=120.0,
            description="Timeout for a catalogue verb run through agent-pipe /v1/dispatch.",
        )

    def __init__(self) -> None:
        self.valves = self.Valves()

    def __getattr__(self, name: str):
        """A derived catalogue name without its own method: dispatch it through
        agent-pipe under this chat's conversation key, so an approval-gated call
        is released by the operator's "yes" in the same chat."""
        entry = _CATALOGUE_DISPATCH.get(name) if not name.startswith("_") else None
        if not isinstance(entry, dict) or not entry.get("verb"):
            raise AttributeError(name)
        verb = str(entry["verb"])

        async def _call(__metadata__: Optional[dict] = None, __chat_id__: Optional[str] = None,
                        **kwargs) -> str:
            if not self.valves.ENABLED:
                return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
            chat = str((__metadata__ or {}).get("chat_id") or __chat_id__ or "").strip()
            conversation = f"openwebui:{chat[:128]}" if chat else ""
            args = {k: v for k, v in kwargs.items() if not k.startswith("__") and v is not None}
            result = await asyncio.to_thread(_dispatch_verb, verb, args, conversation,
                                             self.valves.DISPATCH_TIMEOUT_S)
            return json.dumps(result)

        _call.__name__ = name
        _call.__doc__ = str(entry.get("doc") or name)
        return _call

    async def launch_app(self, name: str, __user__: Optional[dict] = None) -> str:
        """Launch a MiOS-registered app by short name (SIDE-EFFECT WRITE
        action -- actually starts the application). NEVER call this just
        to check whether an app is installed; use read-only `mios_apps`
        or `mios_find` for installation checks.

        Resolves through the canonical mios-launch chain (internal-service
        alias -> URL/URI literal -> Windows GUI shortname -> Windows games
        inventory -> MiOS shim -> Linux GUI -> plain CLI). Steam, Epic,
        GOG, Xbox, Battle.net games all dispatch via the Windows
        protocol handler.

        Uses the launcher broker's CAPTURE mode so the resolved target
        line ("mios-launch: <DisplayName> -> <cmd>") comes back and the
        tool can surface it. Launch is still detached on the broker
        side -- mios-launch exec's into mios-windows which Start-Process
        the URI; the protocol handler takes over and returns instantly.

        :param name: App short name. Case-insensitive substring matches
            against the Windows games inventory; exact for shortnames.
            Examples: "beamng", "notepad", "chromedev", "marvel rivals".
        :return: JSON string with {success, target, stderr}.
            success=true means the launch was DISPATCHED (the protocol
            handler took over); the app may take seconds to render its
            window.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        cmd = f"mios-launch {shlex.quote(name)}"
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        return json.dumps(_format_launch_result(result))

    async def everything_search(
        self,
        query: str,
        limit: int = 10,
        ext: str = "",
        __user__: Optional[dict] = None,
    ) -> str:
        """Search the Windows NTFS index via Voidtools Everything CLI.
        Returns one Windows path per stdout line. Sub-100ms typical;
        covers EVERY mounted NTFS drive. ALWAYS prefer this over
        recursive `find` / `dir /s` / `Get-ChildItem -Recurse` when
        looking for any file or installation on the host.

        :param query: Everything query string. Supports substring,
            wildcards ("BeamNG*.exe"), path filters ("path:steamapps"),
            size ("size:>1gb"), modify-date ("dm:today"), etc.
        :param limit: Max results to return (default 10).
        :param ext: Optional comma-separated extension filter
            (e.g. "exe,lnk"). Empty = no filter.
        :return: JSON string with {success, paths[], count, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        cmd = f"mios-everything {shlex.quote(query)} -n {int(limit)}"
        if ext.strip():
            cmd += f" -ext {shlex.quote(ext.strip())}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        paths = [p for p in (result.get("stdout") or "").splitlines() if p.strip()]
        return json.dumps({
            "success": result["success"] and bool(paths),
            "paths": paths,
            "count": len(paths),
            "stderr": result.get("stderr", ""),
        })

    async def fs_search(
        self,
        query: str,
        limit: int = 20,
        ext: str = "",
        path: str = "",
        type: str = "",
        __user__: Optional[dict] = None,
    ) -> str:
        """Search the Linux filesystem inside the MiOS-DEV / host environment.
        Returns one absolute Linux path per stdout line. Backend prefers
        plocate (sub-100ms) -> locate -> find (POSIX fallback). Default
        scope: /usr /etc /var/lib /opt /home /root /var/log /usr/share/mios
        /var/lib/mios. Skips /proc /sys /run /dev /tmp /mnt /var/cache.

        :param query: substring (case-insensitive) on basename or full path.
        :param limit: max results (default 20).
        :param ext: comma-separated extension filter (e.g. "py,toml").
        :param path: optional subtree to restrict the search to.
        :param type: "f" files only, "d" directories only; empty = both.
        :return: JSON string with {success, paths[], count, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        cmd = f"mios-locate {shlex.quote(query)} -n {int(limit)}"
        if ext.strip():
            cmd += f" -ext {shlex.quote(ext.strip())}"
        if path.strip():
            cmd += f" -path {shlex.quote(path.strip())}"
        if type.strip() in ("f", "d"):
            cmd += f" -type {type.strip()}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        paths = [p for p in (result.get("stdout") or "").splitlines() if p.strip()]
        return json.dumps({
            "success": result["success"] and bool(paths),
            "paths": paths,
            "count": len(paths),
            "stderr": result.get("stderr", ""),
        })

    async def web_search(
        self,
        query: str,
        limit: int = 5,
        __user__: Optional[dict] = None,
    ) -> str:
        """Search the WEB via the local, self-hosted SearXNG metasearch.

        USE THIS for ANYTHING from the internet or the current world:
        weather, news, current events, event dates/times/locations,
        prices, products, people, places, scores, facts, general
        knowledge -- any question whose answer is not a file on this
        machine. Returns real fetched results so the model can cite the
        source. NEVER invent a live fact (weather, an event schedule, a
        price) when this tool can fetch it; a current/world question
        answered from memory is the stale-data / fabrication defect.

        This is NOT file search -- everything_search / fs_search /
        directory_lookup find FILES on disk and return nothing useful
        for a knowledge or current-events query.

        :param query: the natural-language search query. For "latest",
            "newest", or "recent" topics, always use the live current year
            (never an outdated past year).
        :param limit: max results to return (default 5).
        :return: JSON {success, query, count, answers[], infoboxes[],
            results:[{title,url,content}]}. success=false with an
            `error` field when the web / SearXNG is unreachable -- in
            that case say you could not reach the web; do NOT fabricate.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        cmd = f"mios-web-search -n {int(limit)} {shlex.quote(query)}"
        result = await _broker_send_async(
            cmd,
            timeout=max(self.valves.SEARCH_TIMEOUT_S, 20),
            capture=True,
            max_stdout=65536,
        )
        out = (result.get("stdout") or "").strip()
        parsed = _parse_json_stdout(out)
        if isinstance(parsed, dict):
            today = datetime.date.today()
            parsed["current_date"] = today.isoformat()
            parsed["current_year"] = today.year
            if parsed.get("results"):
                parsed["grounding_rule"] = (
                    f"Today is {today.isoformat()} (current year {today.year}). "
                    "Report ONLY titles, models, facts, dates, versions, and URLs actually present in results[] above "
                    "or read via fetch_page(). Cite clickable [Title](URL) sources from actual tool results. "
                    f"If snippets are truncated or mention a list/compilation without listing specific items, "
                    f"call fetch_page(url) on a relevant {today.year} article URL before answering (if one URL fails, "
                    f"try another URL from results[] or refine web_search with {today.year}). "
                    "NEVER invent, pad, or fabricate items from pre-2025 training memory."
                )
            return json.dumps(parsed)
        return json.dumps({
            "success": False,
            "raw": out[:2000],
            "stderr": result.get("stderr", ""),
        })

    async def fetch_page(
        self,
        url: str,
        max_chars: int = 4000,
        __user__: Optional[dict] = None,
    ) -> str:
        """Fetch and extract the actual readable content of ONE web page URL
        (fast HTML extraction with automatic Crawl4AI Chrome-CDP / Camoufox
        and self-hosted Firecrawl fallback for JS-rendered pages).

        USE THIS right after `web_search` whenever a search snippet is
        truncated, refers to a list/article/release notes without showing the
        actual items or details, or when you need to verify exact facts,
        versions, release dates, or specs directly from the source page.

        :param url: Concrete http:// or https:// URL to fetch and read.
        :param max_chars: Maximum characters of extracted text/markdown to
            return (default 4000, capped at 12000).
        :return: JSON {success, url, title, published_date, engine, content,
            current_date, grounding_rule, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        clean_url = (url or "").strip()
        if not clean_url.lower().startswith(("http://", "https://")):
            return json.dumps({
                "success": False,
                "url": clean_url,
                "stderr": "fetch_page requires an absolute http:// or https:// URL (call web_search first to find URLs).",
            })
        cap = max(500, min(12000, int(max_chars or 4000)))
        raw_cap = max(cap * 4, 16000)
        crawl_cap = max(cap * 6, 64000)
        broker_cap = 262144

        title = ""
        published_date = ""
        content = ""
        engine = "web_extract"
        tried: list[str] = []
        tier_errors: list[str] = []

        # Tier 1: fast HTML extractor
        tried.append("web_extract")
        ext_cmd = f"mios-web-extract -n {raw_cap} {shlex.quote(clean_url)}"
        ext_res = await _broker_send_async(
            ext_cmd,
            timeout=max(self.valves.SEARCH_TIMEOUT_S, 20),
            capture=True,
            max_stdout=broker_cap,
        )
        ext_json = _parse_json_stdout(ext_res.get("stdout") or "")
        if isinstance(ext_json, dict):
            title = str(ext_json.get("title") or "").strip()
            published_date = str(
                ext_json.get("published_date") or ext_json.get("modified_date") or ""
            ).strip()
            if ext_json.get("success"):
                cand = _clean_page_text(
                    str(ext_json.get("article_text") or ext_json.get("content") or "").strip()
                )
                if cand and not _is_bot_interstitial(cand):
                    content = cand
                elif cand:
                    tier_errors.append("web_extract: blocked by site verification interstitial")
            elif ext_json.get("error"):
                tier_errors.append(f"web_extract: {str(ext_json.get('error'))[:160]}")
        elif ext_res.get("stderr"):
            tier_errors.append(f"web_extract: {str(ext_res.get('stderr'))[:160]}")

        # Tier 2a: Crawl4AI (Chrome CDP -> automatic Camoufox inside service)
        crawl_engine = ""
        if len(content) < 250:
            tried.append("crawl4ai")
            crawl_cmd = (
                f"mios-crawl --json --max-chars {crawl_cap} --timeout 25 {shlex.quote(clean_url)}"
            )
            crawl_res = await _broker_send_async(
                crawl_cmd,
                timeout=max(self.valves.LAUNCH_TIMEOUT_S, 35),
                capture=True,
                max_stdout=broker_cap,
            )
            crawl_json = _parse_json_stdout(crawl_res.get("stdout") or "")
            if isinstance(crawl_json, dict):
                crawl_engine = str(crawl_json.get("engine") or "")
                if crawl_json.get("success"):
                    c_md = _clean_page_text(str(crawl_json.get("markdown") or "").strip())
                    if c_md and not _is_bot_interstitial(c_md) and len(c_md) > len(content):
                        content = c_md
                        title = str(crawl_json.get("title") or title).strip()
                        engine = crawl_engine or "crawl4ai"
                    elif c_md and _is_bot_interstitial(c_md):
                        tier_errors.append(f"{crawl_engine or 'crawl4ai'}: site verification interstitial")
                elif crawl_json.get("error"):
                    tier_errors.append(f"crawl4ai: {str(crawl_json.get('error'))[:160]}")
            elif crawl_res.get("stderr"):
                tier_errors.append(f"crawl4ai: {str(crawl_res.get('stderr'))[:160]}")

        # Tier 2b: explicit Camoufox retry if Chrome CDP returned thin/empty content
        if len(content) < 250 and "camoufox" not in crawl_engine.lower():
            tried.append("camoufox")
            cam_cmd = (
                f"mios-crawl --camoufox --json --max-chars {crawl_cap} --timeout 35 {shlex.quote(clean_url)}"
            )
            cam_res = await _broker_send_async(
                cam_cmd,
                timeout=max(self.valves.LAUNCH_TIMEOUT_S, 45),
                capture=True,
                max_stdout=broker_cap,
            )
            cam_json = _parse_json_stdout(cam_res.get("stdout") or "")
            if isinstance(cam_json, dict) and cam_json.get("success"):
                cam_md = _clean_page_text(str(cam_json.get("markdown") or "").strip())
                if cam_md and not _is_bot_interstitial(cam_md) and len(cam_md) > len(content):
                    content = cam_md
                    title = str(cam_json.get("title") or title).strip()
                    engine = str(cam_json.get("engine") or "camoufox")
                elif cam_md and _is_bot_interstitial(cam_md):
                    tier_errors.append("camoufox: site verification interstitial")
            elif isinstance(cam_json, dict) and cam_json.get("error"):
                tier_errors.append(f"camoufox: {str(cam_json.get('error'))[:160]}")
            elif cam_res.get("stderr"):
                tier_errors.append(f"camoufox: {str(cam_res.get('stderr'))[:160]}")

        # Tier 3: self-hosted Firecrawl fallback
        if len(content) < 250:
            tried.append("firecrawl")
            fc_cmd = (
                f"mios-firecrawl --json --max-chars {crawl_cap} --timeout 25 {shlex.quote(clean_url)}"
            )
            fc_res = await _broker_send_async(
                fc_cmd,
                timeout=max(self.valves.LAUNCH_TIMEOUT_S, 35),
                capture=True,
                max_stdout=broker_cap,
            )
            fc_json = _parse_json_stdout(fc_res.get("stdout") or "")
            if isinstance(fc_json, dict) and fc_json.get("success"):
                f_md = _clean_page_text(str(fc_json.get("markdown") or "").strip())
                if f_md and not _is_bot_interstitial(f_md) and len(f_md) > len(content):
                    content = f_md
                    title = str(fc_json.get("title") or title).strip()
                    engine = str(fc_json.get("engine") or "firecrawl")
                elif f_md and _is_bot_interstitial(f_md):
                    tier_errors.append("firecrawl: site verification interstitial")
            elif isinstance(fc_json, dict) and fc_json.get("error"):
                tier_errors.append(f"firecrawl: {str(fc_json.get('error'))[:160]}")
            elif fc_res.get("stderr"):
                tier_errors.append(f"firecrawl: {str(fc_res.get('stderr'))[:160]}")

        if not content:
            err_msg = "; ".join(tier_errors) or "Page returned no extractable content."
            return json.dumps({
                "success": False,
                "url": clean_url,
                "engine": tried[-1] if tried else engine,
                "tried_engines": tried,
                "stderr": (
                    f"{err_msg[:360]} Try a different URL from web_search results instead of retrying this URL."
                )[:460],
            })
        today = datetime.date.today()
        return json.dumps({
            "success": True,
            "url": clean_url,
            "title": title,
            "published_date": published_date,
            "engine": engine,
            "chars": len(content[:cap]),
            "content": content[:cap],
            "current_date": today.isoformat(),
            "grounding_rule": (
                f"Today is {today.isoformat()} (current year {today.year}). "
                f"Summarize ONLY facts, models, titles, dates, and versions actually present in content above, "
                f"and cite [{title or clean_url}]({clean_url}). "
                "Do NOT invent or pad details from pre-2025 training memory."
            ),
        })

    async def mios_apps(
        self,
        filter: str = "",
        __user__: Optional[dict] = None,
    ) -> str:
        """Inventory installed apps across all sources (Steam, Epic,
        Xbox/Microsoft Store, flatpak, RPM with .desktop, Windows
        shortcuts, MiOS shims, CLIs). Cached 5 minutes.

        :param filter: Case-insensitive substring filter on app names.
            Supports comma-separated keywords (e.g. "app1,app2") to check
            multiple specific apps in ONE small response. Pass ONLY the
            exact app name(s) you are checking for installation -- never
            filter on an unrelated app from another part of the prompt.
        :return: JSON string with {success, output, stderr} where
            output is the formatted matching inventory lines.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        raw_filter = (filter or "").strip()
        terms = [t.strip().lower() for t in raw_filter.replace("|", ",").split(",") if t.strip()]
        if len(terms) == 1:
            cmd = f"mios-apps --filter {shlex.quote(terms[0])}"
        else:
            cmd = "mios-apps"
        result = await _broker_send_async(cmd, timeout=self.valves.INVENTORY_TIMEOUT_S, capture=True)
        out = result.get("stdout") or ""
        if len(terms) > 1:
            matched: list[str] = []
            current_hdr = ""
            hdr_emitted = False
            for line in out.splitlines():
                if line.startswith("== ") and line.endswith(" =="):
                    current_hdr = line
                    hdr_emitted = False
                    continue
                low = line.lower()
                if any(term in low for term in terms):
                    if current_hdr and not hdr_emitted:
                        matched.append(current_hdr)
                        hdr_emitted = True
                    matched.append(line)
            out = "\n".join(matched) if matched else f"(no installed apps matched: {', '.join(terms)})"
        max_chars = 3500
        truncated = len(out) > max_chars
        payload: dict = {
            "success": result["success"],
            "output": out[:max_chars],
            "stderr": result.get("stderr", ""),
        }
        if truncated:
            payload["truncated"] = True
            payload["total_chars"] = len(out)
            payload["hint"] = "Output truncated. Pass filter='term1,term2' to check specific apps."
        return json.dumps(payload)

    async def mios_find(self, name: str, __user__: Optional[dict] = None) -> str:
        """Look up an app's launch info across all MiOS-known sources.
        Faster than mios_apps when you just need ONE app's metadata
        (~60ms vs ~2s). Returns the launch command + source category
        if found.

        :param name: App short name or display-name substring.
        :return: JSON string with {success, output, stderr}.
            If found, output is the launch hint; if not, suggested
            next steps (try everything_search with broader query, etc.).
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        cmd = f"mios-find {shlex.quote(name)}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "output": (result.get("stdout") or "")[:4000],
            "stderr": result.get("stderr", ""),
        })

    async def knowledge_search(
        self,
        query: str,
        collection: str = "",
        top_k: int = 5,
        __user__: Optional[dict] = None,
    ) -> str:
        """Search OWUI's RAG knowledge collections for chunks
        relevant to `query`. Use this when the operator references
        prior conversations, the MiOS documentation, project notes,
        or any context that lives in a knowledge collection. Hits
        come back with {score, source, snippet} so the model can
        cite the source in its reply.

        Unlike OWUI's automatic pre-LLM RAG (which fires once per
        turn against the user prompt verbatim), this verb lets the
        agent issue ADDITIONAL queries with refined wording mid-
        tool-loop -- so a multi-step reasoning chain can pull
        targeted context after running other tools first (e.g.
        list installed games via mios_apps, then knowledge_search
        for the operator's prior notes about those games).

        :param query: The natural-language query string. Embedded
            via OWUI's configured embedding model.
        :param collection: Collection name OR id to scope the
            search. Empty = search all known collections.
        :param top_k: Number of chunks to return (1-20, default 5).
        :return: JSON string with {ok, query, collection,
            collection_id, hits:[{score, source, snippet}, ...]}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        if not query.strip():
            return json.dumps({"success": False, "stderr": "query is required"})
        top_k = max(1, min(20, int(top_k)))
        cmd = (f"mios-knowledge-search --json "
               f"--top-k {top_k} "
               f"{shlex.quote(query)}")
        if collection.strip():
            cmd += f" --collection {shlex.quote(collection.strip())}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return (result.get("stdout") or "").strip() or json.dumps({
            "success": False,
            "stderr": (result.get("stderr") or "")[:400],
        })

    async def directory_lookup(
        self,
        query: str,
        root: str = "",
        ext: str = "",
        kind: str = "",
        limit: int = 20,
        __user__: Optional[dict] = None,
    ) -> str:
        """Query the cached filesystem map mios-daemon maintains in
        Postgres + pgvector. Sub-100ms typical (DB query) vs the 60ms+ live
        mios-find / fs_search. The map is rebuilt every 15 min from
        operator-configured roots (vendor MiOS dirs + operator
        home + Windows mounts) and carries one-line summaries for
        text-shaped files so the model can rank relevance before
        opening each hit.

        Use this FIRST when the operator asks about a file or
        directory anywhere in the system. Fall back to mios-find
        or everything_search only when this returns no hits.

        :param query: Case-insensitive substring match against
            basename + path + summary.
        :param root: Filter to one root label (e.g. "mios-vendor",
            "operator-home", "windows-home"). Empty = search all.
        :param ext: File-extension filter (".md", ".toml", ...).
        :param kind: "file" | "dir" | "symlink" -- empty = any.
        :param limit: Max hits to return (default 20).
        :return: JSON {ok, query, filters, hits: [{path, kind,
            size, mtime, ext, summary, root_label}, ...]}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        if not query.strip():
            return json.dumps({"success": False, "stderr": "query is required"})
        cmd = f"mios-directory-lookup --json --limit {int(limit)} {shlex.quote(query)}"
        if root.strip():
            cmd += f" --root {shlex.quote(root.strip())}"
        if ext.strip():
            cmd += f" --ext {shlex.quote(ext.strip())}"
        if kind.strip():
            cmd += f" --kind {shlex.quote(kind.strip())}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return (result.get("stdout") or "").strip() or json.dumps({
            "success": False,
            "stderr": (result.get("stderr") or "")[:400],
        })

    async def os_recipe(
        self,
        name: str,
        params: Optional[dict] = None,
        os: str = "",
        __user__: Optional[dict] = None,
    ) -> str:
        """Run a NAMED, allow-listed OS shell recipe declared in
        mios.toml [recipes.*]. Picks the OS-appropriate template
        (linux / windows), shell-escapes every param, optionally
        converts Linux paths to Windows paths via wslpath, and
        dispatches via the operator-side broker.

        SSOT: every runnable recipe lives in mios.toml -- adding a
        new shell verb is a TOML edit, no code change. Hardening:
            * Only declared recipes execute (no arbitrary shell).
            * Only declared `args` survive (unknown kwargs dropped).
            * permission="write" recipes require MIOS_OS_RECIPE_WRITE=1.

        :param name: Recipe key (e.g. "disk-usage", "list-drives",
            "show-network", "show-process", "service-status", "open-folder",
            "open-shell-folder", "reveal-in-folder", "copy-to-clipboard",
            "lock-screen", "toast", "reboot").
            Use `mios-os-recipe list` from a shell to enumerate.
        :param params: Dict of {arg: value} matching the recipe's
            declared `args` list. Unknown keys are dropped.
        :param os: Override OS template: "linux" | "windows". Empty
            = WSL-aware detection (Linux by default; explicit
            "windows" forces explorer.exe / powershell.exe path).
        :return: JSON {success, recipe, target_os, template,
            exit_code, stdout, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        if not name.strip():
            return json.dumps({"success": False, "stderr": "recipe name is required"})
        params = params or {}
        kv = " ".join(
            f"{shlex.quote(str(k))}={shlex.quote(str(v))}"
            for k, v in params.items()
        )
        os_flag = ""
        if os and os.strip().lower() in ("linux", "windows"):
            os_flag = f"--os {shlex.quote(os.strip().lower())} "
        cmd = f"mios-os-recipe --json {os_flag}{shlex.quote(name)} {kv}".strip()
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        raw = (result.get("stdout") or "").strip()
        try:
            return json.dumps(json.loads(raw))
        except (json.JSONDecodeError, ValueError):
            return json.dumps({
                "success": result.get("success", False),
                "recipe": name,
                "stderr": result.get("stderr", "")[:600] or f"non-JSON: {raw[:300]}",
            })

    async def system_status(self, __user__: Optional[dict] = None) -> str:
        """Return a structured snapshot of the live MiOS host: OS (Linux distro,
        WSL2 kernel, and Windows host OS version/build), CPU, GPU(s) + VRAM +
        driver, RAM, disk, failed/active service count, MiOS service health
        roll-up, and the full model list. ONE tool call, deterministic JSON,
        no fabrication.

        Use this when the operator asks "system status", "dashboard",
        "what's running", "what GPU do I have", "what Windows version am I
        running", "OS version", "how much disk left", "list models", or any
        hardware/OS/system-overview question. NEVER guess GPU or OS versions
        from memory -- always call this tool.

        :return: JSON string with {ts, uptime_s, os{distro, kernel, arch,
            is_wsl, windows_host}, cpu{}, gpu[], memory{}, disk[],
            services{failed[], active_count, mios{}}, models[]}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        result = await _broker_send_async("mios-system-status",
                              timeout=self.valves.INVENTORY_TIMEOUT_S,
                              capture=True)
        raw = result.get("stdout") or ""
        try:
            parsed = json.loads(raw)
            parsed["success"] = True
            return json.dumps(parsed)
        except (json.JSONDecodeError, ValueError):
            return json.dumps({
                "success": False,
                "stderr": result.get("stderr", "") or f"non-JSON from mios-system-status: {raw[:300]}",
            })

    async def open_app(
        self,
        name: str,
        position: PositionLiteral = "default",
        args: Optional[list[str]] = None,
        monitor: int = 0,
        __user__: Optional[dict] = None,
    ) -> str:
        """Open a desktop app on the operator's screen, optionally
        placing the window. Works for Windows apps (Steam/Epic/Xbox/
        protocol-handlers/.exe) and Linux GUI apps (any /usr/bin/<bin>
        via WSLg). Use this instead of `launch_app` when you ALSO
        want to control the window position; use `launch_app` when
        the operator only asked to launch (no placement).

        :param name: App name or substring (case-insensitive). Resolved
            through the canonical launch chain (Windows games inventory
            / start menu / MiOS shim / Linux PATH).
        :param position: Where to place the new window on the chosen
            monitor. 'as-is' = leave wherever the OS spawned it
            (no MoveWindow call). 'maximize' = full WorkingArea.
        :param args: Extra positional arguments (e.g. file path for
            `notepad`). Empty list / None = no extra args.
        :param monitor: 0-indexed monitor to target (0 = primary).
            Out-of-range values fall back to primary.
        :return: JSON {success, target, broker_output, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "MiOS verbs disabled by valve"})
        env_prefix = ""
        if position and position != "as-is":
            env_prefix = f"MIOS_LAUNCH_POSITION={shlex.quote(position)} "
        if args:
            extra = " ".join(shlex.quote(a) for a in args)
            cmd = f"{env_prefix}mios-windows launch {shlex.quote(name)} {extra}"
        else:
            cmd = f"{env_prefix}mios-launch {shlex.quote(name)}"
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        return json.dumps(_format_launch_result(result))

    async def focus_window(
        self,
        title: str,
        __user__: Optional[dict] = None,
    ) -> str:
        """Bring an existing window to the foreground by title pattern.
        Substring + case-insensitive match.

        :param title: Title pattern. First match wins.
        :return: JSON {success, hwnd, title, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        cmd = f"mios-window focus {shlex.quote(title)}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "output": (result.get("stdout") or "")[:500],
            "stderr": result.get("stderr", ""),
        })

    async def move_window(
        self,
        title: str,
        position: PositionLiteral,
        monitor: int = 0,
        __user__: Optional[dict] = None,
    ) -> str:
        """Move an existing window to a canonical position on the
        chosen monitor. Substring + case-insensitive title match.

        :param title: Title pattern of the window to move.
        :param position: Canonical position enum (center/left/right/
            top/bottom/top-left/top-right/bottom-left/bottom-right/
            maximize). 'as-is' is a noop for this verb.
        :param monitor: 0-indexed monitor (0 = primary).
        :return: JSON {success, hwnd, applied_position, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        if position == "as-is":
            return json.dumps({"success": True, "applied_position": "as-is",
                               "stderr": "noop"})
        cmd = f"mios-window {shlex.quote(position)} {shlex.quote(title)}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "applied_position": position,
            "output": (result.get("stdout") or "")[:500],
            "stderr": result.get("stderr", ""),
        })

    async def close_window(
        self,
        title: str,
        mode: CloseModeLiteral = "graceful",
        __user__: Optional[dict] = None,
    ) -> str:
        """Close a window by title pattern. Graceful (WM_CLOSE) lets
        the app save state; force (TerminateProcess) drops unsaved
        work and bypasses any save-prompt. NEVER use this on MiOS
        infrastructure (hermes-agent / mios-open-webui / mios-llm-light /
        mios-daemon / mios-launcher) -- those drop the conversation.
        Use `mios-restart <svc>` for graceful service restarts.

        :param title: Window title pattern. First match wins.
        :param mode: 'graceful' (WM_CLOSE; default) or 'force'
            (TerminateProcess; only when graceful failed).
        :return: JSON {success, mode, output, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        subcmd = "close" if mode == "graceful" else "kill"
        cmd = f"mios-window {subcmd} {shlex.quote(title)}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "mode": mode,
            "output": (result.get("stdout") or "")[:500],
            "stderr": result.get("stderr", ""),
        })

    async def list_windows(
        self,
        __user__: Optional[dict] = None,
    ) -> str:
        """Enumerate visible top-level windows on the operator's desktop,
        including each window's exact title, process ID (pid), process name,
        HWND handle, monitor, and bounds. Use this whenever asked which
        windows are open, their PIDs, or to verify/disambiguate windows.

        :return: JSON {success, count, windows: [{hwnd, title, pid,
            process, monitor, bounds, visible}], stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        result = await _broker_send_async("mios-pc-control window-list --json",
                              timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        raw = (result.get("stdout") or "").strip()
        try:
            parsed = json.loads(raw)
            if isinstance(parsed, dict) and isinstance(parsed.get("windows"), list):
                return json.dumps({
                    "success": bool(parsed.get("ok", result["success"])),
                    "count": parsed.get("count", len(parsed["windows"])),
                    "windows": parsed["windows"],
                    "stderr": result.get("stderr", ""),
                })
            return json.dumps({"success": True, "windows": parsed})
        except (json.JSONDecodeError, ValueError):
            return json.dumps({
                "success": result["success"],
                "output": raw[:2000],
                "stderr": result.get("stderr", ""),
            })

    async def screen_layout(
        self,
        __user__: Optional[dict] = None,
    ) -> str:
        """Report the operator's display / monitor layout including exact
        monitor resolution (width x height), working area, primary monitor,
        and DPI scale. Always call this when asked about monitor resolution
        or screen layout -- never guess.

        :return: JSON {success, monitors: [{index, width, height,
            primary, scale}], primary_index, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        result = await _broker_send_async("mios-pc-control screen-layout --json",
                              timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        raw = (result.get("stdout") or "").strip()
        try:
            parsed = json.loads(raw)
            return json.dumps({"success": True, **parsed})
        except (json.JSONDecodeError, ValueError):
            return json.dumps({
                "success": result["success"],
                "output": raw[:1000],
                "stderr": result.get("stderr", ""),
            })

    async def open_url(
        self,
        url: str,
        browser: Optional[str] = None,
        __user__: Optional[dict] = None,
    ) -> str:
        """Open a URL in the operator's MiOS-defined default browser
        (visible). NEVER use `browser_navigate` for operator-visible
        browsing -- that drives a headless CDP session the operator
        can't see.

        :param url: Absolute URL to open (http/https/file/etc).
        :param browser: Override the default browser name (e.g.
            'chromedev'). None = the SSOT default browser,
            mios.toml [aliases].browser (MiOS-Portal).
        :return: JSON {success, url, browser, stderr}.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        clean_url = (url or "").strip()
        scheme_norm = re.sub(r"[\x00-\x20]+", "", clean_url).lower()
        if not clean_url or scheme_norm.startswith(("javascript:", "vbscript:", "data:")):
            return json.dumps({
                "success": False,
                "url": clean_url,
                "stderr": "open_url refused empty or unsafe URL scheme (javascript:, vbscript:, data: are disallowed).",
            })
        cmd = f"mios-open-url {shlex.quote(clean_url)}"
        if browser:
            cmd += f" {shlex.quote(browser)}"
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        out = (result.get("stdout") or "").strip()
        receipt = _parse_launch_receipt(out)
        dispatched_unverified = (
            isinstance(receipt, dict)
            and receipt.get("summary") == "navigation-unverified"
            and receipt.get("launch_rc") == 0
        )
        payload: dict = {
            "success": bool(result["success"]) or dispatched_unverified,
            "url": url,
            "browser": browser or (receipt.get("target") if isinstance(receipt, dict) and receipt.get("target") else "(default)"),
            "stderr": result.get("stderr", ""),
        }
        if isinstance(receipt, dict):
            payload["summary"] = receipt.get("summary")
            payload["navigation_verified"] = bool(receipt.get("navigation_verified"))
            if dispatched_unverified:
                payload["dispatched"] = True
                payload["note"] = "URL was dispatched to the browser; tab navigation was not independently verified via CDP."
        return json.dumps(payload)

    async def service_status(self, name: str, __user__: Optional[dict] = None) -> str:
        """systemctl status snapshot for a Linux service. Read-only.
        Returns is-active + first 20 lines of status output.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        q = shlex.quote(name)
        cmd = (
            f"echo '=== is-active ==='; systemctl is-active {q}; "
            f"echo; echo '=== status ==='; "
            f"systemctl --no-pager status {q} | head -20"
        )
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "name": name,
            "output": (result.get("stdout") or "")[:4000],
            "stderr": result.get("stderr", ""),
        })

    async def service_restart(self, name: str, __user__: Optional[dict] = None) -> str:
        """systemctl restart <name>. WRITE verb -- visible side effect.
        Confirms via post-restart is-active line.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        q = shlex.quote(name)
        cmd = (
            f"systemctl restart {q} && "
            f"echo \"restarted; is-active=$(systemctl is-active {q})\""
        )
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "name": name,
            "output": (result.get("stdout") or "")[:1000],
            "stderr": result.get("stderr", ""),
        })

    async def process_list(
        self,
        filter: str = "",
        sort: str = "rss",
        limit: int = 20,
        __user__: Optional[dict] = None,
    ) -> str:
        """ps snapshot, sorted by rss (default) or cpu. Read-only.

        :param filter: case-insensitive substring on command name.
        :param sort: "rss" (memory, default) or "cpu".
        :param limit: max lines (default 20).
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        sort_arg = "--sort=-pcpu" if sort.lower() == "cpu" else "--sort=-rss"
        base = f"ps -eo pid,user,rss,pcpu,comm,args {sort_arg} --no-headers"
        if filter.strip():
            base += f" | grep -i -- {shlex.quote(filter.strip())}"
        cmd = f"{base} | head -{int(limit)}"
        result = await _broker_send_async(cmd, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        lines = [ln for ln in (result.get("stdout") or "").splitlines() if ln.strip()]
        return json.dumps({
            "success": result["success"],
            "lines": lines,
            "count": len(lines),
            "stderr": result.get("stderr", ""),
        })

    async def container_status(self, name: str = "", __user__: Optional[dict] = None) -> str:
        """podman ps -a snapshot. Read-only.

        :param name: optional case-insensitive substring filter on container name.
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        base = "podman ps -a --format '{{.Names}}\\t{{.Status}}\\t{{.Image}}'"
        if name.strip():
            base += f" | grep -i -- {shlex.quote(name.strip())}"
        result = await _broker_send_async(base, timeout=self.valves.SEARCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "output": (result.get("stdout") or "")[:4000],
            "stderr": result.get("stderr", ""),
        })

    async def container_restart(self, name: str, __user__: Optional[dict] = None) -> str:
        """podman restart <name>. WRITE verb.

        :param name: container name (exact or substring -- podman resolves).
        """
        if not self.valves.ENABLED:
            return json.dumps({"success": False, "stderr": "disabled"})
        q = shlex.quote(name)
        cmd = (
            f"podman restart {q} && "
            f"podman ps --filter name={q} --format '{{{{.Names}}}}\\t{{{{.Status}}}}'"
        )
        result = await _broker_send_async(cmd, timeout=self.valves.LAUNCH_TIMEOUT_S, capture=True)
        return json.dumps({
            "success": result["success"],
            "name": name,
            "output": (result.get("stdout") or "")[:1000],
            "stderr": result.get("stderr", ""),
        })
