// AI-hint: Reads tool results: the OpenAI-shaped error of a failed verb, the text of a fetched page, and the signs of a search-results or script-only page.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec_results.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs
use serde_json::Value;

/// `{"error": {"message", "type", "code"}}` for a failed result, with its `mios_unavailable` and `hitl_blocked` kept;
/// None when it succeeded.
pub fn format_tool_error(res: &Value) -> Option<Value> {
    todo!("port")
}

/// `_SERP_URL_RE.match`: the URL is a search engine's results page.
pub fn is_serp_url(url: &str) -> bool {
    todo!("port")
}

/// `_THIN_JS_BLOCK_RE.search`: the page asks for JavaScript or a human check instead of showing its content.
pub fn is_thin_js_block(text: &str) -> bool {
    todo!("port")
}

/// The page text in a fetch result, "" when the fetch failed.
pub fn extract_fetch_text(res: &Value) -> String {
    todo!("port")
}
