# AI-hint: Adapter for Open WebUI requests that identifies and strips OWUI-specific RAG/task templates to isolate the raw user query from downstream processing in the agent-pipe.
# AI-functions: strip_owui_scaffold
from __future__ import annotations

import re

__all__ = ["OWUI_TEMPLATE_MARKERS", "OWUI_TASK_PROMPT_PREFIXES", "is_owui_task_prompt", "strip_owui_scaffold"]

OWUI_TEMPLATE_MARKERS = (
    "respond to the user query using the provided context",
    "generate a concise",          # OWUI title-generation task
    "broad tags categorizing",     # OWUI tags-generation task
    "analyze the chat history",     # OWUI query/search-generation task
    "you are an autocompletion",    # OWUI autocomplete task
)

# Open WebUI internal utility/background tasks (title, tags, follow-ups,
# autocomplete, query generation) sent without tools after or alongside a turn.
# Routing these through the full agent/planner/HITL graph stalls the chat UI
# and corrupts structured JSON/title responses.
OWUI_TASK_PROMPT_PREFIXES = (
    "output a 3 to 6 word title for this chat",
    "output 1 to 3 short topic tags for this chat",
    "suggest 3 short follow up actions",
    "continue the user partial input naturally",
    "### task:\ngenerate a concise",
    "### task:\ngenerate 1-3 broad tags",
    "### task:\nsuggest 3-5 relevant follow-up",
    "### task:\nanalyze the chat history",
    "### task:\nyou are an autocompletion",
    "### task:\ngenerate search queries",
    "summarize the conversation history",
    "create a compact summary of",
    "### task:\nsummarize the conversation history",
)


def is_owui_task_prompt(text: str) -> bool:
    """True when `text` is an Open WebUI background utility task prompt
    (title/tags/follow-ups/autocomplete/query generation) that must bypass
    agent planning/HITL and run directly on the fast inference lane."""
    if not text or not isinstance(text, str):
        return False
    norm = re.sub(r"\r\n?", "\n", text.lstrip()).lower()
    if any(norm.startswith(prefix) for prefix in OWUI_TASK_PROMPT_PREFIXES):
        return True
    if norm.startswith("### task:"):
        head = norm[:400]
        if any(m in head for m in (
            "generate a concise",
            "broad tags categorizing",
            "relevant follow-up",
            "follow-up questions",
            "autocompletion",
            "search queries",
            "summarize the conversation",
            "compacted out of",
        )):
            return True
    return False

def strip_owui_scaffold(text: str) -> str:
    if not text:
        return text
    low = text.lower()
    _is_owui = (any(m in low for m in OWUI_TEMPLATE_MARKERS)
                or ("### task:" in low and "</context>" in low)
                or "<user_query>" in low)
    if not _is_owui:
        return text
    if "<" in text:
        for tag in ("user_query", "query", "question", "prompt"):
            m = re.search(rf"<{tag}>\s*(.*?)\s*</{tag}>", text,
                          flags=re.IGNORECASE | re.DOTALL)
            if m and m.group(1).strip():
                return m.group(1).strip()
    m = re.search(r"</context>\s*(.+)$", text, flags=re.IGNORECASE | re.DOTALL)
    if m:
        cand = m.group(1).strip()
        if cand and "### task:" not in cand.lower() \
                and "<context>" not in cand.lower():
            return cand
    head = re.split(r"###\s*task\s*:", text, maxsplit=1,
                    flags=re.IGNORECASE)[0].strip()
    if head and "<context>" not in head.lower() and "</context>" not in head.lower():
        return head
    return text
