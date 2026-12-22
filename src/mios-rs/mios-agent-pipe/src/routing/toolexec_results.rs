// AI-hint: Reads tool results: the OpenAI-shaped error of a failed verb, the text of a fetched page, and the signs of a search-results or script-only page.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/toolexec_results.py, src/mios-rs/mios-agent-pipe/src/routing/toolexec.rs
use crate::{py, routing::jsonsalvage::loads_lenient};
use regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

pub(super) fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// `value[a] or value[b] or ...`
pub(super) fn first_true<'v>(value: &'v Value, keys: &[&str]) -> Option<&'v Value> {
    keys.iter()
        .filter_map(|key| value.get(key))
        .find(|found| py::truthy(found))
}

/// `{"error": {"message", "type", "code"}}` for a failed result, with its `mios_unavailable` and `hitl_blocked` kept;
/// None when it succeeded.
pub fn format_tool_error(res: &Value) -> Option<Value> {
    if res["error"].get("message").is_some() {
        return Some(res.clone());
    }
    let message = if res["success"] == false || res["ok"] == false {
        first_true(res, &["error", "stderr"])
            .cloned()
            .unwrap_or_else(|| "verb execution failed".into())
    } else {
        py::str(first_true(res, &["error"])?).into()
    };
    let mut out = json!({"error": {
        "message": message,
        "type": "invalid_request_error",
        "code": "tool_execution_failed",
    }});
    // The model must still see why (session locked, executor down) and that an approval is pending.
    if res["mios_unavailable"].is_object() {
        out["mios_unavailable"] = res["mios_unavailable"].clone();
    }
    if py::truthy(&res["hitl_blocked"]) {
        out["hitl_blocked"] = true.into();
    }
    Some(out)
}

/// `_SERP_URL_RE.match`: the URL is a search engine's results page.
pub fn is_serp_url(url: &str) -> bool {
    static SERP: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            r"(?i)^https?://(?:(?:www\.)?(?:google\.[^/]+/search|bing\.com/search|search\.yahoo\.com/search)|",
            r"search\.brave\.com/search|",
            r"(?:www\.|html\.|lite\.)?duckduckgo\.com/(?:(?:html|lite)/?|\?(?:[^#]*&)?q=))",
        ))
    });
    SERP.is_match(url)
}

/// `_THIN_JS_BLOCK_RE.search`: the page asks for JavaScript or a human check instead of showing its content.
pub fn is_thin_js_block(text: &str) -> bool {
    static BLOCK: LazyLock<Regex> = LazyLock::new(|| {
        regex(concat!(
            "(?i)enable javascript|please verify you are a human|access denied|just a moment|",
            "captcha|checking your browser",
        ))
    });
    BLOCK.is_match(text)
}

/// The page text in a fetch result, "" when the fetch failed.
pub fn extract_fetch_text(res: &Value) -> String {
    if !res.is_object() {
        return py::str_or_empty(res).trim().to_owned();
    }
    if res["success"] == false || res["ok"] == false {
        return String::new();
    }
    let raw =
        first_true(res, &["output", "content", "text", "result"]).map_or_else(String::new, |raw| {
            raw.as_str()
                .filter(|text| text.trim_start().starts_with('{'))
                .and_then(loads_lenient)
                .and_then(|page| {
                    first_true(&page, &["content", "text", "markdown", "article_text"]).map(py::str)
                })
                .unwrap_or_else(|| py::str(raw))
        });
    raw.trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_become_one_error_shape() {
        let error = |message: Value| {
            json!({"error": {"message": message, "type": "invalid_request_error",
                "code": "tool_execution_failed"}})
        };
        for (res, want) in [
            (json!({"results": []}), None),
            (json!("not a dict"), None),
            (json!({"success": true, "error": ""}), None),
            (
                json!({"success": false, "error": "boom"}),
                Some(error("boom".into())),
            ),
            (
                json!({"ok": false, "stderr": "bad"}),
                Some(error("bad".into())),
            ),
            (
                json!({"success": false}),
                Some(error("verb execution failed".into())),
            ),
            (
                json!({"success": false, "error": {"why": 1}}),
                Some(error(json!({"why": 1}))),
            ),
            (json!({"error": ["x", 1]}), Some(error("['x', 1]".into()))),
            (
                json!({"error": {"message": "as is"}, "n": 1}),
                Some(json!({"error": {"message": "as is"}, "n": 1})),
            ),
        ] {
            assert_eq!(format_tool_error(&res), want, "{res}");
        }
        let held = format_tool_error(
            &json!({"success": false, "error": "held", "hitl_blocked": 1,
            "mios_unavailable": {"reason_code": "locked"}}),
        )
        .unwrap();
        assert_eq!(held["hitl_blocked"], true);
        assert_eq!(held["mios_unavailable"]["reason_code"], "locked");
    }

    #[test]
    fn search_pages_and_script_walls_are_told_from_content() {
        for url in [
            "https://search.brave.com/search?q=weather+Toronto",
            "https://html.duckduckgo.com/html/?q=weather+Toronto",
            "https://lite.duckduckgo.com/lite/?q=weather+Toronto",
            "HTTPS://duckduckgo.com/?ia=web&q=x",
            "https://www.google.co.uk/search?q=weather+Toronto",
        ] {
            assert!(is_serp_url(url), "{url}");
        }
        for url in [
            "https://weather.gc.ca/city/pages/on-143_metric_e.html",
            "https://duckduckgo.com/?ia=web#&q=x",
            "https://www.google.com/maps",
            "see https://www.google.com/search?q=x",
        ] {
            assert!(!is_serp_url(url), "{url}");
        }
        assert!(is_thin_js_block("<p>Just a Moment...</p>"));
        assert!(!is_thin_js_block("a page about JavaScript"));
    }

    #[test]
    fn page_text_comes_from_the_first_filled_field() {
        for (res, want) in [
            (json!({"success": false, "output": "x"}), ""),
            (json!({"output": "", "content": " body "}), "body"),
            (json!({"result": 5}), "5"),
            (json!(null), ""),
            (json!(" plain "), "plain"),
        ] {
            assert_eq!(extract_fetch_text(&res), want, "{res}");
        }
    }

    #[test]
    fn page_text_is_read_out_of_a_json_output() {
        for (output, want) in [
            (r#"{"content": "", "markdown": "T x"}"#, "T x"),
            (r#"{"status": 200}"#, r#"{"status": 200}"#),
        ] {
            assert_eq!(extract_fetch_text(&json!({"output": output})), want);
        }
    }
}
