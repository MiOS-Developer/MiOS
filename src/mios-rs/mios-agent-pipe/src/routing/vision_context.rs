// AI-hint: Fits a caller's messages and tools into the tool backend's context window, and finds the media URL in a page's HTML.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision_context.py, src/mios-rs/mios-agent-pipe/src/routing/vision.rs, src/mios-rs/mios-agent-pipe/src/context/compact.rs
use crate::{
    app::{App, Part},
    context::{
        compact::plan_compaction,
        tokenize::{count_messages, count_text, truncate_to_tokens},
    },
    http,
    kernel::config::{env_set, toml_section},
    py,
    routing::chat_history::cap_tool_outputs,
};
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

const ELIDED_TOOL_RESULT: &str = "[tool result elided to fit context budget]";
const ELIDED_IMAGE: &str = "[image omitted to fit context budget]";
const TRUNC_MARKER: &str = "\n[...truncated to fit context budget...]";
const DEFAULT_TOOL_CTX: i64 = 32768;
const TOOL_CTX_ENV: &str = "MIOS_AGENT_PIPE_TOOL_CTX";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|why| unreachable!("a fixed pattern: {why}"))
}

/// The context size each tool backend reported, by normalized URL.
#[derive(Default)]
pub struct BackendCtxCache(pub Mutex<HashMap<String, i64>>);

impl Part for BackendCtxCache {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

fn norm_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_lowercase()
}

fn cached_ctx(app: &Arc<App>, url: &str) -> Option<i64> {
    let cache = app.part::<BackendCtxCache>();
    let sizes = cache.0.lock().unwrap_or_else(PoisonError::into_inner);
    sizes.get(&norm_url(url)).copied()
}

/// Remember the observed context size of a tool backend; sizes under 2048 are ignored.
pub fn record_backend_ctx(app: &Arc<App>, url: &str, n_ctx: i64) {
    let key = norm_url(url);
    if key.is_empty() || n_ctx < 2048 {
        return;
    }
    let cache = app.part::<BackendCtxCache>();
    let old = cache
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.clone(), n_ctx);
    if old != Some(n_ctx) {
        crate::info!("context budget: recorded live backend n_ctx={n_ctx} for {key}");
    }
}

/// (request tokens, context size) from a backend's context-overflow error body.
pub fn parse_ctx_overflow_error(text: &str) -> Option<(i64, i64)> {
    static OVERFLOW: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?i)request\s*\(\s*(\d+)\s*tokens?\s*\)\s*exceeds\s*(?:the\s*)?available\s*context\s*size\s*\(\s*(\d+)\s*tokens?\s*\)",
        )
    });
    static LIMIT: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?i)(?:maximum\s*context\s*length\s*is|context\s*(?:size|window|length)\s*(?:is|of|:)?)\s*(\d+)\s*tokens?",
        )
    });
    if let Some(found) = OVERFLOW.captures(text) {
        return Some((found[1].parse().ok()?, found[2].parse().ok()?));
    }
    let limit: i64 = LIMIT.captures(text)?[1].parse().ok()?;
    Some((limit.checked_add(1024)?, limit))
}

/// The configured context window of the client-tools lane.
pub fn tool_ctx(app: &Arc<App>) -> i64 {
    env_set(app, TOOL_CTX_ENV)
        .and_then(|text| py::int(&Value::String(text)))
        .filter(|size| *size > 0)
        .unwrap_or(DEFAULT_TOOL_CTX)
}

/// The smallest plausible size among the memory limit and the heavy lane's configured context.
fn ssot_tool_ctx(app: &Arc<App>) -> Option<i64> {
    // `int(table.get(key) or 0)`; None where that raises, which ends the search.
    let read = |table: &str, key: &str| {
        let value = &toml_section(app, table)[key];
        if py::truthy(value) {
            py::int(value)
        } else {
            Some(0)
        }
    };
    let env = env_set(app, "MIOS_MEMORY_N_CTX")
        .and_then(|text| py::int(&Value::String(text)))
        .filter(|size| *size >= 8192);
    let heavy = read("llamacpp", "heavy_context");
    let memory = heavy.and_then(|_| read("memory", "n_ctx"));
    [
        env,
        heavy.filter(|size| (4096..=65536).contains(size)),
        memory.filter(|size| *size >= 16384),
    ]
    .into_iter()
    .flatten()
    .min()
}

/// The context size to aim for at `url` ("" for no particular backend).
pub fn effective_tool_ctx(app: &Arc<App>, url: &str) -> i64 {
    let cached = cached_ctx(app, url).filter(|size| *size >= 2048);
    if env_set(app, TOOL_CTX_ENV).is_some() {
        let base = tool_ctx(app);
        return cached.map_or(base, |size| size.min(base));
    }
    cached
        .or_else(|| ssot_tool_ctx(app))
        .unwrap_or_else(|| tool_ctx(app))
}

/// Ask `{url}/models` once for its context size; a failed probe gives `effective_tool_ctx`.
pub fn probe_backend_ctx<'a>(app: &'a Arc<App>, url: &'a str) -> BoxFuture<'a, i64> {
    Box::pin(async move {
        let key = norm_url(url);
        if key.is_empty() {
            return tool_ctx(app);
        }
        if cached_ctx(app, url).is_none() && !key.contains(".invalid") {
            if let Some(size) = reported_ctx(url).await {
                record_backend_ctx(app, url, size);
            }
        }
        effective_tool_ctx(app, url)
    })
}

async fn reported_ctx(url: &str) -> Option<i64> {
    let models = format!("{}/models", url.trim_end_matches('/'));
    let reply = http::get(models).timeout(2.0).send().await.ok()?;
    if reply.status != 200 {
        return None;
    }
    let body = reply.json().await.ok()?;
    let size = body["data"].as_array()?.iter().find_map(|item| {
        [
            &item["meta"]["n_ctx"],
            &item["context_length"],
            &item["context_window"],
        ]
        .into_iter()
        .find(|size| py::truthy(size))
    })?;
    py::int(size)
}

// ---- messages ----------------------------------------------------------------------------------

fn is_rule(message: &Value) -> bool {
    message["role"] == "system" || message["role"] == "developer"
}

fn is_tool_result(message: &Value) -> bool {
    message["role"] == "tool" || message["role"] == "function"
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn last_user(messages: &[Value]) -> Option<usize> {
    messages.iter().rposition(|m| m["role"] == "user")
}

/// Make the sequence valid again after messages were dropped: every tool call keeps its result and every result its
/// call, the first turn is the user's, and plain turns of one role in a row become one.
fn repair_message_shape(messages: Vec<Value>) -> Vec<Value> {
    let answered: HashSet<Value> = messages
        .iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["tool_call_id"].clone())
        .collect();
    let mut open: HashSet<Value> = HashSet::new();
    let (mut head, mut body): (Vec<Value>, Vec<Value>) = Default::default();
    for mut message in messages.into_iter().filter(Value::is_object) {
        if message["role"] == "assistant" && py::truthy(&message["tool_calls"]) {
            let calls: Vec<Value> = rows(&message["tool_calls"])
                .iter()
                .filter(|call| call.is_object() && answered.contains(&call["id"]))
                .cloned()
                .collect();
            open = calls.iter().map(|call| call["id"].clone()).collect();
            if !calls.is_empty() {
                message["tool_calls"] = calls.into();
            } else {
                if !py::truthy(&message["content"]) {
                    continue;
                }
                if let Some(fields) = message.as_object_mut() {
                    fields.shift_remove("tool_calls");
                }
            }
        } else if message["role"] == "tool" {
            if !open.contains(&message["tool_call_id"]) {
                continue;
            }
        } else if message["role"] == "user" || is_rule(&message) {
            open.clear();
        }
        if is_rule(&message) {
            head.push(message);
        } else if !body.is_empty() || message["role"] == "user" {
            merge_into(&mut body, message);
        }
    }
    head.append(&mut body);
    head
}

/// Append `message`, or join it to the last one when both are plain turns of the same role.
fn merge_into(body: &mut Vec<Value>, message: Value) {
    let plain = |m: &Value| {
        (m["role"] == "user" || m["role"] == "assistant") && !py::truthy(&m["tool_calls"])
    };
    let Some(last) = body
        .last_mut()
        .filter(|last| plain(last) && plain(&message) && last["role"] == message["role"])
    else {
        body.push(message);
        return;
    };
    let (a, b) = (&last["content"], &message["content"]);
    let joined = if a.is_array() || b.is_array() {
        let parts = |content: &Value| match content {
            Value::Array(parts) => parts.clone(),
            text if py::truthy(text) => vec![json!({"type": "text", "text": text})],
            _ => Vec::new(),
        };
        Value::from([parts(a), parts(b)].concat())
    } else {
        let texts: Vec<String> = [a, b]
            .into_iter()
            .filter(|text| py::truthy(text))
            .map(py::str)
            .collect();
        Value::from(texts.join("\n\n"))
    };
    last["content"] = joined;
}

/// Replace the tool calls and results of earlier user turns by one line that names the tools.
fn collapse_prior_tool_turns(messages: Vec<Value>) -> Vec<Value> {
    let Some(at) = last_user(&messages).filter(|at| *at > 0) else {
        return messages;
    };
    let mut prior = messages;
    let current = prior.split_off(at);
    let mut out: Vec<Value> = Vec::new();
    let mut used: Vec<String> = Vec::new();
    let note = |used: &mut Vec<String>, label: &str| {
        let names = std::mem::take(used);
        format!("[{label}: {}]", names[..names.len().min(6)].join(", "))
    };
    for mut message in prior {
        let assistant = message["role"] == "assistant";
        if assistant && py::truthy(&message["tool_calls"]) {
            for call in rows(&message["tool_calls"]) {
                let name = tool_name(call);
                if !name.is_empty() && !used.contains(&name) {
                    used.push(name);
                }
            }
            let prose = py::str_or_empty(&message["content"]);
            if !prose.trim().is_empty() {
                out.push(json!({"role": "assistant", "content": prose.trim()}));
            }
            continue;
        }
        if is_tool_result(&message) {
            let name = py::str_or_empty(&message["name"]).trim().to_owned();
            if !name.is_empty() && !used.contains(&name) {
                used.push(name);
            }
            continue;
        }
        if !used.is_empty() && assistant {
            let tag = note(&mut used, "Prior tools used");
            if let Some(text) = message["content"].as_str() {
                message["content"] = format!("{tag}\n{text}").into();
            }
        } else if !used.is_empty() && message["role"] == "user" {
            out.push(json!({"role": "assistant", "content": note(&mut used, "Tools executed")}));
        }
        out.push(message);
    }
    if !used.is_empty() {
        out.push(json!({"role": "assistant", "content": note(&mut used, "Tools executed")}));
    }
    out.extend(current);
    repair_message_shape(out)
}

/// Blank the tool results that more than one assistant turn follows. The message stays, so that its call keeps an answer.
fn elide_stale_tool_results(messages: &mut [Value]) {
    let mut turns = 0;
    for message in messages.iter_mut().rev() {
        if message["role"] == "assistant" {
            turns += 1;
        }
        if is_tool_result(message) && turns > 1 {
            message["content"] = ELIDED_TOOL_RESULT.into();
        }
    }
}

// ---- sizes -------------------------------------------------------------------------------------

fn text_tokens(app: &Arc<App>, text: &Value) -> i64 {
    count_text(app, &py::str_or_empty(text))
}

fn content_tokens(app: &Arc<App>, content: &Value) -> i64 {
    match content {
        Value::Array(parts) => parts_tokens(app, parts),
        text => text_tokens(app, text),
    }
}

fn parts_tokens(app: &Arc<App>, parts: &[Value]) -> i64 {
    parts
        .iter()
        .filter(|part| part.is_object())
        .map(|part| {
            if part["type"] == "text" {
                text_tokens(app, &part["text"])
            } else {
                count_text(app, &py::dumps(part))
            }
        })
        .sum()
}

fn truncate_text(app: &Arc<App>, text: &str, max: i64) -> String {
    if count_text(app, text) <= max {
        return text.to_owned();
    }
    let keep = (max - count_text(app, TRUNC_MARKER)).max(10);
    truncate_to_tokens(app, text, keep) + TRUNC_MARKER
}

/// Cut content to about `max` tokens. A list of parts stays one: images become a placeholder, then the largest texts
/// are cut.
fn truncate_content(app: &Arc<App>, content: &Value, max: i64) -> Value {
    let Some(parts) = content.as_array() else {
        return truncate_text(app, &py::str_or_empty(content), max).into();
    };
    let mut parts: Vec<Value> = parts
        .iter()
        .filter(|part| part.is_object())
        .map(|part| {
            if part["type"].is_null() || part["type"] == "text" {
                part.clone()
            } else {
                json!({"type": "text", "text": ELIDED_IMAGE})
            }
        })
        .collect();
    loop {
        let excess = parts_tokens(app, &parts) - max;
        let largest = parts
            .iter()
            .enumerate()
            .filter(|(_, part)| part["type"] == "text")
            .map(|(at, part)| (text_tokens(app, &part["text"]), at))
            .max();
        let Some((tokens, at)) = largest.filter(|(tokens, _)| excess > 0 && *tokens > 20) else {
            break;
        };
        let text = py::str_or_empty(&parts[at]["text"]);
        parts[at]["text"] = truncate_text(app, &text, (tokens - excess).max(10)).into();
        if text_tokens(app, &parts[at]["text"]) >= tokens {
            break;
        }
    }
    parts.into()
}

/// A tool definition with a short description and none on its parameters.
fn compact_tool_schema(app: &Arc<App>, tool: &Value) -> Value {
    fn strip(node: &Value) -> Value {
        match node {
            Value::Object(fields) => fields
                .iter()
                .filter(|(key, _)| {
                    !["description", "examples", "example", "title"].contains(&key.as_str())
                })
                .map(|(key, value)| (key.clone(), strip(value)))
                .collect(),
            Value::Array(items) => items.iter().map(strip).collect(),
            other => other.clone(),
        }
    }
    let mut tool = tool.clone();
    if py::truthy(&tool["function"]) {
        let function = &mut tool["function"];
        if py::truthy(&function["description"]) {
            function["description"] =
                truncate_text(app, &py::str(&function["description"]), 48).into();
        }
        if function["parameters"].is_object() {
            function["parameters"] = strip(&function["parameters"]);
        }
    }
    tool
}

/// The name in a tool definition, a tool call or a `tool_choice`; "" when it has none.
fn tool_name(tool: &Value) -> String {
    [&tool["function"]["name"], &tool["name"]]
        .into_iter()
        .find(|name| py::truthy(name))
        .map_or_else(String::new, py::str)
}

/// The forced tool, then the others in the caller's order while they fit.
fn budget_tools(app: &Arc<App>, mut tools: Vec<Value>, budget: i64, forced: &str) -> Vec<Value> {
    let is_forced = |tool: &Value| !forced.is_empty() && tool_name(tool) == forced;
    tools.sort_by_key(|tool| !is_forced(tool));
    let (mut kept, mut used) = (Vec::new(), 0);
    for tool in tools {
        let cost = tool_tokens(app, std::slice::from_ref(&tool));
        if !kept.is_empty() && used + cost > budget && tool_name(&tool) != forced {
            continue;
        }
        used += cost;
        kept.push(tool);
    }
    kept
}

fn tool_tokens(app: &Arc<App>, tools: &[Value]) -> i64 {
    count_messages(app, &[], Some(&Value::from(tools)))
}

/// A cautious count of the prompt: chat templates write tools about 15% longer than their JSON, and frame every message.
fn estimate(app: &Arc<App>, messages: &[Value], tools: &[Value], overhead: i64) -> i64 {
    count_messages(app, messages, None)
        + (tool_tokens(app, tools) as f64 * 1.15) as i64
        + messages.len() as i64 * 6
        + overhead.max(0)
}

/// The request pruned to fit `max_ctx`, with `max_tokens` clamped. `extra_overhead` is normally 0.
/// Err when the request's `max_tokens` is not a number.
///
/// Each step runs only while the prompt is still too long: shorten huge tool results and schemas, collapse the tool
/// traces of earlier turns, blank stale results, drop middle turns, drop tools, then cut the largest messages.
pub fn prune_request_to_context_budget(
    app: &Arc<App>,
    mut req: Value,
    max_ctx: i64,
    extra_overhead: i64,
) -> Result<Value, String> {
    let Some(fields) = req.as_object_mut() else {
        return Err("the request is not an object".into());
    };
    let objects = |value: Option<&Value>| -> Option<Vec<Value>> {
        let rows = value?.as_array()?.iter();
        Some(rows.filter(|row| row.is_object()).cloned().collect())
    };
    let mut messages = objects(fields.get("messages")).unwrap_or_default();
    let choice = fields.get("tool_choice").cloned().unwrap_or_default();
    if py::str_or_empty(&choice).trim().to_lowercase() == "none" {
        fields.shift_remove("tools");
        fields.shift_remove("tool_choice");
    }
    let given = objects(fields.get("tools"));
    let has_tools = given.is_some();
    let mut tools = given.unwrap_or_default();
    let est = |messages: &[Value], tools: &[Value]| estimate(app, messages, tools, extra_overhead);
    let tools_est = |tools: &[Value]| if tools.is_empty() { 0 } else { est(&[], tools) };
    let compact = |tools: &[Value]| -> Vec<Value> {
        tools.iter().map(|t| compact_tool_schema(app, t)).collect()
    };

    let wanted = match fields.get("max_tokens") {
        Some(value) if py::truthy(value) => py::int(value).ok_or("max_tokens is not a number")?,
        _ => 0,
    };
    let reserve = wanted.max(1024).min((max_ctx / 8).max(1024));
    let target = (max_ctx - 1024 - reserve).max(1024);

    messages = cap_tool_outputs(messages, 6000);
    if tool_tokens(app, &tools) > (max_ctx as f64 * 0.35) as i64 {
        tools = compact(&tools);
    }
    let mut size = est(&messages, &tools);

    let earlier_results = messages[..last_user(&messages).unwrap_or(0)]
        .iter()
        .filter(|m| is_tool_result(m))
        .count();
    if size > (target as f64 * 0.65) as i64 || earlier_results >= 3 {
        messages = collapse_prior_tool_turns(messages);
        size = est(&messages, &tools);
    }
    if size > target {
        elide_stale_tool_results(&mut messages);
        messages = cap_tool_outputs(messages, 3000);
        size = est(&messages, &tools);
    }
    if size > target {
        let plan = plan_compaction(app, &messages, (target - tools_est(&tools)).max(512), 4);
        if plan.needed && !plan.to_keep.is_empty() {
            messages = repair_message_shape(plan.to_keep);
            size = est(&messages, &tools);
        }
    }
    if size > target && !tools.is_empty() {
        let budget = target / 2;
        if tools_est(&tools) > budget {
            tools = compact(&tools);
        }
        if tools_est(&tools) > budget {
            let before = tools.len();
            // Only a `tool_choice` object names a tool to keep.
            tools = budget_tools(app, tools, budget, &tool_name(&choice));
            crate::warning!(
                "context budget: kept {} of {before} caller tools",
                tools.len()
            );
        }
        size = est(&messages, &tools);
    }
    if size > target {
        let room = (target - tools_est(&tools)).max(256);
        for message in &mut messages {
            let content = &message["content"];
            if py::truthy(content) && content_tokens(app, content) > room {
                message["content"] = truncate_content(app, content, room);
            }
        }
        size = est(&messages, &tools);
    }
    let latest = last_user(&messages);
    for _ in 0..64 {
        if size <= target {
            break;
        }
        let sizes: Vec<(i64, usize)> = messages
            .iter()
            .enumerate()
            .filter(|(_, m)| py::truthy(&m["content"]))
            .map(|(at, m)| (content_tokens(app, &m["content"]), at))
            .collect();
        // Older turns first, then the latest user message, then the system prompt.
        let turns = || sizes.iter().filter(|(_, at)| !is_rule(&messages[*at]));
        let largest = turns()
            .filter(|(_, at)| Some(*at) != latest)
            .max()
            .filter(|(tokens, _)| *tokens >= 50)
            .or_else(|| turns().max().filter(|(tokens, _)| *tokens >= 50))
            .or_else(|| sizes.iter().max());
        let Some(&(tokens, at)) = largest.filter(|(tokens, _)| *tokens > 25) else {
            break;
        };
        let room = (tokens - (size - target + 64)).max(25);
        messages[at]["content"] = truncate_content(app, &messages[at]["content"], room);
        let now = est(&messages, &tools);
        if now >= size {
            break;
        }
        size = now;
    }

    messages = repair_message_shape(messages);
    size = est(&messages, &tools);
    fields.insert("messages".into(), messages.into());
    if !tools.is_empty() {
        fields.insert("tools".into(), tools.into());
    } else if has_tools {
        fields.shift_remove("tools");
        fields.shift_remove("tool_choice");
    }
    let mut cap = max_ctx - size - 1024;
    if cap < 64 {
        cap = (max_ctx - size - 256).max(64);
        crate::warning!("context budget: prompt ~{size} leaves {cap} tokens of {max_ctx}");
    }
    if wanted <= 0 || wanted > cap {
        fields.insert("max_tokens".into(), cap.into());
    }
    Ok(req)
}

/// The first media URL in a page's metadata (JSON-LD contentUrl, og:image, og:video, twitter:image).
pub fn resolve_media_url_from_html(html: &str) -> Option<String> {
    static CONTENT_URL: LazyLock<Regex> = LazyLock::new(|| {
        regex(r#"(?i)"contentUrl"\s*:\s*("[^"]+\.(?:gif|mp4|webp|png|jpe?g)[^"]*")"#)
    });
    static META: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
            "og:image",
            "og:video:secure_url",
            "og:video",
            "twitter:image",
        ]
        .map(|name| {
            regex(&format!(
                r#"(?i)<meta[^>]+(?:property|name)=["']{name}["'][^>]+content=["']([^"']+)["']"#
            ))
        })
    });
    if let Some(found) = CONTENT_URL.captures(html) {
        let quoted = &found[1];
        return Some(
            serde_json::from_str(quoted).unwrap_or_else(|_| quoted.trim_matches('"').to_owned()),
        );
    }
    META.iter()
        .find_map(|meta| Some(meta.captures(html)?[1].to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn app(toml: &str, env: &[(&str, &str)]) -> Arc<App> {
        let env = [&[("MIOS_TOKENIZER_BACKEND", "heuristic")], env].concat();
        App::for_test(toml, &env)
    }

    fn tool(n: usize) -> Value {
        json!({"type": "function", "function": {"name": format!("f{n}"), "description": "does things ".repeat(40),
            "parameters": {"type": "object", "title": "T",
                           "properties": {"q": {"type": "string", "description": "a long text ".repeat(30)}}}}})
    }

    /// Six turns with tool calls, then one with an image, an unanswered call and a huge result.
    fn long_request() -> Value {
        let call = |id: &str, name: &str| json!({"id": id, "type": "function", "function": {"name": name, "arguments": "{}"}});
        let mut messages = vec![json!({"role": "system", "content": "You are MiOS."})];
        for i in 0..6 {
            let id = format!("c{i}");
            let look = (i % 2 == 0).then(|| format!("look {i}"));
            messages.extend([
                json!({"role": "user", "content": format!("q{i} {}", "x".repeat(900))}),
                json!({"role": "assistant", "content": look, "tool_calls": [call(&id, &format!("f{i}"))]}),
                json!({"role": "tool", "tool_call_id": id, "content": "r".repeat(7000)}),
                json!({"role": "assistant", "content": format!("a{i} é {}", "y".repeat(2500))}),
            ]);
        }
        messages.extend([
            json!({"role": "user", "content": [
                {"type": "image_url", "image_url": {"url": format!("data:{}", "i".repeat(3000))}},
                {"type": "text", "text": "last ".repeat(600)}]}),
            json!({"role": "assistant", "tool_calls": [
                {"id": "z", "function": {"name": "f9", "arguments": "{}"}},
                {"id": "lost", "function": {"name": "f8", "arguments": "{}"}}]}),
            json!({"role": "tool", "tool_call_id": "z", "content": "z".repeat(9000)}),
        ]);
        json!({"messages": messages, "tools": (0..12).map(tool).collect::<Vec<_>>(),
               "tool_choice": {"type": "function", "function": {"name": "f9"}}, "max_tokens": 4096})
    }

    /// Long turns that need no tools, then a short question.
    fn long_talk() -> Value {
        let say = |role: &str, text: &str, letter: &str, n: usize| json!({"role": role, "content": text.to_owned() + &letter.repeat(n)});
        let mut messages = vec![say("system", "You are MiOS agent system prompt.", "", 0)];
        for i in 0..10 {
            messages.push(say("user", &format!("User question {i}: "), "x", 15000));
            messages.push(say(
                "assistant",
                &format!("Assistant response {i}: "),
                "y",
                15000,
            ));
        }
        messages.extend([
            say("tool", "tool result: ", "z", 10000),
            say("assistant", "Assistant final: ", "w", 5000),
            say("user", "Current urgent user question", "", 0),
        ]);
        json!({"messages": messages,
               "tools": [{"type": "function", "function": {"name": "f1", "description": "func 1"}}],
               "max_tokens": 4096})
    }

    fn one_long_question() -> Value {
        json!({"messages": [{"role": "system", "content": "sys"}, {"role": "user", "content": "u".repeat(150_000)}],
               "tools": [{"type": "function", "function": {"name": "t1"}}], "tool_choice": "auto"})
    }

    fn ask(text: String) -> Value {
        json!({"role": "user", "content": text})
    }

    fn hundred_turns() -> Value {
        let say = |text: String| json!({"role": "assistant", "content": text});
        let mut messages =
            vec![json!({"role": "system", "content": "You are the canonical MiOS agent."})];
        for i in 0..50 {
            messages.push(ask(format!("Turn {i} question: {}", "data ".repeat(200))));
            messages.push(say(format!("Turn {i} answer: {}", "response ".repeat(200))));
        }
        messages.extend([
            ask("Giant artifact dump: ".to_owned() + &"x".repeat(160_000)),
            say("Acknowledged artifact dump.".into()),
            ask("Urgent final instructions: solve problem now.".into()),
        ]);
        json!({"messages": messages, "max_tokens": 2048})
    }

    fn huge_tools() -> Value {
        let fields = (0..10).map(|i| {
            (
                format!("param_{i}"),
                json!({"type": "string", "description": "desc"}),
            )
        });
        let fields: Value = fields.collect();
        let about =
            "Massive schema parameter specification: ".to_owned() + &"prop_desc ".repeat(200);
        let tool = |i| {
            json!({"type": "function", "function": {"name": format!("huge_tool_{i:03}"), "description": about,
                              "parameters": {"type": "object", "properties": fields}}})
        };
        json!({"messages": [ask("run task".into())], "tools": (0..193).map(tool).collect::<Vec<_>>(), "max_tokens": 1024})
    }

    fn fat(count: usize, demanded: Option<&str>) -> Value {
        let tool = |i| {
            json!({"type": "function", "function": {"name": format!("t{i}"), "description": "d ".repeat(3800),
                              "parameters": {"type": "object", "properties": {"q": {"type": "string", "description": "x ".repeat(3800)}}}}})
        };
        let (messages, choice) = match demanded {
            Some(name) => (
                json!([ask("go".into())]),
                json!({"type": "function", "function": {"name": name}}),
            ),
            None => (
                json!([{"role": "system", "content": "s"}, ask("hello".into())]),
                json!("auto"),
            ),
        };
        json!({"messages": messages, "tools": (0..count).map(tool).collect::<Vec<_>>(), "tool_choice": choice})
    }

    fn tool_history() -> Value {
        let mut messages = vec![json!({"role": "system", "content": "You are MiOS."})];
        for i in 0..6 {
            messages.extend([
                ask(format!("step {i}: {}", "u".repeat(2000))),
                json!({"role": "assistant", "content": "", "tool_calls": [
                    {"id": format!("c{i}"), "type": "function", "function": {"name": "read", "arguments": "{}"}}]}),
                json!({"role": "tool", "tool_call_id": format!("c{i}"), "content": "r".repeat(40_000)}),
            ]);
        }
        messages.push(ask("final question".into()));
        json!({"messages": messages, "tools": [], "max_tokens": 1024})
    }

    /// What is sent, as a digest of the Python's JSON; each row is also held against what the model takes.
    #[test]
    fn requests_far_over_the_context_are_cut_as_the_python_cuts_them() {
        let app = app("", &[]);
        for (label, request, messages, tools, max_tokens, digest) in [
            (
                "a question of 50000 tokens",
                json!({"messages": [ask("Adversarial stress test user input with high entropy: ".to_owned() + &"abcdefghij ".repeat(18_000))], "max_tokens": 4096}),
                1,
                0,
                4096,
                "aaf7c2ab8dd66c3b",
            ),
            ("100 turns", hundred_turns(), 4, 0, 2048, "e6975c03cf289974"),
            (
                "a system prompt of 50000 tokens",
                json!({"messages": [{"role": "system", "content": "System directive: ".to_owned() + &"rules and constraints ".repeat(10_000)}], "max_tokens": 1024}),
                1,
                0,
                1024,
                "4574757829999e1f",
            ),
            (
                "text of other scripts",
                json!({"messages": [ask("\u{1f680} 操作系统 MiOS 深度测试 \u{1f3af} ".repeat(10_000))], "max_tokens": 2048}),
                1,
                0,
                2048,
                "972987fc1202ad43",
            ),
            (
                "193 tools with huge schemas",
                huge_tools(),
                1,
                97,
                1024,
                "a1f7441a4cf1af80",
            ),
            (
                "23 tools that alone do not fit",
                fat(23, None),
                2,
                23,
                29506,
                "258ed33ee4781263",
            ),
            (
                "a demanded tool among 193",
                fat(193, Some("t150")),
                1,
                193,
                13015,
                "2f1f3d8978914a08",
            ),
            (
                "malformed tools",
                json!({"messages": [ask("test".into())], "tools": [{}, {"type": "function"}, {"type": "function", "function": {}}, {"type": "custom", "name": "custom_name"}, {"type": "function", "function": {"name": null}}]}),
                1,
                5,
                31693,
                "02043448330e49cc",
            ),
            (
                "169 forbidden tools",
                json!({"messages": [ask("plain chat".into())], "tool_choice": "none", "tools": (0..169).map(|i| json!({"type": "function", "function": {"name": format!("mcp_tool_{i:03}"), "description": "mcp function"}})).collect::<Vec<_>>()}),
                1,
                0,
                31736,
                "52dbae1b79a52c25",
            ),
            (
                "messages that are no objects",
                json!({"messages": [null, 123, "raw string", ask("valid turn".into())]}),
                1,
                0,
                31736,
                "c3e0fe373def6038",
            ),
            (
                "messages without text",
                json!({"messages": [{"role": "user", "content": null}, {"role": "assistant", "content": ""}, ask("hello".into())]}),
                3,
                0,
                31725,
                "5e282fb02f610a17",
            ),
            (
                "tools that are text",
                json!({"messages": [ask("hi".into())], "tools": "not a list"}),
                1,
                0,
                31738,
                "04e9ab50524432ed",
            ),
            (
                "a long history with tools",
                tool_history(),
                14,
                0,
                1024,
                "8e0d2eed88fc10bb",
            ),
            (
                "text and a picture",
                json!({"messages": [{"role": "system", "content": "s"}, {"role": "user", "content": [{"type": "text", "text": "t".repeat(150_000)}, {"type": "image_url", "image_url": {"url": "data:image/png;base64,".to_owned() + &"A".repeat(200_000)}}]}]}),
                2,
                0,
                1088,
                "a2b0635dfcfb845d",
            ),
        ] {
            let out = prune_request_to_context_budget(&app, request, 32768, 0).unwrap();
            let sizes = (rows(&out["messages"]).len(), rows(&out["tools"]).len());
            assert_eq!(
                (sizes, &out["max_tokens"]),
                ((messages, tools), &json!(max_tokens)),
                "{label}"
            );
            let size = count_messages(&app, rows(&out["messages"]), Some(&out["tools"]));
            assert!(
                size <= 31744 && size + max_tokens <= 32768,
                "{label}: {size}"
            );
            let text = py::dumps(&out);
            let sum = format!("{:x}", Sha256::digest(&text));
            assert_eq!(&sum[..16], digest, "{label}: {}", py::head(&text, 2000));
        }
        let calc = json!({"type": "function", "function": {"name": "calc"}});
        for (choice, kept) in [
            (json!("none"), false),
            (json!("NONE"), false),
            (json!("None"), false),
            (json!("nOnE"), false),
            (json!(" None "), false),
            (json!("\t\n NONE \r\n"), false),
            (json!("  none  "), false),
            (json!("auto"), true),
            (json!("AUTO"), true),
            (json!(" Auto "), true),
            (json!("required"), true),
            (json!(""), true),
            (json!("   "), true),
            (Value::Null, true),
            (calc.clone(), true),
            (
                json!({"type": "function", "function": {"name": "none"}}),
                true,
            ),
        ] {
            let mut request = json!({"messages": [ask("hello".into())], "tools": [calc, tool(1)]});
            if !choice.is_null() {
                request["tool_choice"] = choice.clone();
            }
            let out = prune_request_to_context_budget(&app, request.clone(), 32768, 0).unwrap();
            for key in ["tools", "tool_choice"] {
                let wanted = request.get(key).filter(|_| kept).is_some();
                assert_eq!(out.get(key).is_some(), wanted, "{choice}: {key}");
            }
            assert_eq!(
                rows(&out["tools"]).len(),
                if kept { 2 } else { 0 },
                "{choice}"
            );
        }
    }

    #[test]
    fn requests_errors_and_pages_are_read_as_the_python_reads_them() {
        let app = app("", &[]);
        let size = |request: &Value| {
            count_messages(&app, rows(&request["messages"]), Some(&request["tools"]))
        };
        for (label, request, ctx, overhead, messages, tools, max_tokens, digest) in [
            (
                "turns with tools",
                long_request(),
                32768,
                0,
                16,
                12,
                4096,
                "a7ce50209beec87f",
            ),
            (
                "a small context",
                long_request(),
                8192,
                0,
                10,
                12,
                1067,
                "4452366d320119d0",
            ),
            (
                "a smaller context",
                long_request(),
                4096,
                0,
                4,
                12,
                1069,
                "a5fd6983350fa860",
            ),
            (
                "more overhead",
                long_request(),
                4096,
                900,
                4,
                12,
                899,
                "d39fb1a5c398b6dd",
            ),
            (
                "the smallest context",
                long_request(),
                2048,
                0,
                4,
                6,
                65,
                "3abe006eb3a3ed68",
            ),
            (
                "a long talk",
                long_talk(),
                32768,
                0,
                8,
                1,
                4096,
                "e8c7cdb43807c5a5",
            ),
            (
                "one long question",
                one_long_question(),
                32768,
                0,
                2,
                1,
                1088,
                "149b165ff86af582",
            ),
        ] {
            let out = prune_request_to_context_budget(&app, request, ctx, overhead).unwrap();
            let sizes = (rows(&out["messages"]).len(), rows(&out["tools"]).len());
            assert_eq!(
                (sizes, &out["max_tokens"]),
                ((messages, tools), &json!(max_tokens)),
                "{label}"
            );
            let sum = format!("{:x}", Sha256::digest(py::dumps(&out)));
            assert_eq!(
                &sum[..16],
                digest,
                "{label}: {}",
                py::head(&py::dumps(&out), 2000)
            );
        }
        let pruned = |request| prune_request_to_context_budget(&app, request, 32768, 0).unwrap();
        let talk = pruned(long_talk());
        assert_eq!((size(&long_talk()), size(&talk)), (78889, 23818));
        assert_eq!(size(&pruned(one_long_question())), 30644);
        let ends = [&talk["messages"][0], &talk["messages"][7]].map(|m| py::str(&m["content"]));
        assert_eq!(
            ends,
            [
                "You are MiOS agent system prompt.",
                "Current urgent user question"
            ]
        );

        for (choice, max, tools) in [
            ("\t\n NONE \r\n", json!(null), Some(0)),
            ("auto", json!("300"), Some(2)),
            ("auto", json!("many"), None),
        ] {
            let request = json!({"messages": [{"role": "user", "content": "hello"}], "tools": [tool(1), tool(2)],
                                 "tool_choice": choice, "max_tokens": max});
            let out = prune_request_to_context_budget(&app, request, 32768, 0);
            assert_eq!(
                out.as_ref().ok().map(|out| rows(&out["tools"]).len()),
                tools,
                "{choice} {max}"
            );
            let out = out.unwrap_or_default();
            assert_eq!(
                [out.get("tools"), out.get("tool_choice")].map(|v| v.is_some()),
                [tools == Some(2); 2],
                "{choice}"
            );
            assert!(tools != Some(2) || out["max_tokens"] == max, "{choice}");
        }

        let named = |n: usize| json!({"type": "function", "function": {"name": format!("t_{n}")}});
        let many = |n: usize| (0..n).map(named).collect::<Value>();
        let words = "word ".repeat(10_000);
        for (label, text, tools, max_tokens) in [
            ("no tools", "hi", json!([]), 31738),
            ("193 tools", "hi", many(193), 31738),
            (
                "tools without a name",
                "hi",
                json!([{}, {"function": null}]),
                31738,
            ),
            (
                "a name twice",
                "hi",
                json!([{"name": "t1"}, {"name": "t1"}]),
                31738,
            ),
            ("50 tools and a long text", &words, many(50), 19238),
        ] {
            let messages = json!([{"role": "user", "content": text}]);
            let out = pruned(json!({"model": "m", "messages": messages, "tools": tools,
                                    "tool_choice": "none", "stream": true}));
            let wanted = json!({"model": "m", "messages": messages, "stream": true, "max_tokens": max_tokens});
            assert_eq!(out, wanted, "forbidden: {label}");
        }

        const CUT: &str = "\n[...truncated to fit context budget...]";
        for (label, text, asked, kept, max_tokens) in [
            (
                "one long word",
                "X".repeat(150_000),
                json!(4096),
                Some(110_312),
                4096,
            ),
            (
                "a long word and a short answer",
                "A".repeat(150_000),
                json!(2048),
                Some(118_504),
                2048,
            ),
            (
                "many words",
                "word ".repeat(35_000),
                json!(4096),
                Some(110_312),
                4096,
            ),
            (
                "a long answer",
                "X".repeat(40_000),
                json!(30_000),
                None,
                21738,
            ),
            (
                "all of it fits",
                "test ".repeat(1000),
                json!(1024),
                None,
                1024,
            ),
            ("one word", "test".into(), json!(null), None, 31737),
            ("no text", String::new(), json!(null), None, 31738),
        ] {
            let out = pruned(
                json!({"messages": [{"role": "user", "content": text}], "max_tokens": asked}),
            );
            let wanted = kept.map_or(text.clone(), |bytes: usize| {
                text[..bytes - CUT.len()].to_owned() + CUT
            });
            // No assert_eq: it would print the whole text.
            let got = out["messages"][0]["content"].as_str().unwrap();
            assert!(got == wanted, "without tools: {label}: {} bytes", got.len());
            assert_eq!(out["max_tokens"], max_tokens, "without tools: {label}");
        }

        for (error, sizes) in [
            (
                "request (40000 tokens) exceeds the available context size (32768 tokens), try",
                Some((40000, 32768)),
            ),
            ("maximum context length is 8192 tokens.", Some((9216, 8192))),
            ("Context window: 4096 token", Some((5120, 4096))),
            ("context size 100", None),
            ("", None),
        ] {
            assert_eq!(parse_ctx_overflow_error(error), sizes, "{error}");
        }
        for (html, url) in [
            (
                r#"{"contentUrl": "https://m\u0026x/a.GIF?x=1"}"#,
                Some("https://m&x/a.GIF?x=1"),
            ),
            (r#""contentUrl": "a\q.png""#, Some(r"a\q.png")),
            (
                r#"<meta property="og:video" content="v"><meta name='og:image' x content='i.png'>"#,
                Some("i.png"),
            ),
            (r#"<meta name="twitter:image" content="t">"#, Some("t")),
            ("<p>", None),
        ] {
            assert_eq!(resolve_media_url_from_html(html).as_deref(), url, "{html}");
        }
    }

    #[tokio::test]
    async fn the_context_size_comes_from_the_environment_the_backend_or_the_settings() {
        const SETTINGS: &str = "[llamacpp]\nheavy_context = 20000\n[memory]\nn_ctx = 18000\n";
        for (toml, env, size) in [
            ("", &[][..], DEFAULT_TOOL_CTX),
            (SETTINGS, &[], 18000),
            (SETTINGS, &[("MIOS_MEMORY_N_CTX", "9000")], 9000),
        ] {
            assert_eq!(effective_tool_ctx(&app(toml, env), ""), size, "{env:?}");
        }
        for (set, size) in [("-5", DEFAULT_TOOL_CTX), ("abc", 32768), ("8192", 8192)] {
            assert_eq!(tool_ctx(&app("", &[(TOOL_CTX_ENV, set)])), size, "{set}");
        }

        let models =
            r#"{"data": ["x", {"id": "a"}, {"meta": {"n_ctx": 12288}}, {"context_length": 7}]}"#;
        let router = axum::Router::new().route(
            "/V1/models",
            axum::routing::get(move || async move { models }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/V1/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let asked = app(SETTINGS, &[]);
        assert_eq!(probe_backend_ctx(&asked, &url).await, 12288);
        server.abort();
        let _ = server.await;
        assert_eq!(
            probe_backend_ctx(&asked, &url.to_lowercase()).await,
            12288,
            "asked once"
        );
        record_backend_ctx(&asked, &url, 2047);
        assert_eq!(effective_tool_ctx(&asked, &url), 12288);
        let fixed = app(SETTINGS, &[(TOOL_CTX_ENV, "16000")]);
        assert_eq!(
            probe_backend_ctx(&fixed, &url).await,
            16000,
            "nobody listens there now"
        );
        record_backend_ctx(&fixed, &url, 4096);
        assert_eq!(effective_tool_ctx(&fixed, &url), 4096);
    }
}
