# AI-hint: Tool-result helpers of the tool-call execution primitive: the OpenAI-shaped error a failed verb returns to the model, the fetched-page text extraction, and the search-engine-result and thin-JavaScript page patterns. Moved verbatim out of routing/toolexec.py, which re-exports every name.
# AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec.py, usr/lib/mios/agent-pipe/test_mios_toolexec.py
# AI-functions: _format_tool_error, _extract_fetch_text
# AI-doc: usr/share/doc/mios/manual/routing.md

from __future__ import annotations

import re
from typing import Any, Optional
from mios_jsonsalvage import loads_lenient as _loads_lenient


def _format_tool_error(res: Any) -> Optional[dict]:
    if isinstance(res, dict):
        if "error" in res and isinstance(res["error"], dict) and "message" in res["error"]:
            return res
        has_error = False
        err_msg = ""
        if res.get("success") is False:
            has_error = True
            err_msg = res.get("error") or res.get("stderr") or "verb execution failed"
        elif res.get("ok") is False:
            has_error = True
            err_msg = res.get("error") or res.get("stderr") or "verb execution failed"
        elif "error" in res and res["error"]:
            has_error = True
            err_msg = str(res["error"])
        if has_error:
            out = {
                "error": {
                    "message": err_msg,
                    "type": "invalid_request_error",
                    "code": "tool_execution_failed"
                }
            }
            # The model must still see WHY (session locked, executor down) and
            # that an approval is pending, not only the generic failure.
            if isinstance(res.get("mios_unavailable"), dict):
                out["mios_unavailable"] = res["mios_unavailable"]
            if res.get("hitl_blocked"):
                out["hitl_blocked"] = True
            return out
    return None


_SERP_URL_RE = re.compile(
    r"^https?://(?:(?:www\.)?(?:google\.[^/]+/search|bing\.com/search|search\.yahoo\.com/search)|"
    r"search\.brave\.com/search|"
    r"(?:www\.|html\.|lite\.)?duckduckgo\.com/(?:(?:html|lite)/?|\?(?:[^#]*&)?q=))",
    re.I,
)


_THIN_JS_BLOCK_RE = re.compile(
    r"(?:enable javascript|please verify you are a human|access denied|just a moment|captcha|checking your browser)",
    re.I,
)


def _extract_fetch_text(res_obj: Any) -> str:
    if isinstance(res_obj, dict):
        if res_obj.get("success") is False or res_obj.get("ok") is False:
            return ""
        raw = res_obj.get("output") or res_obj.get("content") or res_obj.get("text") or res_obj.get("result") or ""
        if isinstance(raw, str) and raw.strip().startswith("{"):
            try:
                parsed = _loads_lenient(raw)
                if isinstance(parsed, dict):
                    raw = parsed.get("content") or parsed.get("text") or parsed.get("markdown") or parsed.get("article_text") or raw
            except Exception:
                pass
        return str(raw or "").strip()
    return str(res_obj or "").strip()
