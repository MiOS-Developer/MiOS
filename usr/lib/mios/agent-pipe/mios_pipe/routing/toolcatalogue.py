# AI-hint: The ONE MiOS tool catalogue every AI entry point exposes (SSOT [ai.tool_catalogue]): catalogue verbs and OpenAI tool specs, action-intent matching for routing, the shared capability grounding, refusal detection, the [computer_use] approval gate and executor-unavailable annotation.
# AI-related: usr/share/mios/mios.toml, usr/share/mios/ai/tool-grounding.md, mios_pipe/routing/native_loop.py, mios_pipe/routing/vision.py, mios_pipe/routing/toolsurface.py, mios_pipe/routing/chat.py, mios_dispatch.py, usr/libexec/mios/mios-mcp-server, usr/libexec/mios/mios-hermes-firstboot, test_mios_tool_catalogue.py
# AI-functions: reload, enabled, categories, catalogue_verbs, ranked_verbs, compact_tool_cap, model_names, mcp_tool_names, mcp_tools_of, scope_names, catalogue_tools, tool_name, merge_catalogue_tools, match_categories, action_match, ensure_action_route, grounding_text, compact_grounding, is_refusal, refusal_correction, approval_required, approval_reason, annotate_unavailable, unavailable_text, conversation_key, approval_note, pending_approval_note
"""The single MiOS tool catalogue, shared by every AI entry point.

Every front end (terminal `@`, agent-pipe /v1, Hermes TUI, Open WebUI, the
Hermes gateway worker through MCP) exposes the same catalogue, declared once
in mios.toml [ai.tool_catalogue]. This module reads that table through the
layered SSOT and never hardcodes verb names, phrases or reasons: the lists are
data. Imports are lazy so the MCP server and firstboot seeders can load the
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
            "leading": _phrases(raw.get("leading")),
            "anywhere": _phrases(raw.get("anywhere")),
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
    try:
        cap = int(sec.get("compact_tool_cap") or 0)
    except (TypeError, ValueError):
        cap = 0
    routing = _ai_section("routing") or {}
    cu = _ai_section("computer_use") or {}
    return {
        "enable": bool(cats) and sec.get("enable", True) is not False,
        "categories": cats,
        "action_categories": [c for c in (sec.get("action_categories") or []) if c in cats],
        "lead_words": _phrases(sec.get("clause_lead_words")),
        "conjunctions": _phrases(routing.get("compound_conjunctions")),
        "refusals": _phrases(sec.get("refusal_phrases")),
        "grounding_file": str(sec.get("grounding_file") or "").strip(),
        "compact_tool_cap": max(0, cap),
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


def ranked_verbs(cats: Iterable[str], verb_catalog: Optional[dict] = None) -> list:
    """Catalogue verbs of the matched categories, interleaved round-robin so a
    capped (compact) tool list still carries the first tool of every category."""
    columns = [catalogue_verbs([c], verb_catalog) for c in cats]
    out: list = []
    depth = max((len(col) for col in columns), default=0)
    for i in range(depth):
        for col in columns:
            if i < len(col) and col[i] not in out:
                out.append(col[i])
    return out


def compact_tool_cap() -> int:
    return int(_cfg().get("compact_tool_cap") or 0)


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


def merge_catalogue_tools(tools: list, cats: Iterable[str], verb_catalog: dict,
                          to_tool: Callable[[str, dict], dict]) -> list:
    """`tools` plus the matched catalogue tools it lacks. They are appended, so a
    stable cached tool prefix is kept; compact lanes rank them first themselves."""
    have = {tool_name(t) for t in tools}
    have_verbs = {str(t.get("x-mios-verb") or "") for t in tools}
    extra = [t for t in catalogue_tools(verb_catalog, to_tool, cats=cats,
                                        exclude_verbs=have_verbs)
             if tool_name(t) not in have]
    return list(tools) + extra


def _norm(text: str) -> str:
    t = _DASHES_RE.sub("-", str(text or "")).translate(_QUOTES).lower()
    return " ".join(t.split())


def _bounded(phrase: str, text: str, *, at_start: bool = False) -> bool:
    pat = (r"^" if at_start else r"(?<![a-z0-9])") + re.escape(phrase) + r"(?![a-z0-9])"
    return re.search(pat, text) is not None


def _clauses(text: str) -> list:
    cfg = _cfg()
    norm = _norm(text)
    conj = "|".join(re.escape(c) for c in cfg["conjunctions"] if c)
    pattern = r"[.;:!?\n,()\[\]]+" + (r"|\b(?:" + conj + r")\b" if conj else "")
    out: list = []
    for part in re.split(pattern, norm):
        clause = part.strip(" -'\"")
        changed = True
        while clause and changed:
            changed = False
            for word in cfg["lead_words"]:
                if _bounded(word, clause, at_start=True):
                    clause = clause[len(word):].strip(" -'\"")
                    changed = True
                    break
        if clause:
            out.append(clause)
    return out


def match_categories(text: str) -> list:
    """Categories whose clause-leading or anywhere phrases the text carries."""
    if not enabled() or not str(text or "").strip():
        return []
    norm = _norm(text)
    clauses = _clauses(text)
    hits: list = []
    for name, cat in _cfg()["categories"].items():
        lead = any(_bounded(p, c, at_start=True) for c in clauses for p in cat["leading"])
        anywhere = any(_bounded(p, norm) for p in cat["anywhere"])
        if lead or anywhere:
            hits.append(name)
    return hits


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


def action_match(text: str, messages=None, *, followup_words: int = 20) -> list:
    """Matched categories when at least one is an action category, else [].

    A short follow-up with no trigger of its own ("yes you can, do it") inherits
    the previous user request's categories."""
    cats = match_categories(text)
    if not cats and messages and len(str(text or "").split()) <= followup_words:
        prior = _user_texts(messages)
        if prior and prior[-1].strip() == str(text or "").strip():
            prior = prior[:-1]
        if prior:
            cats = match_categories(prior[-1])
    actions = set(_cfg().get("action_categories") or [])
    return cats if actions.intersection(cats) else []


def ensure_action_route(refined, text: str, messages=None,
                        verb_catalog: Optional[dict] = None):
    """Never let a desktop/file/app/terminal request reach a tool-less chat path:
    promote a chat (or missing) plan to an agent plan and add the catalogue
    verbs as hints. Deterministic dispatch and multi-task plans stay as they are."""
    cats = action_match(text, messages)
    if not cats:
        return refined
    plan = dict(refined) if isinstance(refined, dict) else {
        "refined_text": str(text or ""), "web": False, "news": False,
        "local_state": False, "needs_location": False, "browser_action": False}
    if plan.get("intent") in (None, "", "chat"):
        plan["intent"] = "agent"
        plan.pop("reply", None)
    hints = [h for h in (plan.get("hint_tools") or []) if isinstance(h, str)]
    for v in ranked_verbs(cats, verb_catalog):
        if v not in hints:
            hints.append(v)
    plan["hint_tools"] = hints
    plan["_tool_categories"] = cats
    if "web" in cats and not plan.get("web"):
        plan["web"] = True
    return plan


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


def compact_grounding(verb_catalog: Optional[dict] = None, cats: Optional[Iterable[str]] = None) -> str:
    """First paragraph of the grounding plus the tools of the matched categories,
    for compact CPU-lane prompts."""
    full = grounding_text(verb_catalog)
    if not full:
        return ""
    head = full.split("\n\n", 1)[0].strip()
    names: list = []
    if verb_catalog is not None and cats:
        cap = compact_tool_cap() or None
        for v in ranked_verbs(cats, verb_catalog)[:cap]:
            name = str((verb_catalog.get(v) or {}).get("model_name") or "").strip() or v
            if name not in names:
                names.append(name)
    return head + (("\nTools for this request: " + ", ".join(names) + ".") if names else "")


def is_refusal(text: str) -> bool:
    """True for a capability-denial answer (SSOT refusal_phrases)."""
    if not enabled():
        return False
    norm = _norm(text)
    return bool(norm) and any(p in norm for p in _cfg()["refusals"])


def refusal_correction(tool_names: Iterable[str]) -> str:
    names = [n for n in tool_names if n]
    return ("CORRECTION: that answer is wrong. You DO have MiOS tools for this request"
            + (": " + ", ".join(names[:12]) if names else "")
            + ". Call the matching tool now instead of telling the user you cannot do it "
              "or asking them to do it by hand. If a tool then fails, report its exact error.")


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
