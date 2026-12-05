# AI-hint: The ONE MiOS tool catalogue every AI entry point exposes (SSOT [ai.tool_catalogue]): catalogue verbs and OpenAI tool specs, the short tool list from which the model decides, the check for an answer that a tool is missing from, the shared capability grounding, the [computer_use] approval gate and executor-unavailable annotation.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/ai/tool-grounding.md, mios_pipe/routing/native_loop.py, mios_pipe/routing/vision.py, mios_pipe/routing/toolsurface.py, mios_pipe/routing/chat.py, mios_dispatch.py, usr/libexec/mios/mios-mcp-server, usr/libexec/mios/mios-hermes-firstboot, test_mios_tool_catalogue.py
# AI-functions: reload, enabled, categories, catalogue_verbs, brief_tools, result_chars, model_names, mcp_tool_names, mcp_tools_of, scope_names, catalogue_tools, tool_name, merge_catalogue_tools, missing_calls, grounding_text, approval_required, approval_reason, annotate_unavailable, unavailable_text, conversation_key, approval_note, pending_approval_note
"""The single MiOS tool catalogue, shared by every AI entry point.

Every front end (terminal `@`, agent-pipe /v1, Hermes TUI, Open WebUI, the
Hermes gateway worker through MCP) exposes the same catalogue, declared once
in mios.toml [ai.tool_catalogue]. This module reads that table through the
layered SSOT and never hardcodes verb names or reasons: the lists are
data. No list of words decides what a person wants: the model does, from what the tools do. Imports are lazy so the MCP server and firstboot seeders can load the
file standalone (python3 toolcatalogue.py --grounding | --model-names).
"""

from __future__ import annotations

import hashlib
import json
import logging
import os
import re
import sys
from typing import Callable, Iterable, Optional

log = logging.getLogger("mios-agent-pipe")

TEMPERATURE = 0.1  # a small model that chooses a tool must not roll dice

_CFG: Optional[dict] = None
_GROUNDING_CACHE: dict = {}
_COMMENT_RE = re.compile(r"<!--.*?-->", re.S)
_DASHES_RE = re.compile(r"[‐-―]")
_QUOTES = str.maketrans({"‘": "'", "’": "'", "“": '"', "”": '"'})


def _phrases(value) -> list:
    """Lowercased, de-duplicated phrases, longest first (multi-word phrases win)."""
    out = {str(p).strip().lower() for p in (value or []) if str(p).strip()}
    return sorted(out, key=lambda p: (-len(p), p))


def _ai_section(name: str) -> dict:
    """Layered [<name>] table: agent-pipe's resolver when loaded, else mios_toml."""
    try:
        from mios_config import _toml_section
        out = _toml_section(name)
        if isinstance(out, dict):
            return out
    except Exception:  # noqa: BLE001 -- standalone (MCP server / firstboot) use
        pass
    try:
        here = os.path.dirname(os.path.abspath(__file__))
        lib = os.path.abspath(os.path.join(here, "..", "..", ".."))
        if lib not in sys.path:
            sys.path.insert(0, lib)
        import mios_toml
        out = mios_toml.section(mios_toml.load_merged(), name)
        return out if isinstance(out, dict) else {}
    except Exception as exc:  # noqa: BLE001 -- an unreadable SSOT disables the catalogue
        log.warning("tool catalogue: [%s] unreadable: %s", name, type(exc).__name__)
        return {}


def _load() -> dict:
    sec = (_ai_section("ai") or {}).get("tool_catalogue")
    sec = sec if isinstance(sec, dict) else {}
    order = [str(c).strip() for c in (sec.get("categories") or []) if str(c).strip()]
    cats: dict = {}
    for name in order:
        raw = sec.get(name)
        if not isinstance(raw, dict):
            continue
        cats[name] = {
            "verbs": list(dict.fromkeys(str(v).strip() for v in (raw.get("verbs") or [])
                                        if str(v).strip())),
            "mcp_tools": list(dict.fromkeys(str(v).strip() for v in (raw.get("mcp_tools") or [])
                                            if str(v).strip())),
        }
    unavailable: list = []
    for code, spec in (sec.get("unavailable") or {}).items():
        if isinstance(spec, dict) and spec.get("match"):
            unavailable.append((str(code), {
                "match": _phrases(spec.get("match")),
                "reason": str(spec.get("reason") or "").strip(),
                "alternatives": [str(a).strip() for a in (spec.get("alternatives") or [])
                                 if str(a).strip()],
            }))
    cu = _ai_section("computer_use") or {}
    return {
        "enable": bool(cats) and sec.get("enable", True) is not False,
        "categories": cats,
        "grounding_file": str(sec.get("grounding_file") or "").strip(),
        "brief": [row for row in (sec.get("brief") or []) if isinstance(row, dict) and row.get("verb")],
        "final_failed": str(sec.get("final_failed") or "").strip(),
        "result_chars": dict(sec.get("brief_result_chars") or {}),
        "slow_sections": [str(name) for name in (sec.get("slow_sections") or [])],
        "slow_timeout_s": float(sec.get("slow_timeout_s") or 0),
        "unavailable": unavailable,
        "require_approval": cu.get("require_approval", False) is True,
        "approval_verbs": {str(v).strip() for v in (cu.get("approval_verbs") or []) if str(v).strip()},
        "approval_read_actions": {str(a).strip().lower() for a in (cu.get("approval_read_actions") or [])
                                  if str(a).strip()},
    }


def _cfg() -> dict:
    global _CFG
    if _CFG is None:
        _CFG = _load()
    return _CFG


def reload() -> None:
    """Drop the cached SSOT view (route reload, tests)."""
    global _CFG
    _CFG = None
    _GROUNDING_CACHE.clear()


def enabled() -> bool:
    return bool(_cfg().get("enable"))


def categories() -> list:
    return list(_cfg().get("categories") or {})


def catalogue_verbs(cats: Optional[Iterable[str]] = None,
                    verb_catalog: Optional[dict] = None) -> list:
    """Ordered verb keys of the given categories (all when None), limited to the
    verbs the live catalog actually declares when one is supplied."""
    if not enabled():
        return []
    table = _cfg()["categories"]
    names = list(cats) if cats is not None else list(table)
    out: list = []
    for c in names:
        for v in (table.get(c) or {}).get("verbs") or []:
            if v in out:
                continue
            if verb_catalog is not None and v not in verb_catalog:
                continue
            out.append(v)
    return out


def has_windows() -> bool:
    """Whether this machine controls a Windows desktop: its own, the host of its WSL, or a registered one."""
    if os.name == "nt" or os.path.exists("/mnt/c/Windows/System32"):
        return True
    try:
        from mios_pipe.routing.oscontrol_evidence import _load_oscontrol_endpoints
        return bool(_load_oscontrol_endpoints())
    except Exception:  # noqa: BLE001 -- standalone use
        return False


def brief_tools(verb_catalog: dict) -> list:
    """The tools of a turn as a lane with a small context gets them: one sentence each, always in
    the same order, so that the lane reads them once and keeps them for the next turn."""
    out: list = []
    windows = None
    for row in (_cfg().get("brief") or []) if enabled() else []:
        verb, cfg = row["verb"], verb_catalog.get(row["verb"])
        if cfg is None:
            continue
        if row.get("windows"):
            windows = has_windows() if windows is None else windows
            if not windows:
                continue
        props, required = {}, []
        for name in row.get("takes") or []:
            optional, name = name.endswith("?"), name.rstrip("?")
            spec = (cfg.get("params") or {}).get(name) or {}
            props[name] = {"type": spec.get("type") or "string",
                           **({"enum": list(spec["enum"])} if spec.get("enum") else {})}
            if not optional:
                required.append(name)
        out.append({"type": "function", "x-mios-verb": verb, "x-mios-permission": cfg.get("permission", "read"),
                    "function": {"name": verb, "description": str(row.get("does") or ""), "parameters": {
                        "type": "object", "properties": props, "required": required}}})
    return out


def result_chars(processor: bool) -> int:
    """How much of a tool's result a lane with a small context reads."""
    return int((_cfg().get("result_chars") or {}).get("cpu" if processor else "gpu") or 0)


def time_limit(verb: Optional[dict], default: float) -> float:
    """Seconds a tool may take: installing an app takes minutes, a lookup must not."""
    if str((verb or {}).get("section") or "") in (_cfg().get("slow_sections") or []):
        return max(default, float(_cfg().get("slow_timeout_s") or 0))
    return default


def model_names(verb_catalog: dict, cats: Optional[Iterable[str]] = None) -> list:
    """Model-facing names (model_name || verb key) of the catalogue verbs."""
    out: list = []
    for v in catalogue_verbs(cats, verb_catalog):
        cfg = verb_catalog.get(v) or {}
        name = str(cfg.get("model_name") or "").strip() or v
        if name not in out:
            out.append(name)
    return out


def mcp_tool_names(cats: Optional[Iterable[str]] = None) -> list:
    """Native MCP-server tools (not [verbs.*]) a category names, e.g. the terminal."""
    if not enabled():
        return []
    table = _cfg()["categories"]
    out: list = []
    for c in (list(cats) if cats is not None else list(table)):
        for name in (table.get(c) or {}).get("mcp_tools") or []:
            if name not in out:
                out.append(name)
    return out


def mcp_tools_of(sec) -> list:
    """Ordered native MCP-server tool names an [ai.tool_catalogue] table names (pure;
    for callers holding a merged config rather than this module's SSOT view)."""
    out: list = []
    if not isinstance(sec, dict):
        return out
    for name in sec.get("categories") or []:
        raw = sec.get(name)
        for tool in (raw.get("mcp_tools") or []) if isinstance(raw, dict) else []:
            tool = str(tool).strip()
            if tool and tool not in out:
                out.append(tool)
    return out


def scope_names(verb_catalog: dict) -> list:
    """Every tool name a catalogue-scoped MCP client may list and call."""
    return model_names(verb_catalog) + [n for n in mcp_tool_names()
                                        if n not in model_names(verb_catalog)]


def catalogue_tools(verb_catalog: dict, to_tool: Callable[[str, dict], dict], *,
                    cats: Optional[Iterable[str]] = None,
                    exclude_names: Iterable[str] = (),
                    exclude_verbs: Iterable[str] = ()) -> list:
    """OpenAI tool specs for the catalogue. A name or verb the caller already
    supplies stays the caller's (it keeps its own execution policy)."""
    names, verbs = set(exclude_names or ()), set(exclude_verbs or ())
    out: list = []
    for v in catalogue_verbs(cats, verb_catalog):
        if v in verbs:
            continue
        try:
            tool = to_tool(v, verb_catalog.get(v) or {})
        except Exception:  # noqa: BLE001 -- a malformed verb row never drops the rest
            continue
        name = (tool.get("function") or {}).get("name") or tool.get("name")
        if not name or name in names or v in names:
            continue
        out.append(tool)
    return out


def tool_name(tool: dict) -> str:
    return str((tool.get("function") or {}).get("name") or tool.get("name") or "")


def merge_catalogue_tools(tools: list, verb_catalog: dict, to_tool: Callable[[str, dict], dict]) -> list:
    """`tools` plus the catalogue tools it lacks. They are appended, so a stable cached prefix is kept."""
    have = {tool_name(t) for t in tools}
    have_verbs = {str(t.get("x-mios-verb") or "") for t in tools}
    return list(tools) + [t for t in catalogue_tools(verb_catalog, to_tool, exclude_verbs=have_verbs)
                          if tool_name(t) not in have]


def _norm(text: str) -> str:
    t = _DASHES_RE.sub("-", str(text or "")).translate(_QUOTES).lower()
    return " ".join(t.split())


def _user_texts(messages) -> list:
    out: list = []
    for m in messages or []:
        if isinstance(m, dict) and m.get("role") == "user":
            c = m.get("content")
            if isinstance(c, list):
                c = " ".join(str(p.get("text") or "") for p in c if isinstance(p, dict))
            if isinstance(c, str) and c.strip():
                out.append(c)
    return out


def _render_catalogue(verb_catalog: Optional[dict]) -> str:
    lines = []
    for name in categories():
        names = (model_names(verb_catalog, [name]) if verb_catalog is not None
                 else catalogue_verbs([name]))
        names = names + [n for n in mcp_tool_names([name]) if n not in names]
        if names:
            lines.append(f"- {name}: " + ", ".join(names))
    return "\n".join(lines)


def _grounding_source() -> str:
    path = _cfg().get("grounding_file") or ""
    if not path:
        return ""
    candidates = [path]
    if path.startswith("/"):
        # The tree this module ships in first: on a host the repo root IS /, and a
        # checkout under test reads its own copy rather than the deployed one.
        here = os.path.dirname(os.path.abspath(__file__))
        repo = os.path.abspath(os.path.join(here, "..", "..", "..", "..", "..", ".."))
        candidates.insert(0, os.path.join(repo, path.lstrip("/")))
    for cand in candidates:
        try:
            st = os.stat(cand)
        except OSError:
            continue
        key = (cand, st.st_mtime_ns, st.st_size)
        if _GROUNDING_CACHE.get("key") != key:
            with open(cand, encoding="utf-8") as fh:
                _GROUNDING_CACHE["key"] = key
                _GROUNDING_CACHE["text"] = _COMMENT_RE.sub("", fh.read()).strip()
        return _GROUNDING_CACHE.get("text") or ""
    return ""


def grounding_text(verb_catalog: Optional[dict] = None) -> str:
    """The shared capability grounding with the live catalogue rendered in."""
    if not enabled():
        return ""
    body = _grounding_source()
    if not body:
        return ""
    return body.replace("{catalogue}", _render_catalogue(verb_catalog)).strip()


async def missing_calls(ask: Callable, request: dict, answer: str, done: Iterable[dict]) -> list:
    """The tool calls that the last request still needs although the model has answered, so that an answer never
    only pretends. The model decides: it is asked once more, behind its own answer and with the same tools, so the
    lane has read all but these few words. `done` are the calls that ran for this request: their tools do
    not run again, so no text is written twice. `ask` sends a request."""
    done, last = list(done), (_user_texts(request["messages"]) or [""])[-1]
    ran = [f"{tool_name(call)} {(call.get('function') or {}).get('arguments') or ''}"[:200] for call in done]
    question = (f"These tools have run: {'; '.join(ran)}. Is a part of my request still not done? Then call the tool for "
                "it now. Otherwise say: nothing to do." if ran else
                # Without the message itself a small model does an earlier request again, after a mere "thanks". Asked
                # about the message, it calls tools for talk; asked about its own answer, it finds what only pretends.
                f"No tool has run for my last message, \"{last[-300:]}\". Does your answer to that message say that you "
                "did or found something just now? Only a tool can do that: call it now. If your answer only talks, say: "
                "nothing to do.")
    try:
        reply = await ask({**request, "stream": False, "temperature": 0, "tool_choice": "auto", "messages": [
            *request["messages"], {"role": "assistant", "content": answer}, {"role": "user", "content": question}],
            "stop": ["othing to do"], "chat_template_kwargs": {"enable_thinking": False}})  # more words say nothing
        calls = reply["choices"][0]["message"].get("tool_calls") or []
    except Exception as exc:  # noqa: BLE001 -- the answer stays as it is
        log.info("the answer could not be checked: %s", type(exc).__name__)
        return []
    known = {tool_name(call) for call in done}
    calls = [call for call in calls if tool_name(call) not in known]
    if calls:
        log.warning("the answer was not true yet: %s had not run", ", ".join(map(tool_name, calls)))
    return calls


def operates_desktop(tool: str, args: Optional[dict] = None) -> bool:
    """Whether this call injects keyboard, mouse or controller input ([computer_use].approval_verbs)."""
    cfg = _cfg()
    if tool not in cfg.get("approval_verbs", ()):
        return False
    action = str((args or {}).get("action") or "").strip().lower()
    return not (action and action in cfg.get("approval_read_actions", ()))


def approval_required(tool: str, args: Optional[dict] = None) -> bool:
    """[computer_use].require_approval gate for injected desktop input."""
    return bool(_cfg().get("require_approval")) and operates_desktop(tool, args)


def approval_reason(tool: str, model_name: str = "") -> str:
    shown = model_name or tool
    return (f"'{shown}' injects keyboard or mouse input into the desktop and "
            f"[computer_use].require_approval is on, so it needs the operator's OK and was "
            f"NOT executed. Tell the user which action is waiting; replying yes in this chat "
            f"runs it (or approve it via /v1/hitl/approve and retry the same call).")


def annotate_unavailable(result):
    """Attach mios_unavailable {reason_code, reason, alternatives} to a failed
    dispatch result whose output names a known executor condition."""
    if not isinstance(result, dict) or result.get("success") is True \
            or result.get("hitl_blocked") or "mios_unavailable" in result:
        return result
    hay = _norm(" ".join(str(result.get(k) or "") for k in
                         ("stderr", "output", "stdout", "error", "reason", "detail", "result")))
    if not hay:
        return result
    for code, spec in _cfg().get("unavailable") or []:
        if any(m in hay for m in spec["match"]):
            out = dict(result)
            out["mios_unavailable"] = {"reason_code": code, "reason": spec["reason"],
                                       "alternatives": list(spec["alternatives"])}
            return out
    return result


def final_failed_text(tools: Iterable[str]) -> str:
    """The short plain reply when tools ran but no answer could be written ([ai.tool_catalogue].final_failed): it says
    which tools ran, each once, in their order."""
    ran = list(dict.fromkeys(str(name) for name in tools if name))
    text = _cfg().get("final_failed") or ""
    return text.format(tools=", ".join(ran)) if text and ran else ""


def unavailable_text(code: str) -> str:
    """The operator-facing sentence for an unavailable condition (SSOT reason +
    alternatives), for answers that must not fall back to model prose."""
    for name, spec in _cfg().get("unavailable") or []:
        if name == code and spec.get("reason"):
            alts = spec.get("alternatives") or []
            return spec["reason"] + ((" What I can do instead: " + "; ".join(alts) + ".")
                                     if alts else "")
    return ""


def conversation_key(body: dict, headers=None) -> Optional[str]:
    """A stable per-conversation key for clients that send no metadata.chat_id
    (Hermes TUI, Open WebUI direct connections), so an ask-to-run approval and the
    scratchpad survive from one turn to the next."""
    try:
        if headers is not None:
            for h in ("x-openwebui-chat-id", "x-mios-session-id", "x-hermes-session-id"):
                v = str(headers.get(h) or "").strip()
                if v:
                    return f"{h.split('-')[1]}:{v[:128]}"
    except Exception:  # noqa: BLE001
        pass
    user = str((body or {}).get("user") or "").strip()
    if user:
        return "user:" + hashlib.sha256(user.encode("utf-8", "replace")).hexdigest()[:24]
    texts = _user_texts((body or {}).get("messages"))
    if not texts:
        return None
    return "conv:" + hashlib.sha256(texts[0].strip().encode("utf-8", "replace")).hexdigest()[:24]


def approval_note(proposal) -> str:
    """The ask-to-run note for a gated action (same contract as polish)."""
    if not isinstance(proposal, dict) or not proposal.get("tool"):
        return ""
    tool = str(proposal.get("tool"))
    args = proposal.get("args") if isinstance(proposal.get("args"), dict) else {}
    block = json.dumps({"mios_proposed_action": {
        "tool": tool, "args": args, "action_hash": proposal.get("action_hash"),
        "reply_yes_to_run": True}}, ensure_ascii=False)
    return (f"> **Proposed action - needs your OK.** `{tool}` is gated for approval, so it "
            f"did **not** run yet. Reply **yes** to run it now, or **no** to skip.\n\n"
            f"```json\n{block}\n```")


def pending_approval_note() -> str:
    """The note for this turn's gated proposal (mios_dispatch._proposal_var), if any."""
    try:
        import mios_dispatch
        var = getattr(mios_dispatch, "_proposal_var", None)
        return approval_note(var.get() if var is not None else None)
    except Exception:  # noqa: BLE001 -- no dispatcher wired (standalone / tests)
        return ""


def _main(argv: list) -> int:
    if {"--model-names", "--scope-names", "--grounding"} & set(argv):
        here = os.path.dirname(os.path.abspath(__file__))
        lib = os.path.abspath(os.path.join(here, "..", "..", ".."))
        if lib not in sys.path:
            sys.path.insert(0, lib)
        import mios_toml
        verbs = mios_toml.section(mios_toml.load_merged(), "verbs") or {}
        if "--model-names" in argv:
            print("\n".join(model_names(verbs)))
        elif "--scope-names" in argv:
            print("\n".join(scope_names(verbs)))
        else:
            print(grounding_text(verbs))
        return 0
    sys.stderr.write("usage: toolcatalogue.py --grounding | --model-names | --scope-names\n")
    return 2


if __name__ == "__main__":
    sys.exit(_main(sys.argv[1:]))
