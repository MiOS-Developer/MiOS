// AI-hint: Puts right the tool calls of small models, spots a tool the user asked for that was never called, and collects what this turn's tools returned.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::{has_role, regex, rows, text_of, tool_name};
use crate::{py, server::enrich};
use chrono::Local;
use regex::{Captures, Regex};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

/// Tools whose output counts as web pages; any name that ends in one of these counts too.
const WEB_TOOLS: [&str; 7] = [
    "web_search",
    "fetch_page",
    "fetch_url_markdown",
    "fetch_url_text",
    "crawl",
    "web_scrape",
    "web_extract",
];

static RECENT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)\b(?:latest|newest|most\s+recent|recent|current|today|this\s+year|new\s+releases?|upcoming)\b",
    )
});
static YEAR: LazyLock<Regex> = LazyLock::new(|| regex(r"\b(20\d{2})\b"));
static CALL_TAG: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?is)<tool_call>\s*(.*?)\s*</tool_call>"));
static JSON_FENCE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?is)^```(?:json)?\s*(.*?)\s*```$"));
static WEB_URL: LazyLock<Regex> = LazyLock::new(|| regex(r#"(?i)https?://[^\s<>"'\)\]]+"#));
static ASKS_SEARCH: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:search\s+the\s+web|web\s+search|look\s+up\b.{0,40}\b(?:web|online|internet)",
        r"|from\s+the\s+web|search\s+online)\b",
    ))
});
static ASKS_PAGE: LazyLock<Regex> = LazyLock::new(|| {
    regex(r"(?i)\b(?:open|browse|visit|navigate\s+to|load|launch)\b.{0,60}https?://")
});
static ASKS_URI: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)\b(?:open|browse|visit|navigate\s+to|load|launch|start|run)\b.{0,80}",
        r#"([a-zA-Z][a-zA-Z0-9+.-]{1,24}://[^\s<>"'\)\]]+)"#,
    ))
});

/// Tool calls a small model wrote as plain JSON text, made real calls. Only when the text is nothing else and every
/// object names one of `tools`; otherwise the message is returned as it is.
pub(super) fn salvage_inline_calls(mut message: Value, tools: &[Value], chat_id: &str) -> Value {
    let calls = if py::truthy(&message["tool_calls"]) {
        None
    } else {
        inline_calls(text_of(&message, "content").trim(), tools)
    };
    let Some(calls) = calls.filter(|calls| !calls.is_empty()) else {
        return message;
    };
    let names: Vec<&str> = calls.iter().map(|(name, _)| name.as_str()).collect();
    crate::info!(
        "client-tools: salvaged {} inline JSON tool call(s): {}",
        calls.len(),
        names.join(", ")
    );
    message["content"] = "".into();
    message["tool_calls"] = calls
        .into_iter()
        .enumerate()
        .map(|(at, (name, arguments))| {
            json!({"id": format!("call_{chat_id}_{at}"), "type": "function",
                   "function": {"name": name, "arguments": arguments}})
        })
        .collect();
    message
}

/// (name, arguments text) of every call in `text`, or None when any of it is something else.
fn inline_calls(text: &str, tools: &[Value]) -> Option<Vec<(String, String)>> {
    let schemas: HashMap<String, &Value> = tools
        .iter()
        .map(|tool| (tool_name(tool), &tool["function"]["parameters"]))
        .filter(|(name, _)| !name.is_empty())
        .collect();
    let mut blobs: Vec<&str> = CALL_TAG
        .captures_iter(text)
        .filter_map(|found| found.get(1))
        .map(|blob| blob.as_str())
        .collect();
    if blobs.is_empty() {
        let fenced = JSON_FENCE.captures(text).and_then(|found| found.get(1));
        let whole = fenced.map_or(text, |inner| inner.as_str().trim());
        if !whole.starts_with(['{', '[']) {
            return None;
        }
        blobs.push(whole);
    } else if !CALL_TAG.replace_all(text, "").trim().is_empty() {
        return None;
    }
    let mut calls = Vec::new();
    for blob in blobs {
        let items = match serde_json::from_str(blob).ok()? {
            Value::Array(items) if items.is_empty() => return None,
            Value::Array(items) => items,
            one => vec![one],
        };
        for item in items {
            let name = item["name"].as_str()?;
            let schema = schemas.get(name)?;
            let mut arguments = match &item["arguments"] {
                Value::String(text) => serde_json::from_str(text).ok()?,
                Value::Object(arguments) => arguments.clone(),
                _ => return None,
            };
            // Some models drop the underscores of a `__labels__` argument.
            let wants = |key: &str| schema["properties"].get(key).is_some();
            if wants("__labels__")
                && !wants("labels")
                && !arguments.contains_key("__labels__")
                && arguments.get("labels").is_some_and(Value::is_object)
            {
                if let Some(labels) = arguments.shift_remove("labels") {
                    arguments.insert("__labels__".into(), labels);
                }
            }
            calls.push((name.to_owned(), py::dumps_utf8(&arguments.into())));
        }
    }
    Some(calls)
}

/// The text of a user message; None when its content is neither text nor parts.
fn user_text(message: &Value) -> Option<String> {
    match &message["content"] {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter(|part| part["type"] == "text")
                .map(|part| text_of(part, "text"))
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    }
}

/// Put this year into a `web_search` for something recent when the model wrote a past year the user never named.
pub(super) fn refresh_search_year(mut message: Value, messages: &[Value], year: i32) -> Value {
    let asked: Vec<String> = messages
        .iter()
        .filter(|m| has_role(m, &["user"]))
        .filter_map(user_text)
        .collect();
    if !asked.last().is_some_and(|text| RECENT.is_match(text)) {
        return message;
    }
    let asked = asked.join("\n");
    let named: HashSet<&str> = YEAR.find_iter(&asked).map(|found| found.as_str()).collect();
    let calls = message.get_mut("tool_calls").and_then(Value::as_array_mut);
    for call in calls.into_iter().flatten() {
        if call["function"]["name"] != "web_search" {
            continue;
        }
        let mut arguments = match &call["function"]["arguments"] {
            Value::String(text) => serde_json::from_str(text).unwrap_or_default(),
            other => other.clone(),
        };
        let Some(query) = arguments["query"].as_str().map(str::to_owned) else {
            continue;
        };
        let fixed = YEAR.replace_all(&query, |found: &Captures| {
            let stale = !named.contains(&found[0])
                && found[0]
                    .parse()
                    .is_ok_and(|old: i32| (2020..year).contains(&old));
            if stale {
                year.to_string()
            } else {
                found[0].to_owned()
            }
        });
        if fixed != query {
            crate::info!(
                "client-tools: rewrote stale web_search year {} -> {}",
                py::repr_str(&query),
                py::repr_str(&fixed)
            );
            arguments["query"] = fixed.into();
            call["function"]["arguments"] = py::dumps_utf8(&arguments).into();
        }
    }
    message
}

// ---- what the turn has done so far -----------------------------------------------------------------

/// The last user message's text and the messages after it.
fn last_turn(messages: &[Value]) -> Option<(String, &[Value])> {
    let last = messages.iter().rposition(|m| has_role(m, &["user"]))?;
    let asked = messages[..=last]
        .iter()
        .rev()
        .filter(|m| has_role(m, &["user"]));
    let text = asked.filter_map(user_text).next().unwrap_or_default();
    Some((text, &messages[last + 1..]))
}

/// The names of the tools a message calls, in lower case, with the call ids.
fn called(message: &Value) -> impl Iterator<Item = (String, String)> + '_ {
    let calls = if has_role(message, &["assistant"]) {
        rows(&message["tool_calls"])
    } else {
        &[]
    };
    calls.iter().filter_map(|call| {
        let name = text_of(&call["function"], "name").trim().to_lowercase();
        (!name.is_empty()).then(|| (text_of(call, "id"), name))
    })
}

/// A tool the user plainly asked for that has not been called in this turn, with the instruction that asks for it.
pub(super) fn missing_tool(messages: &[Value], tools: &[Value]) -> Option<(&'static str, String)> {
    let names: HashSet<String> = tools
        .iter()
        .map(|tool| tool_name(tool).trim().to_owned())
        .collect();
    let (asked, since) = last_turn(messages)?;
    if asked.trim().is_empty() {
        return None;
    }
    let mut done: HashSet<String> = since
        .iter()
        .flat_map(called)
        .map(|(_, name)| name)
        .collect();
    let results = since.iter().filter(|m| has_role(m, &["tool"]));
    done.extend(results.map(|m| text_of(m, "name").trim().to_lowercase()));
    let undone = |tools: &[&str]| !tools.iter().any(|tool| done.contains(*tool));

    if names.contains("web_search")
        && undone(&[
            "web_search",
            "fetch_page",
            "mios_native_web_search",
            "mios_native_fetch_page",
        ])
        && (ASKS_SEARCH.is_match(&asked) || enrich::routed_domain().as_deref() == Some("web"))
    {
        let text = "The user explicitly requested live web information that has NOT been searched yet. Call \
                    `web_search` right now with a concise query using the live current year; do NOT answer from \
                    memory or claim search was unnecessary.";
        return Some(("web_search", text.into()));
    }
    let end = [',', '.', ';', ':'];
    if names.contains("open_url")
        && undone(&["open_url", "mios_native_open_url"])
        && ASKS_PAGE.is_match(&asked)
    {
        let url = WEB_URL
            .find(&asked)
            .map_or("", |url| url.as_str().trim_end_matches(end));
        if !url.is_empty() {
            let text = format!(
                "The user asked to open {url} in their browser, and `open_url` has NOT been called yet. Call \
                 `open_url(url={})` now — NEVER claim a URL was opened without calling `open_url`.",
                py::repr_str(url)
            );
            return Some(("open_url", text));
        }
    }
    if !undone(&[
        "open_app",
        "launch_windows_app",
        "launch_app",
        "open_url",
        "mios_native_open_app",
        "mios_native_launch_windows_app",
        "mios_native_open_url",
    ]) {
        return None;
    }
    let uri = ASKS_URI
        .captures(&asked)?
        .get(1)?
        .as_str()
        .trim_end_matches(end);
    let scheme = uri.to_lowercase();
    if scheme.starts_with("http://") || scheme.starts_with("https://") {
        return None;
    }
    let tool = ["open_app", "launch_windows_app", "launch_app", "open_url"]
        .into_iter()
        .find(|tool| names.contains(*tool))?;
    let argument = if tool == "open_url" { "url" } else { "name" };
    let text = format!(
        "The user asked to launch protocol URI {uri}, and `{tool}` has NOT been called yet. Call \
         `{tool}({argument}={})` now — NEVER run scheme:// URIs in run_command or claim open_app requires an \
         already-open window.",
        py::repr_str(uri)
    );
    Some((tool, text))
}

pub(super) struct Evidence {
    /// Some of it came from the web.
    pub web: bool,
    /// Today's date, the question and every tool result.
    pub corpus: String,
}

/// What the tools returned since the last user message, or None when they returned nothing.
pub(super) fn tool_evidence(messages: &[Value]) -> Option<Evidence> {
    let (asked, since) = last_turn(messages)?;
    let today = Local::now().format("%Y-%m-%d %B %d, %Y %A %Y").to_string();
    let (mut names, mut web, mut texts) = (HashMap::new(), false, vec![today, asked]);
    for message in since {
        names.extend(called(message).filter(|(id, _)| !id.is_empty()));
        if !has_role(message, &["tool"]) {
            continue;
        }
        let mut name = text_of(message, "name");
        if name.is_empty() {
            let id = text_of(message, "tool_call_id");
            name = names.get(&id).cloned().unwrap_or_default();
        }
        let name = name.trim().to_lowercase();
        let content = text_of(message, "content");
        web |= WEB_TOOLS.contains(&name.as_str())
            || WEB_TOOLS[..4].iter().any(|tool| name.ends_with(tool))
            || content.contains("\"results\":") && content.contains("\"url\":");
        if !content.trim().is_empty() {
            texts.push(content);
        }
    }
    (texts.len() > 2).then(|| Evidence {
        web,
        corpus: texts.join("\n\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Value {
        json!({"role": "assistant", "content": text})
    }

    #[test]
    fn only_text_that_is_nothing_but_advertised_calls_becomes_a_call() {
        let tools = [
            json!({"type": "function", "function": {"name": "launch_app", "parameters": {
            "properties": {"name": {"type": "string"}, "__labels__": {"type": "object"}}}}}),
        ];
        let call = r#"{"name": "launch_app", "arguments": {"labels": {"running": "Launching"}, "name": "demo"}}"#;
        for text in [
            call.to_owned(),
            format!("```json\n{call}\n```"),
            format!("<tool_call>{call}</tool_call>"),
        ] {
            let made = salvage_inline_calls(said(&text), &tools, "s");
            assert_eq!(made["content"], "");
            assert_eq!(
                made["tool_calls"],
                json!([{"id": "call_s_0", "type": "function", "function": {"name": "launch_app",
                        "arguments": r#"{"name": "demo", "__labels__": {"running": "Launching"}}"#}}])
            );
        }
        for text in [
            r#"{"name": "evil_tool", "arguments": {"x": 1}}"#,
            &format!("Sure, for example: {call}"),
            &format!("<tool_call>{call}</tool_call> done"),
            r#"[{"name": "launch_app", "arguments": {}}, 3]"#,
            "[]",
        ] {
            assert_eq!(salvage_inline_calls(said(text), &tools, "s"), said(text));
        }
    }

    #[test]
    fn a_past_year_nobody_named_becomes_this_year() {
        let search = json!({"tool_calls": [{"function": {"name": "web_search",
                                                         "arguments": "{\"query\": \"latest games 2024\"}"}}]});
        let asked =
            |text: &str| vec![json!({"role": "user", "content": [{"type": "text", "text": text}]})];
        let fixed = refresh_search_year(search.clone(), &asked("the latest games"), 2026);
        assert_eq!(
            fixed["tool_calls"][0]["function"]["arguments"],
            "{\"query\": \"latest games 2026\"}"
        );
        for text in ["the latest reviews of 2024 games", "good games"] {
            assert_eq!(
                refresh_search_year(search.clone(), &asked(text), 2026),
                search
            );
        }
    }

    #[test]
    fn a_tool_the_user_asked_for_is_missed_until_it_is_called() {
        let tools: Vec<Value> = ["web_search", "open_url", "open_app"]
            .iter()
            .map(|name| json!({"type": "function", "function": {"name": name}}))
            .collect();
        let user = |text: &str| json!({"role": "user", "content": text});
        let missed = |messages: &[Value]| missing_tool(messages, &tools).map(|(tool, _)| tool);
        let search = user("Search the web for latest 2026 realistic games");
        let call = json!({"role": "assistant", "tool_calls": [{"id": "1", "function": {"name": "Web_Search"}}]});
        assert_eq!(missed(std::slice::from_ref(&search)), Some("web_search"));
        assert_eq!(missed(&[search, call]), None);
        assert_eq!(
            missed(&[user("Open https://www.beamng.com in my browser")]),
            Some("open_url")
        );
        assert_eq!(missed(&[user("What is 2 + 2?")]), None);
        assert_eq!(
            missed(&[user("Launch customproto://launch/999")]),
            Some("open_app")
        );
    }
}
