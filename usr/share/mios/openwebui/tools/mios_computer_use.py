# AI-hint: Open WebUI tools for desktop interaction (screenshot, AT-SPI grounding, input) and document generation; every call runs on the host through agent-pipe /v1/dispatch for the signed-in person, never through a socket in the container.
# AI-doc: usr/share/doc/mios/manual/tools.md
"""
title: MiOS Computer Use
author: MiOS
version: 1.0.0
description: |
  ONE Open WebUI Native tool surfacing the MiOS computer-use capability
  as typed tool_calls: the desktop control + vision grounding verbs
  (mios-computer-use) PLUS offline document generation (mios-docgen ->
  Pandoc + LibreOffice).
    * Perceive : cu_screenshot  (one-shot capture)
    * Ground   : cu_ground / cu_atspi_query  (AT-SPI first, vision fallback)
    * Act      : cu_click / cu_type / cu_key / cu_key_combo / cu_window_list
    * Produce  : docgen_build / docgen_convert  (author/convert artifacts)

  Every call goes to MiOS AI (agent-pipe) on the host, POST /v1/dispatch,
  at the address Open WebUI already uses for chat (OPENAI_API_BASE_URL,
  [ports].agent_pipe), exactly like the sibling mios_verbs tool. agent-pipe
  runs the [verbs.cu_*] / [verbs.docgen_*] entry of mios.toml in the
  operator's desktop session (whoever asks), with the approval gate ([computer_use]
  require_approval: injected input waits for the person's "yes" in this
  chat), taint, permission and caller checks every MiOS AI entry point
  shares. Each call names Open WebUI's signed-in person; a call without one
  is not sent. The container has no launcher socket and needs none.

  GATING + SAFETY (default-off for input):
    * Master valve ENABLED (default True) toggles the whole tool.
    * WRITE_ACTIONS_ENABLED (default FALSE) gates the side-effecting input
      verbs (click/type/key/key_combo) in this tool, before agent-pipe's own
      gates. Read-class verbs (screenshot, ground, atspi_query, window_list,
      docgen) work with writes off.
  Every method returns structured JSON whose stderr says plainly what failed.

requirements:
  pydantic
"""

from __future__ import annotations

import asyncio
import json
import os
import socket
import urllib.error
import urllib.parse
import urllib.request
from typing import Literal, Optional

from pydantic import BaseModel, Field

ButtonLiteral = Literal["left", "right", "middle"]
BuildFromLiteral = Literal["markdown", "plain", "html", "csv"]


# Each Open WebUI tool is one self-contained file, so this client is the same as
# mios_verbs' (usr/share/mios/owui/tools/mios_verbs.py); keep the two alike.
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
    to MiOS AI. {} when nobody is signed in."""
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


_GATE_KEYS = ("hitl_blocked", "hitl_pending", "action_ref", "quarantine_blocked", "pdp_blocked",
              "quota_blocked", "firewall_blocked", "tainted", "taint_reason", "mios_unavailable")


def _passthru_json(result: dict, **fallback) -> str:
    """A verb whose program already prints JSON -> surface it verbatim; else wrap
    the dispatch envelope so the model still gets structured data."""
    raw = (result.get("output") or "").strip()
    gate = {key: result[key] for key in _GATE_KEYS if key in result}
    try:
        parsed = json.loads(raw)
    except (json.JSONDecodeError, ValueError):
        parsed = None
    if isinstance(parsed, dict):
        if not result.get("success") and result.get("stderr"):
            parsed.setdefault("stderr", result["stderr"][:600])
        return json.dumps({**parsed, **gate})
    if parsed is not None and result.get("success"):
        return json.dumps(parsed)
    return json.dumps({
        "success": bool(result.get("success")),
        "output": raw[:600],
        "stderr": (result.get("stderr") or "")[:600] or f"not JSON: {raw[:300]}",
        **fallback,
        **gate,
    })


class Tools:
    class Valves(BaseModel):
        ENABLED: bool = Field(
            default=True,
            description="Master on/off for all MiOS computer-use verbs.",
        )
        WRITE_ACTIONS_ENABLED: bool = Field(
            default=False,
            description="Gate the side-effecting input verbs (click/type/key/"
                        "key_combo). OFF by default -- read-class verbs "
                        "(screenshot/ground/atspi_query/window_list/docgen) "
                        "stay usable. Turn ON to let the agent drive the "
                        "desktop input (MiOS AI still asks for approval).",
        )
        ACTION_TIMEOUT_S: float = Field(
            default=60.0,
            description="How long a screenshot / ground / input call waits for MiOS AI.",
        )
        DOCGEN_TIMEOUT_S: float = Field(
            default=150.0,
            description="How long mios-docgen waits for MiOS AI (LibreOffice cold "
                        "start + conversion can take ~30-60s).",
        )

    def __init__(self) -> None:
        self.valves = self.Valves()

    def _off(self) -> str:
        return json.dumps({"success": False, "stderr": "MiOS computer-use is turned off in this tool's valves"})

    def _writes_off(self, verb: str) -> str:
        return json.dumps({
            "success": False,
            "stderr": f"{verb} did not run: it is a WRITE action and this tool's valve "
                      "WRITE_ACTIONS_ENABLED is off.",
        })

    async def _run(self, verb: str, args: dict, user: Optional[dict], metadata: Optional[dict],
                   timeout: float) -> dict:
        """Run one verb on the host through agent-pipe, off Open WebUI's event loop."""
        return await asyncio.to_thread(_dispatch_verb, verb, args, user=user,
                                       chat=_chat_of(metadata), timeout=timeout)

    async def cu_screenshot(self, path: str, __user__: Optional[dict] = None,
                            __metadata__: Optional[dict] = None) -> str:
        """Capture the desktop to a PNG (one-shot, read-only).

        :param path: Output PNG path (e.g. /tmp/screen.png). Feed this to
            cu_ground to locate a UI element before clicking.
        :return: JSON {success, path, output, stderr}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("cu_screenshot", {"path": path}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return json.dumps({
            "success": bool(result["success"]),
            "path": path,
            "output": result["output"][:600],
            "stderr": result["stderr"],
            **{key: result[key] for key in _GATE_KEYS if key in result},
        })

    async def cu_ground(self, query: str, __user__: Optional[dict] = None,
                        __metadata__: Optional[dict] = None) -> str:
        """Locate a UI element by natural-language description -> click
        coordinates. Read-only. AT-SPI accessibility tree FIRST, a local
        vision model only as fallback. Returns {x, y, confidence}; pass x/y
        to cu_click.

        :param query: Description of the target (e.g. "the OK button",
            "the search field", "Save toolbar icon").
        :return: JSON {x, y, confidence, reasoning, source}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("cu_ground", {"query": query}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result, query=query)

    async def cu_atspi_query(self, query: str, __user__: Optional[dict] = None,
                             __metadata__: Optional[dict] = None) -> str:
        """Semantic accessibility-tree lookup (role/name match) -> screen
        coordinates, NO pixels/vision. Read-only. Faster + more reliable than
        cu_ground for standard widgets (buttons, menus, fields).

        :param query: Element role or name substring (e.g. "Cancel", "menu",
            "text").
        :return: JSON {query, matches:[{name, role, x, y, w, h}]}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("cu_atspi_query", {"query": query}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result, query=query)

    async def cu_window_list(self, __user__: Optional[dict] = None,
                             __metadata__: Optional[dict] = None) -> str:
        """List top-level windows on the desktop (read-only). Use to
        disambiguate / verify a window is presented before acting.

        :return: JSON {windows:[{id, pid, x, y, w, h, title}]}.
        """
        if not self.valves.ENABLED:
            return self._off()
        result = await self._run("cu_window_list", {}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result)

    async def cu_click(
        self,
        x: int,
        y: int,
        button: ButtonLiteral = "left",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Click at pixel (x,y) on the desktop. WRITE action -- gated.
        Usually preceded by cu_ground / cu_atspi_query to find the coords.

        :param x: X pixel offset from top-left.
        :param y: Y pixel offset from top-left.
        :param button: left (default) | right | middle.
        :return: JSON {ok, action, backend} or {success:false,...}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not self.valves.WRITE_ACTIONS_ENABLED:
            return self._writes_off("cu_click")
        result = await self._run("cu_click", {"x": int(x), "y": int(y), "button": button},
                                 __user__, __metadata__, self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result, x=x, y=y, button=button)

    async def cu_type(self, text: str, __user__: Optional[dict] = None,
                      __metadata__: Optional[dict] = None) -> str:
        """Type literal text into the focused surface. WRITE action -- gated.
        For editing FILES prefer the text-editor verbs; this is for live UI.

        :param text: The literal text to type.
        :return: JSON {ok, action, backend} or {success:false,...}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not self.valves.WRITE_ACTIONS_ENABLED:
            return self._writes_off("cu_type")
        result = await self._run("cu_type", {"text": text}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result)

    async def cu_key(self, key: str, __user__: Optional[dict] = None,
                     __metadata__: Optional[dict] = None) -> str:
        """Press a single key (Enter, Tab, Escape, F5, Up, ...). WRITE -- gated.

        :param key: Key name (Enter | Tab | Escape | Up | Down | F1..F12 | a char).
        :return: JSON {ok, action, backend} or {success:false,...}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not self.valves.WRITE_ACTIONS_ENABLED:
            return self._writes_off("cu_key")
        result = await self._run("cu_key", {"key": key}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result, key=key)

    async def cu_key_combo(self, combo: str, __user__: Optional[dict] = None,
                           __metadata__: Optional[dict] = None) -> str:
        """Press a modifier combo (Ctrl+S, Alt+Tab, Ctrl+Shift+T). WRITE -- gated.

        :param combo: Combo string with + or - separators (e.g. "Ctrl+S").
        :return: JSON {ok, action, backend} or {success:false,...}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not self.valves.WRITE_ACTIONS_ENABLED:
            return self._writes_off("cu_key_combo")
        result = await self._run("cu_key_combo", {"combo": combo}, __user__, __metadata__,
                                 self.valves.ACTION_TIMEOUT_S)
        return _passthru_json(result, combo=combo)

    async def docgen_build(
        self,
        out_path: str,
        content: str,
        from_fmt: BuildFromLiteral = "markdown",
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Author a NEW document from text content you write, emitting a real
        office artifact (.docx / .pptx / .xlsx / .pdf / .html). The OUTPUT
        FORMAT is inferred from out_path's extension. You write markdown (or
        CSV for spreadsheets); MiOS renders the binary via Pandoc / LibreOffice
        -- fully local, no cloud. For .pptx, separate slides with a line of
        `---`. For .xlsx, set from_fmt="csv" and put CSV rows in content.

        :param out_path: Destination path with the target extension
            (e.g. /tmp/report.docx, /tmp/deck.pptx, /tmp/data.xlsx, /tmp/x.pdf).
        :param content: The source content to render. Markdown for docx/pptx/
            pdf/html; raw CSV rows for xlsx (with from_fmt="csv").
        :param from_fmt: Source format of `content`: markdown (default) |
            plain | html | csv.
        :return: JSON {ok, output, source, target, bytes} or {ok:false, error}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not (out_path or "").strip():
            return json.dumps({"ok": False, "error": "out_path is required"})
        result = await self._run("docgen_build",
                                 {"out_path": out_path, "content": content or "", "from_fmt": from_fmt},
                                 __user__, __metadata__, self.valves.DOCGEN_TIMEOUT_S)
        return _passthru_json(result, output=out_path, source=from_fmt)

    async def docgen_convert(
        self,
        in_path: str,
        out_path: str,
        __user__: Optional[dict] = None,
        __metadata__: Optional[dict] = None,
    ) -> str:
        """Convert an EXISTING file to another format (e.g. .docx -> .pdf,
        .md -> .docx, .csv -> .xlsx, .pptx -> .pdf). Fully local via Pandoc /
        LibreOffice headless. Target format inferred from out_path's extension.

        :param in_path: Source file path (must exist on the host).
        :param out_path: Destination path; its extension picks the format.
        :return: JSON {ok, input, output, source, target, bytes} or
            {ok:false, error}.
        """
        if not self.valves.ENABLED:
            return self._off()
        if not (in_path or "").strip() or not (out_path or "").strip():
            return json.dumps({"ok": False, "error": "in_path and out_path are required"})
        result = await self._run("docgen_convert", {"in_path": in_path, "out_path": out_path},
                                 __user__, __metadata__, self.valves.DOCGEN_TIMEOUT_S)
        return _passthru_json(result, input=in_path, output=out_path)
