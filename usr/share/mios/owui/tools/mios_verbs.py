# AI-hint: Typed Open WebUI tools for the MiOS verbs (open_app, searches, windows, services); every call runs on the host through agent-pipe /v1/dispatch for the signed-in person, never through a socket in the container.
# AI-doc: usr/share/doc/mios/manual/tools.md
"""
title: MiOS Verbs
author: MiOS
version: 2.0.0
description: |
  Native typed tools exposing the MiOS verbs (open_app, launch_app,
  everything_search, mios_apps, mios_find, windows, services ...) to the
  chat model, which invokes them directly as tool_calls.

  Every call goes to MiOS AI (agent-pipe) on the host, POST /v1/dispatch,
  at the same address Open WebUI already uses for chat
  (OPENAI_API_BASE_URL, [ports].agent_pipe). agent-pipe runs the verb
  from [verbs.*] in mios.toml with the dispatcher every MiOS AI entry
  point shares: the approval gate (an action that needs the person's OK
  waits for their "yes" in this chat), taint and permission checks, and
  the caller check of the kernel. Nothing here talks to the desktop
  itself: the container has no launcher socket and needs none.

  Each call names Open WebUI's signed-in person the way Open WebUI names
  them on its chat requests (X-OpenWebUI-User-* headers) and this chat
  (X-OpenWebUI-Chat-Id). A call without a signed-in person is not sent.

  Each tool returns structured JSON the model can reason over
  ({success, target, paths, output, stderr}); stderr says plainly what
  failed.

requirements:
  pydantic
"""

from __future__ import annotations

import asyncio
import datetime
import json
import os
import re
import socket
import urllib.error
import urllib.parse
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

# What a refused or held call reports besides its text; copied into every tool answer.
_GATE_KEYS = ("hitl_blocked", "hitl_pending", "action_ref", "quarantine_blocked", "pdp_blocked",
              "quota_blocked", "firewall_blocked", "tainted", "taint_reason", "mios_unavailable")


# Open WebUI holds a spec list for this tool that mios-owui-install-tools DERIVES from
# mios.toml [ai.tool_catalogue] and [owui.verbs_tool]; it appends the name -> verb map
# below to the installed copy. A listed name without its own method in Tools runs
# through agent-pipe /v1/dispatch like every method here.
_CATALOGUE_DISPATCH: dict = {}


def _agent_pipe_base() -> str:
    """agent-pipe's origin: explicit, else Open WebUI's own OpenAI connection."""
    explicit = os.environ.get("MIOS_AGENT_PIPE_URL", "").strip().rstrip("/")
    if explicit:
        return explicit
    base = os.environ.get("OPENAI_API_BASE_URL", "").strip().rstrip("/")
    return base[:-3] if base.endswith("/v1") else base


def _chat_of(metadata: Optional[dict], chat_id: Optional[str] = None) -> str:
    return str((metadata or {}).get("chat_id") or chat_id or "").strip()[:128]


def _person_headers(user: Optional[dict]) -> dict:
    """Open WebUI's signed-in person, named as Open WebUI names them on its chat requests
    to MiOS AI ([containers.mios-open-webui] ENABLE_FORWARD_USER_INFO_HEADERS). {} when
    nobody is signed in."""
    if not isinstance(user, dict) or not str(user.get("id") or "").strip():
        return {}
    headers = {"X-OpenWebUI-User-Id": str(user["id"]).strip()}
    name = str(user.get("name") or "").strip()
    if name:
        headers["X-OpenWebUI-User-Name"] = urllib.parse.quote(name, safe=" ")
    for key, header in (("email", "X-OpenWebUI-User-Email"), ("role", "X-OpenWebUI-User-Role")):
        value = str(user.get(key) or "").strip()
        if value and value.isascii():
            headers[header] = value
    return headers


def _failed(verb: str, why: str) -> dict:
    return {"success": False, "tool": verb, "output": "", "exit_code": -1, "stderr": why}


def _dispatch_verb(verb: str, args: dict, *, user: Optional[dict], chat: str, timeout: float) -> dict:
    """One verb through agent-pipe /v1/dispatch, for Open WebUI's signed-in person.
    Returns agent-pipe's envelope {success, output, stderr, exit_code, ...}. Never raises."""
    person = _person_headers(user)
    if not person:
        return _failed(verb, f"{verb} did not run: Open WebUI did not say who is signed in, and MiOS runs "
                             "no tool for nobody in particular. Sign in to Open WebUI and ask again.")
    base = _agent_pipe_base()
    if not base:
        return _failed(verb, f"{verb} did not run: MiOS AI's address is unknown in this container "
                             "(OPENAI_API_BASE_URL is not set).")
    body = {"tool": verb, "args": {k: v for k, v in (args or {}).items() if v is not None}}
    headers = {"Content-Type": "application/json", "Accept": "application/json", **person}
    if chat:
        body["conversation"] = f"openwebui:{chat}"
        headers["X-OpenWebUI-Chat-Id"] = chat
    key = os.environ.get("OPENAI_API_KEY", "").strip()
    if key:
        headers["Authorization"] = "Bearer " + key
    request = urllib.request.Request(base + "/v1/dispatch", data=json.dumps(body).encode("utf-8"),
                                     headers=headers, method="POST")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            text = response.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as error:
        try:
            raw = error.read().decode("utf-8", errors="replace")
        finally:
            error.close()
        try:
            said = json.loads(raw)
        except ValueError:
            said = None
        if isinstance(said, dict) and ("success" in said or "stderr" in said):
            return {**_failed(verb, ""), **said}
        why = (said.get("error") or said.get("detail")) if isinstance(said, dict) else raw.strip()
        return _failed(verb, f"MiOS AI refused {verb} (HTTP {error.code}): {str(why or error.reason)[:400]}")
    except (socket.timeout, TimeoutError):
        return _failed(verb, f"MiOS AI did not answer within {timeout:.0f} s for {verb}; it may still be "
                             "running, so check before asking for it again.")
    except urllib.error.URLError as error:
        return _failed(verb, f"{verb} did not run: MiOS AI at {base} could not be reached ({error.reason}).")
    except OSError as error:
        return _failed(verb, f"{verb} did not run: MiOS AI at {base} could not be reached ({error}).")
    try:
        reply = json.loads(text or "{}")
    except ValueError:
        return _failed(verb, f"MiOS AI's answer for {verb} was not JSON: {text[:200]}")
    if not isinstance(reply, dict):
        return _failed(verb, f"MiOS AI's answer for {verb} was not a JSON object.")
    reply.setdefault("success", False)
    reply["output"] = str(reply.get("output") or "")
    reply["stderr"] = str(reply.get("stderr") or reply.get("error") or "")
    if not reply["success"] and not reply["stderr"]:
        reply["stderr"] = f"{verb} failed (exit code {reply.get('exit_code', 'unknown')}) without saying why."
    return reply


def _gate(result: dict) -> dict:
    """The gate fields of a dispatch answer, for a tool's own JSON."""
    return {key: result[key] for key in _GATE_KEYS if key in result}


def _parse_launch_receipt(out: str) -> Optional[dict]:
    """Extract the structured JSON launch receipt from a verb's output, if present."""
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
    out = (result.get("output") or "").strip()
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
        "output": out[:600],
        "stderr": stderr,
        **_gate(result),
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
    """Parse a structured JSON object from a verb's output, tolerating stray log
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


def _paths(output: str) -> list:
    """File paths from a search verb's JSON envelope ({results:[{path}]}), else one per line."""
    parsed = _parse_json_stdout(output)
    if isinstance(parsed, dict) and isinstance(parsed.get("results"), list):
        return [str(r.get("path")) for r in parsed["results"] if isinstance(r, dict) and r.get("path")]
    return [line for line in (output or "").splitlines() if line.strip()]


class Tools:
    class Valves(BaseModel):
        ENABLED: bool = Field(
            default=True,
            description="Master on/off for all MiOS verbs.",
        )
        DISPATCH_TIMEOUT_S: float = Field(
            default=120.0,
            description="How long a call waits for MiOS AI (agent-pipe /v1/dispatch). agent-pipe "
                        "bounds each verb itself ([ai.tool_catalogue] time limits).",
        )

    def __init__(self) -> None:
        self.valves = self.Valves()

    def _off(self) -> str:
        return json.dumps({"success": False, "stderr": "MiOS verbs are turned off in this tool's valves"})

    async def _run(self, verb: str, args: dict, user: Optional[dict], metadata: Optional[dict],
                   chat_id: Optional[str] = None) -> dict:
        """Run one verb on the host through agent-pipe, off Open WebUI's event loop."""
        return await asyncio.to_thread(_dispatch_verb, verb, args, user=user,
                                       chat=_chat_of(metadata, chat_id),
                                       timeout=self.valves.DISPATCH_TIMEOUT_S)

    def __getattr__(self, name: str):
        """A derived catalogue name without its own method: dispatch it through
        agent-pipe under this chat's conversation key, so an approval-gated call
        is released by the person's "yes" in the same chat."""
        entry = _CATALOGUE_DISPATCH.get(name) if not name.startswith("_") else None
        if not isinstance(entry, dict) or not entry.get("verb"):
            raise AttributeError(name)
        verb = str(entry["verb"])

        async def _call(__user__: Optional[dict] = None, __metadata__: Optional[dict] = None,
                        __chat_id__: Optional[str] = None, **kwargs) -> str:
            if not self.valves.ENABLED:
                return self._off()
            args = {k: v for k, v in kwargs.items() if not k.startswith("__") and v is not None}
            return json.dumps(await self._run(verb, args, __user__, __metadata__, __chat_id__))

        _call.__name__ = name
        _call.__doc__ = str(entry.get("doc") or name)
        return _call

    async def launch_app(self, name: str, __user__: Optional[dict] = None,
                         __metadata__: Optional[dict] = None) -> str:
        """Launch an installed app (SIDE-EFFECT WRITE action -- actually starts
        the application). NEVER call this just to check whether an app is
        installed; use read-only `mios_apps` or `mios_find` for that.

        :param name: Only the app's own name (or a full path, or a scheme://
            URI), exactly as the person said it or as `mios_find` reports it.
            Words of the request that say where, when or how to open it are
            not part of the name.
        :return: JSON {success, target, output, stderr}. success=true means the
            launch was dispatched; the app may take seconds to show its window.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("open_app", {"name": name}, __user__, __metadata__)
        return json.dumps(_format_launch_result(result))

    async def everything_search(
        self,
        query: str,
        limit: int = 10,
        ext: str = "",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Search the Windows NTFS index via Voidtools Everything CLI.
        Sub-100ms typical; covers EVERY mounted NTFS drive. ALWAYS prefer
        this over recursive `find` / `dir /s` / `Get-ChildItem -Recurse`
        when looking for any file or installation on the host.

        :param query: Everything query string. Supports substring,
            wildcards ("BeamNG*.exe"), path filters ("path:steamapps"),
            size ("size:>1gb"), modify-date ("dm:today"), etc.
        :param limit: Max results to return (default 10).
        :param ext: Optional comma-separated extension filter
            (e.g. "exe,lnk"). Empty = no filter.
        :return: JSON string with {success, paths[], count, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        args = {"query": query, "limit": int(limit)}
        if ext.strip():
            args["ext"] = ext.strip()
        result = await self._run("everything_search", args, __user__, __metadata__)
        paths = _paths(result["output"])
        return json.dumps({"success": bool(result["success"]) and bool(paths), "paths": paths,
                           "count": len(paths), "stderr": result["stderr"], **_gate(result)})

    async def fs_search(
        self,
        query: str,
        limit: int = 20,
        ext: str = "",
        path: str = "",
        type: str = "",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Search the Linux filesystem of this MiOS host. Backend prefers
        plocate (sub-100ms) -> locate -> find (POSIX fallback).

        :param query: substring (case-insensitive) on basename or full path.
        :param limit: max results (default 20).
        :param ext: comma-separated extension filter (e.g. "py,toml").
        :param path: optional subtree to restrict the search to.
        :param type: "f" files only, "d" directories only; empty = both.
        :return: JSON string with {success, paths[], count, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        args = {"query": query, "limit": int(limit)}
        for key, value in (("ext", ext), ("path", path), ("type", type)):
            if value.strip():
                args[key] = value.strip()
        result = await self._run("fs_search", args, __user__, __metadata__)
        paths = _paths(result["output"])
        return json.dumps({"success": bool(result["success"]) and bool(paths), "paths": paths,
                           "count": len(paths), "stderr": result["stderr"], **_gate(result)})

    async def web_search(
        self,
        query: str,
        limit: int = 5,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Search the WEB via the local, self-hosted SearXNG metasearch.

        USE THIS for ANYTHING from the internet or the current world:
        weather, news, current events, event dates/times/locations,
        prices, products, people, places, scores, facts, general
        knowledge -- any question whose answer is not a file on this
        machine. Returns real fetched results so the model can cite the
        source. NEVER invent a live fact (weather, an event schedule, a
        price) when this tool can fetch it.

        This is NOT file search -- everything_search / fs_search /
        directory_lookup find FILES on disk.

        :param query: the natural-language search query. For "latest",
            "newest", or "recent" topics, always use the live current year.
        :param limit: max results to return (default 5).
        :return: JSON {success, query, count, answers[], infoboxes[],
            results:[{title,url,content}]}. success=false with `stderr`
            when the web / SearXNG is unreachable -- then say you could not
            reach the web; do NOT fabricate.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("web_search", {"query": query, "limit": int(limit)}, __user__, __metadata__)
        out = result["output"].strip()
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
            return json.dumps({**parsed, **_gate(result)})
        return json.dumps({"success": False, "raw": out[:2000],
                           "stderr": result["stderr"] or "web search returned no readable results",
                           **_gate(result)})

    async def fetch_page(
        self,
        url: str,
        max_chars: int = 4000,
        stealth: bool = False,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Fetch and extract the readable content of ONE web page URL (fast
        text extraction, escalating to markdown renderers for JS-rendered
        or listing pages, and last to Camoufox, a stealth Firefox).

        USE THIS right after `web_search` whenever a search snippet is
        truncated, refers to a list/article/release notes without showing the
        actual items or details, or when you need to verify exact facts,
        versions, release dates, or specs directly from the source page.

        :param url: Concrete http:// or https:// URL to fetch and read.
        :param max_chars: Maximum characters of extracted text/markdown to
            return (default 4000, capped at 12000).
        :param stealth: True fetches through Camoufox at once (slow). Use it
            when the page answered before with a bot check or nothing.
        :return: JSON {success, url, title, published_date, engine, content,
            current_date, grounding_rule, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        clean_url = (url or "").strip()
        if not clean_url.lower().startswith(("http://", "https://")):
            return json.dumps({
                "success": False,
                "url": clean_url,
                "stderr": "fetch_page requires an absolute http:// or https:// URL (call web_search first to find URLs).",
            })
        cap = max(500, min(12000, int(max_chars or 4000)))
        title = ""
        published_date = ""
        content = ""
        engine = ""
        tried: list[str] = []
        tier_errors: list[str] = []
        gate: dict = {}
        # The [verbs.fetch_page] formats, lightest first: plain text, then the markdown of a
        # listing page, then a rendered article (the order the MiOS AI chat escalates in), and
        # last the same article through Camoufox, for a page that refuses the others.
        for fmt in (("stealth-md",) if stealth else ("text", "index-md", "article-md", "stealth-md")):
            if len(content) >= 250:
                break
            tried.append(fmt)
            result = await self._run("fetch_page", {"url": clean_url, "format": fmt}, __user__, __metadata__)
            gate = _gate(result) or gate
            out = result["output"].strip()
            parsed = _parse_json_stdout(out)
            if isinstance(parsed, dict):
                title = str(parsed.get("title") or title).strip()
                published_date = published_date or str(
                    parsed.get("published_date") or parsed.get("modified_date") or "").strip()
                if parsed.get("success") is False or parsed.get("ok") is False:
                    tier_errors.append(f"{fmt}: {str(parsed.get('error') or result['stderr'] or 'failed')[:160]}")
                    continue
                text = str(parsed.get("article_text") or parsed.get("content")
                           or parsed.get("markdown") or "").strip()
                found_engine = str(parsed.get("engine") or "")
            elif result["success"] and out and not out.startswith("{"):
                text, found_engine = out, ""
            else:
                tier_errors.append(f"{fmt}: {(result['stderr'] or 'no readable content')[:160]}")
                continue
            cand = _clean_page_text(text)
            if cand and _is_bot_interstitial(cand):
                tier_errors.append(f"{fmt}: blocked by a site verification page")
            elif len(cand) > len(content):
                content, engine = cand, found_engine or fmt
        if not content:
            err_msg = "; ".join(tier_errors) or "Page returned no extractable content."
            return json.dumps({
                "success": False,
                "url": clean_url,
                "engine": tried[-1] if tried else "",
                "tried_engines": tried,
                "stderr": (
                    f"{err_msg[:360]} Try a different URL from web_search results instead of retrying this URL."
                )[:460],
                **gate,
            })
        today = datetime.date.today()
        return json.dumps({
            "success": True,
            "url": clean_url,
            "title": title,
            "published_date": published_date,
            "engine": engine,
            "tried_engines": tried,
            "chars": len(content[:cap]),
            "content": content[:cap],
            "current_date": today.isoformat(),
            "grounding_rule": (
                f"Today is {today.isoformat()} (current year {today.year}). "
                f"Summarize ONLY facts, models, titles, dates, and versions actually present in content above, "
                f"and cite [{title or clean_url}]({clean_url}). "
                "Do NOT invent or pad details from pre-2025 training memory."
            ),
            **gate,
        })

    async def mios_apps(
        self,
        filter: str = "",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Inventory installed apps across all sources (Steam, Epic,
        Xbox/Microsoft Store, flatpak, RPM with .desktop, Windows
        shortcuts, MiOS shims, CLIs). Cached 5 minutes.

        :param filter: Case-insensitive substring filter on app names.
            Supports comma-separated names (e.g. "app1,app2") to check
            several specific apps in ONE small response. Pass ONLY the
            app name(s) you are checking for.
        :return: JSON string with {success, output, stderr} where
            output is the matching inventory.
        """
        if not self.valves.ENABLED:
            return self._off()
        raw_filter = (filter or "").strip()
        terms = [t.strip().lower() for t in raw_filter.replace("|", ",").split(",") if t.strip()]
        args = {"filter": terms[0]} if len(terms) == 1 else {}
        result = await self._run("mios_apps", args, __user__, __metadata__)
        out = result["output"]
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
            "stderr": result["stderr"],
            **_gate(result),
        }
        if truncated:
            payload["truncated"] = True
            payload["total_chars"] = len(out)
            payload["hint"] = "Output truncated. Pass filter='term1,term2' to check specific apps."
        return json.dumps(payload)

    async def mios_find(self, name: str, __user__: Optional[dict] = None,
                        __metadata__: Optional[dict] = None) -> str:
        """Look up ONE app's launch info across all MiOS-known sources
        (~60ms). Returns the launch command + source category if found.

        :param name: The app's name or a part of it.
        :return: JSON string with {success, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("mios_find", {"name": name}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "output": result["output"][:4000],
                           "stderr": result["stderr"], **_gate(result)})

    async def knowledge_search(
        self,
        query: str,
        collection: str = "",
        top_k: int = 5,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Search OWUI's RAG knowledge collections for chunks relevant to
        `query`. Use this when the person refers to prior conversations, the
        MiOS documentation, project notes, or any context that lives in a
        knowledge collection. Hits come back with {score, source, snippet}
        so the reply can cite the source.

        :param query: The natural-language query string.
        :param collection: Collection name OR id to scope the search.
            Empty = search all known collections.
        :param top_k: Number of chunks to return (1-20, default 5).
        :return: JSON string with {ok, query, collection, collection_id,
            hits:[{score, source, snippet}, ...]}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not query.strip():
            return json.dumps({"success": False, "stderr": "query is required"})
        args = {"query": query, "top_k": max(1, min(20, int(top_k)))}
        if collection.strip():
            args["collection"] = collection.strip()
        result = await self._run("knowledge_search", args, __user__, __metadata__)
        return result["output"].strip() or json.dumps({"success": False, "stderr": result["stderr"][:400],
                                                       **_gate(result)})

    async def directory_lookup(
        self,
        query: str,
        root: str = "",
        ext: str = "",
        kind: str = "",
        limit: int = 20,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Query the cached filesystem map mios-daemon maintains in
        Postgres + pgvector (sub-100ms). The map carries one-line summaries
        for text-shaped files so you can rank relevance before opening each
        hit. Use this FIRST when asked about a file or directory anywhere in
        the system; fall back to mios_find or everything_search only when
        this returns no hits.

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
            return self._off()
        if not query.strip():
            return json.dumps({"success": False, "stderr": "query is required"})
        args = {"query": query, "limit": int(limit)}
        for key, value in (("root", root), ("ext", ext), ("kind", kind)):
            if value.strip():
                args[key] = value.strip()
        result = await self._run("directory_lookup", args, __user__, __metadata__)
        return result["output"].strip() or json.dumps({"success": False, "stderr": result["stderr"][:400],
                                                       **_gate(result)})

    async def os_recipe(
        self,
        name: str,
        params: Optional[dict] = None,
        os: str = "",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Run a NAMED, allow-listed OS recipe declared in mios.toml
        [recipes.*]. Picks the OS-appropriate template (linux / windows) and
        shell-escapes every param. Only declared recipes and declared args
        run.

        :param name: Recipe key (e.g. "disk-usage", "list-drives",
            "show-network", "show-process", "service-status", "open-folder",
            "open-shell-folder", "reveal-in-folder", "copy-to-clipboard",
            "lock-screen", "toast", "reboot").
        :param params: Dict of {arg: value} matching the recipe's
            declared `args` list. Unknown keys are dropped.
        :param os: Override OS template: "linux" | "windows". Empty
            = detected.
        :return: JSON {success, recipe, target_os, template,
            exit_code, stdout, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not name.strip():
            return json.dumps({"success": False, "stderr": "recipe name is required"})
        args: dict = {"name": name.strip(), "params": dict(params or {})}
        if os and os.strip().lower() in ("linux", "windows"):
            args["os"] = os.strip().lower()
        result = await self._run("os_recipe", args, __user__, __metadata__)
        parsed = _parse_json_stdout(result["output"])
        if isinstance(parsed, dict):
            return json.dumps({**parsed, **_gate(result)})
        return json.dumps({"success": result["success"], "recipe": name, "output": result["output"][:2000],
                           "stderr": result["stderr"][:600], **_gate(result)})

    async def system_status(self, __user__: Optional[dict] = None,
                            __metadata__: Optional[dict] = None) -> str:
        """Return a structured snapshot of the live MiOS host: OS (Linux distro,
        WSL2 kernel, and Windows host OS version/build), CPU, GPU(s) + VRAM +
        driver, RAM, disk, failed/active service count, MiOS service health
        roll-up, and the full model list. ONE tool call, deterministic JSON.

        Use this for every question about the hardware, the OS or the state
        of this machine. NEVER guess GPU or OS versions
        from memory -- always call this tool.

        :return: JSON string with {ts, uptime_s, os{distro, kernel, arch,
            is_wsl, windows_host}, cpu{}, gpu[], memory{}, disk[],
            services{failed[], active_count, mios{}}, models[]}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("system_status", {}, __user__, __metadata__)
        parsed = _parse_json_stdout(result["output"])
        if isinstance(parsed, dict) and result["success"]:
            return json.dumps({**parsed, "success": True})
        return json.dumps({"success": False, "output": result["output"][:3000],
                           "stderr": result["stderr"] or "mios-system-status did not return JSON",
                           **_gate(result)})

    async def open_app(
        self,
        name: str,
        position: PositionLiteral = "default",
        args: Optional[list[str]] = None,
        monitor: int = 0,
        session: str = "",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Open an installed app on a desktop, optionally placing its window.

        :param name: Only the app's own name (or a full path, or a scheme://
            URI), exactly as the person said it or as `mios_find` reports it.
            Words of the request that say where, when or how to open it are
            not part of the name: they go into position, monitor and session.
        :param position: Where to place the new window. 'as-is' = leave it
            where it opened. 'maximize' = full working area.
        :param args: Extra arguments for the app (e.g. a file path). Empty =
            none.
        :param monitor: 0-indexed monitor to target (0 = primary).
        :param session: Which desktop: a ready execution target ID or live
            session ID from the window/session inventory. Empty = the
            operator's own desktop on this machine, whoever asks.
        :return: JSON {success, target, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        verb_args: dict = {"name": name, "position": position or "default", "monitor": int(monitor or 0)}
        if args:
            verb_args["args"] = [str(a) for a in args]
        if (session or "").strip():
            verb_args["session"] = session.strip()
        result = await self._run("open_app", verb_args, __user__, __metadata__)
        return json.dumps(_format_launch_result(result))

    async def focus_window(
        self,
        title: str,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Bring an existing window to the foreground by title pattern.
        Substring + case-insensitive match.

        :param title: Title pattern. First match wins.
        :return: JSON {success, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("focus_window", {"title": title}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "output": result["output"][:500],
                           "stderr": result["stderr"], **_gate(result)})

    async def move_window(
        self,
        title: str,
        position: PositionLiteral,
        monitor: int = 0,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Move an existing window to a canonical position on the chosen
        monitor. Substring + case-insensitive title match.

        :param title: Title pattern of the window to move.
        :param position: center/left/right/top/bottom/top-left/top-right/
            bottom-left/bottom-right/maximize. 'as-is' leaves it.
        :param monitor: 0-indexed monitor (0 = primary).
        :return: JSON {success, applied_position, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if position == "as-is":
            return json.dumps({"success": True, "applied_position": "as-is", "stderr": "noop"})
        result = await self._run("move_window", {"title": title, "position": position, "monitor": int(monitor or 0)},
                                 __user__, __metadata__)
        return json.dumps({"success": result["success"], "applied_position": position,
                           "output": result["output"][:500], "stderr": result["stderr"], **_gate(result)})

    async def close_window(
        self,
        title: str,
        mode: CloseModeLiteral = "graceful",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Close a window by title pattern. NEVER use this on MiOS
        infrastructure (hermes-agent / mios-open-webui / mios-llm-light /
        mios-daemon / mios-launcher) -- those drop the conversation.

        :param title: Window title pattern. First match wins.
        :param mode: 'graceful' (default) asks the app to close, so it can
            save. 'force' kills the window's process at once: unsaved work is
            lost. Use it only when graceful did not close the window. Force
            ends a process only when the title fits that one process and every
            window it shows; else it refuses and names them.
        :return: JSON {success, mode, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("close_window", {"title": title, "mode": mode}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "mode": mode, "output": result["output"][:500],
                           "stderr": result["stderr"], **_gate(result)})

    async def list_windows(
        self,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Enumerate visible top-level windows on the desktop, including each
        window's exact title, process ID (pid), process name, HWND handle,
        monitor, and bounds. Use this whenever asked which windows are open,
        their PIDs, or to verify/disambiguate windows.

        :return: JSON {success, count, windows: [{hwnd, title, pid,
            process, monitor, bounds, visible}], stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("list_windows", {}, __user__, __metadata__)
        raw = result["output"].strip()
        parsed = _parse_json_stdout(raw)
        if isinstance(parsed, dict) and isinstance(parsed.get("windows"), list):
            return json.dumps({
                "success": bool(parsed.get("ok", result["success"])),
                "count": parsed.get("count", len(parsed["windows"])),
                "windows": parsed["windows"],
                "stderr": result["stderr"],
                **_gate(result),
            })
        return json.dumps({"success": result["success"], "output": raw[:2000],
                           "stderr": result["stderr"], **_gate(result)})

    async def screen_layout(
        self,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Report the display / monitor layout including exact monitor
        resolution (width x height), working area, primary monitor, and DPI
        scale. Always call this when asked about monitor resolution or screen
        layout -- never guess.

        :return: JSON {success, monitors: [{index, width, height,
            primary, scale}], primary_index, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("screen_layout", {}, __user__, __metadata__)
        raw = result["output"].strip()
        parsed = _parse_json_stdout(raw)
        if isinstance(parsed, dict) and result["success"]:
            return json.dumps({"success": True, **parsed})
        return json.dumps({"success": False, "output": raw[:1000],
                           "stderr": result["stderr"] or "screen layout did not return JSON", **_gate(result)})

    async def open_url(
        self,
        url: str,
        browser: Optional[str] = None,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Open a URL in the MiOS default browser, visibly on the desktop.
        NEVER use `browser_navigate` for browsing the person should see --
        that drives a headless session nobody sees.

        :param url: Absolute URL to open (http/https/file/etc).
        :param browser: Override the default browser name. None = the SSOT
            default browser, mios.toml [aliases].browser.
        :return: JSON {success, url, browser, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        clean_url = (url or "").strip()
        scheme_norm = re.sub(r"[\x00-\x20]+", "", clean_url).lower()
        if not clean_url or scheme_norm.startswith(("javascript:", "vbscript:", "data:")):
            return json.dumps({
                "success": False,
                "url": clean_url,
                "stderr": "open_url refused empty or unsafe URL scheme (javascript:, vbscript:, data: are disallowed).",
            })
        args = {"url": clean_url}
        if browser:
            args["browser"] = browser
        result = await self._run("open_url", args, __user__, __metadata__)
        receipt = _parse_launch_receipt(result["output"].strip())
        dispatched_unverified = (
            isinstance(receipt, dict)
            and receipt.get("summary") == "navigation-unverified"
            and receipt.get("launch_rc") == 0
        )
        payload: dict = {
            "success": bool(result["success"]) or dispatched_unverified,
            "url": url,
            "browser": browser or (receipt.get("target") if isinstance(receipt, dict) and receipt.get("target") else "(default)"),
            "stderr": result["stderr"],
            **_gate(result),
        }
        if isinstance(receipt, dict):
            payload["summary"] = receipt.get("summary")
            payload["navigation_verified"] = bool(receipt.get("navigation_verified"))
            if dispatched_unverified:
                payload["dispatched"] = True
                payload["note"] = "URL was dispatched to the browser; tab navigation was not independently verified."
        return json.dumps(payload)

    async def service_status(self, name: str, __user__: Optional[dict] = None,
                             __metadata__: Optional[dict] = None) -> str:
        """Status of a Linux service (read-only): whether it is active and its
        recent state.

        :param name: The unit name, e.g. "mios-agent-pipe.service".
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("service_status", {"name": name}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "name": name, "output": result["output"][:4000],
                           "stderr": result["stderr"], **_gate(result)})

    async def service_restart(self, name: str, __user__: Optional[dict] = None,
                              __metadata__: Optional[dict] = None) -> str:
        """Restart a service. WRITE verb -- visible side effect.

        :param name: The unit name, e.g. "mios-agent-pipe.service".
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("service_restart", {"name": name}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "name": name, "output": result["output"][:1000],
                           "stderr": result["stderr"], **_gate(result)})

    async def process_list(
        self,
        filter: str = "",
        sort: str = "rss",
        limit: int = 20,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Process snapshot, sorted by memory (default) or cpu. Read-only.

        :param filter: case-insensitive substring on command name.
        :param sort: "rss" (memory, default), "cpu" or "pid".
        :param limit: max lines (default 20).
        """
        if not self.valves.ENABLED:
            return self._off()
        args = {"sort": sort or "rss", "limit": int(limit)}
        if filter.strip():
            args["filter"] = filter.strip()
        result = await self._run("process_list", args, __user__, __metadata__)
        lines = [ln for ln in result["output"].splitlines() if ln.strip()]
        return json.dumps({"success": result["success"], "lines": lines, "count": len(lines),
                           "stderr": result["stderr"], **_gate(result)})

    async def container_status(self, name: str = "", __user__: Optional[dict] = None,
                               __metadata__: Optional[dict] = None) -> str:
        """Container snapshot (podman ps -a). Read-only.

        :param name: optional case-insensitive substring filter on container name.
        """
        if not self.valves.ENABLED:
            return self._off()
        args = {"name": name.strip()} if name.strip() else {}
        result = await self._run("container_status", args, __user__, __metadata__)
        return json.dumps({"success": result["success"], "output": result["output"][:4000],
                           "stderr": result["stderr"], **_gate(result)})

    async def container_restart(self, name: str, __user__: Optional[dict] = None,
                                __metadata__: Optional[dict] = None) -> str:
        """Restart a container. WRITE verb.

        :param name: container name.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("container_restart", {"name": name}, __user__, __metadata__)
        return json.dumps({"success": result["success"], "name": name, "output": result["output"][:1000],
                           "stderr": result["stderr"], **_gate(result)})
