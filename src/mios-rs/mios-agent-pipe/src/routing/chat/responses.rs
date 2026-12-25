// AI-hint: POST /v1/responses: turns a Responses request into a chat request, sends it to this server's own chat route, and turns the reply or its stream back.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py, src/mios-rs/mios-agent-pipe/src/routing/sse.rs
use super::{event_stream, header_text, input_error, plain::json_reply};
use crate::{
    app::App,
    context::tokenize::normalize_usage,
    ctx,
    dispatch::on_behalf,
    http,
    kernel::config::{agent_pipe_port, toml_section, Config},
    py,
    routing::jsonsalvage::loads_lenient,
};
use axum::{http::HeaderMap, response::Response};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

/// `value or other`
fn or<'a>(value: &'a Value, other: &'a Value) -> &'a Value {
    if py::truthy(value) {
        value
    } else {
        other
    }
}

fn new_id(prefix: &str, digits: usize) -> String {
    format!("{prefix}{}", py::head(&py::uuid_hex(), digits))
}

/// A copy of `value`, or "" when it is empty.
fn text_or_empty(value: &Value) -> Value {
    or(value, &Value::from("")).clone()
}

// ---- the request ---------------------------------------------------------------------------------

/// The content of a chat message: one text, or a list of parts when there is an image. Inside a tool's output the
/// chat form of an image is accepted too.
fn message_content(content: &Value, tool_output: bool) -> Result<Value, &'static str> {
    let rows = match content {
        Value::String(_) => return Ok(content.clone()),
        Value::Array(rows) => rows,
        _ => return Err("message content must be a string or a list"),
    };
    let (mut parts, mut whole, mut images) = (Vec::new(), String::new(), false);
    for part in rows {
        if !part.is_object() {
            return Err("message content parts must be objects");
        }
        match part["type"].as_str() {
            Some("input_text" | "output_text" | "text") => {
                let text = part["text"]
                    .as_str()
                    .ok_or("text content must be a string")?;
                whole.push_str(text);
                parts.push(json!({"type": "text", "text": text}));
            }
            Some(kind) if kind == "input_image" || tool_output && kind == "image_url" => {
                let image = &part["image_url"];
                let nested = tool_output && image.is_object();
                let (url, detail) = if nested {
                    (&image["url"], image.get("detail"))
                } else {
                    (image, part.get("detail"))
                };
                let detail = detail.map_or(Some("auto"), Value::as_str);
                match (url.as_str(), detail) {
                    (Some(url), Some(detail @ ("auto" | "low" | "high")))
                        if !py::strip(url).is_empty() && !py::truthy(&part["file_id"]) =>
                    {
                        images = true;
                        parts.push(json!({"type": "image_url",
                            "image_url": {"url": url, "detail": detail}}));
                    }
                    _ => return Err("input_image requires an image_url and a valid detail"),
                }
            }
            _ => return Err("unsupported message content type"),
        }
    }
    Ok(if images { parts.into() } else { whole.into() })
}

/// Calls made at the same time are separate items here, but one assistant message in a chat, before their outputs.
fn append_call(messages: &mut Vec<Value>, call: Value) {
    if let Some(last) = messages.last_mut() {
        if last["role"] == "assistant" && last["content"].is_null() {
            if let Some(calls) = last["tool_calls"].as_array_mut() {
                calls.push(call);
                return;
            }
        }
    }
    messages.push(json!({"role": "assistant", "content": null, "tool_calls": [call]}));
}

fn chat_messages(body: &Value) -> Result<Vec<Value>, &'static str> {
    let mut messages = Vec::new();
    if py::truthy(&body["instructions"]) {
        messages.push(json!({"role": "system", "content": py::str(&body["instructions"])}));
    }
    let items = match &body["input"] {
        Value::Null => return Ok(messages),
        Value::String(text) => {
            if !py::strip(text).is_empty() {
                messages.push(json!({"role": "user", "content": text}));
            }
            return Ok(messages);
        }
        Value::Array(items) => items,
        _ => return Err("input must be a string or a list"),
    };
    for item in items {
        if !item.is_object() {
            return Err("input items must be objects");
        }
        let id = or(&item["call_id"], &item["id"]);
        match (&item["type"], item["type"].as_str()) {
            (_, Some(kind @ ("function_call" | "custom_tool_call"))) => {
                let id = or(id, &Value::from(new_id("call_", 12))).clone();
                let name = text_or_empty(&item["name"]);
                let mut call = if kind == "custom_tool_call" {
                    let input = item["input"]
                        .as_str()
                        .ok_or("custom tool history input must be a string")?;
                    json!({"id": id, "type": "custom", "custom": {"name": name, "input": input}})
                } else {
                    let arguments = match &item["arguments"] {
                        Value::String(text) => text.clone(),
                        other => py::dumps(or(other, &json!({}))),
                    };
                    json!({"id": id, "type": "function",
                        "function": {"name": name, "arguments": arguments}})
                };
                if let Some(namespace) = item.get("namespace") {
                    call["namespace"] = namespace.clone();
                }
                append_call(&mut messages, call);
            }
            (_, Some("function_call_output" | "custom_tool_call_output")) => {
                let output = match item.get("output") {
                    None => "".into(),
                    Some(output @ Value::Array(_)) => message_content(output, true)?,
                    Some(Value::String(text)) => text.as_str().into(),
                    Some(other) => py::dumps(other).into(),
                };
                messages.push(json!({"role": "tool", "tool_call_id": text_or_empty(id),
                    "content": output}));
            }
            // Clients send earlier output back. Reasoning has no speaker and must not become a user's instruction.
            (_, Some("reasoning")) => {}
            (Value::Null, _) | (_, Some("message")) => {
                let role = match or(&item["role"], &Value::from("user")).as_str() {
                    Some(role @ ("user" | "assistant" | "system" | "developer")) => role.to_owned(),
                    _ => return Err("unsupported message role"),
                };
                let content = message_content(&item["content"], false)?;
                messages.push(json!({"role": role, "content": content}));
            }
            _ => return Err("unsupported input item type"),
        }
    }
    Ok(messages)
}

/// The request's tools in the chat form.
fn chat_tools(body: &Value) -> Vec<Value> {
    let rows = body["tools"].as_array().into_iter().flatten();
    rows.filter(|tool| tool.is_object())
        .map(|tool| {
            if tool["type"] != "function" || tool["function"].is_object() {
                return tool.clone();
            }
            let mut function = json!({
                "name": text_or_empty(&tool["name"]),
                "description": text_or_empty(&tool["description"]),
                "parameters": or(&tool["parameters"], &json!({})),
            });
            if let Some(strict) = tool.get("strict") {
                function["strict"] = strict.clone();
            }
            json!({"type": "function", "function": function})
        })
        .collect()
}

/// The request for the chat route, without `stream`.
fn chat_request(body: &Value, model: &Value, messages: Vec<Value>) -> Value {
    let mut request = json!({"model": model, "messages": messages, "stream": false});
    let tools = chat_tools(body);
    if !tools.is_empty() {
        request["tools"] = tools.into();
    }
    let choice = &body["tool_choice"];
    if choice["type"] == "function" {
        let nested = &choice["function"];
        let mut function = json!({"name": text_or_empty(or(&choice["name"], &nested["name"]))});
        if let Some(namespace) = nested.get("namespace").or(choice.get("namespace")) {
            function["namespace"] = namespace.clone();
        }
        request["tool_choice"] = json!({"type": "function", "function": function});
    } else if py::truthy(choice) {
        request["tool_choice"] = choice.clone();
    }
    if !body["max_output_tokens"].is_null() {
        request["max_tokens"] = body["max_output_tokens"].clone();
    }
    for key in [
        "store",
        "temperature",
        "top_p",
        "parallel_tool_calls",
        "stop",
        "chat_template_kwargs",
    ] {
        if let Some(value) = body.get(key) {
            request[key] = value.clone();
        }
    }
    request
}

// ---- the response --------------------------------------------------------------------------------

/// A whole number of 0 or more; a true or a 2.0 is none.
fn is_count(value: &Value) -> bool {
    value.is_u64()
}

fn valid_usage(usage: &Value) -> bool {
    let counts = ["prompt_tokens", "completion_tokens", "total_tokens"];
    let details = [
        ("prompt_tokens_details", "cached_tokens"),
        ("completion_tokens_details", "reasoning_tokens"),
    ];
    usage.is_object()
        && counts
            .iter()
            .all(|key| usage[key].is_null() || is_count(&usage[key]))
        && details.iter().all(|(key, field)| match &usage[key] {
            Value::Null => true,
            Value::Object(detail) => detail.get(*field).is_none_or(is_count),
            _ => false,
        })
}

fn response_usage(usage: &Value) -> Value {
    let normal = normalize_usage(usage);
    let first = |keys: [&str; 2]| {
        let found = keys.iter().find_map(|key| normal.get(key));
        found.cloned().unwrap_or_else(|| 0.into())
    };
    let detail = |key: &str, field: &str| {
        let found = usage[key].get(field);
        found.cloned().unwrap_or_else(|| 0.into())
    };
    json!({
        "input_tokens": first(["input_tokens", "prompt_tokens"]),
        "output_tokens": first(["output_tokens", "completion_tokens"]),
        "total_tokens": first(["total_tokens", "total_tokens"]),
        "input_tokens_details": {
            "cached_tokens": detail("prompt_tokens_details", "cached_tokens"),
            "cache_write_tokens": detail("prompt_tokens_details", "cache_write_tokens"),
        },
        "output_tokens_details": {
            "reasoning_tokens": detail("completion_tokens_details", "reasoning_tokens"),
        },
    })
}

/// Why an answer that ended with this finish reason is incomplete.
fn cut_short(finish_reason: Option<&str>) -> Option<&'static str> {
    match finish_reason? {
        "length" => Some("max_output_tokens"),
        "content_filter" => Some("content_filter"),
        _ => None,
    }
}

/// The parts of a response object that stay the same from its first event to its last.
struct Envelope {
    id: String,
    created_at: i64,
    model: Value,
    parallel_tool_calls: Value,
    tool_choice: Value,
    tools: Vec<Value>,
}

impl Envelope {
    fn new(body: &Value, model: &Value) -> Envelope {
        let rows = body["tools"].as_array().into_iter().flatten();
        let tools = rows
            .filter(|tool| tool.is_object())
            .map(|tool| {
                if tool["type"] != "function" {
                    return tool.clone();
                }
                let mut flat = json!({"type": "function"});
                for (key, value) in or(&tool["function"], tool)
                    .as_object()
                    .into_iter()
                    .flatten()
                {
                    flat[key] = value.clone();
                }
                if flat.get("strict").is_none() {
                    flat["strict"] = false.into();
                }
                flat
            })
            .collect();
        let choice = or(&body["tool_choice"], &Value::from("auto")).clone();
        let choice = match &choice["function"] {
            Value::Object(function) if choice["type"] == "function" => {
                let name = function.get("name").unwrap_or(&Value::Null);
                let mut flat = json!({"type": "function", "name": text_or_empty(name)});
                if let Some(namespace) = function.get("namespace") {
                    flat["namespace"] = namespace.clone();
                }
                flat
            }
            _ => choice,
        };
        Envelope {
            id: new_id("resp_", 24),
            created_at: py::now() as i64,
            model: model.clone(),
            parallel_tool_calls: body
                .get("parallel_tool_calls")
                .cloned()
                .unwrap_or_else(|| true.into()),
            tool_choice: choice,
            tools,
        }
    }

    fn object(&self, status: &str, output: Vec<Value>, usage: Value) -> Value {
        json!({
            "id": self.id, "object": "response", "created_at": self.created_at,
            "model": self.model, "status": status, "output": output, "usage": usage,
            "error": null, "incomplete_details": null,
            "parallel_tool_calls": self.parallel_tool_calls,
            "tool_choice": self.tool_choice, "tools": self.tools,
        })
    }
}

/// A failed exchange with the chat route: its status and the error object to show.
type Failure = (u16, Value);

fn failure(status: u16, message: &str, code: &str) -> Failure {
    let error = json!({"message": message, "type": "server_error", "code": code});
    (status, error)
}

fn valid_call(call: &Value) -> bool {
    let kind = match call.get("type") {
        None => "function",
        Some(kind) => kind.as_str().unwrap_or_default(),
    };
    call.is_object()
        && (call["id"].is_null() || call["id"].is_string())
        && ["function", "custom"].contains(&kind)
        && call[kind]["name"]
            .as_str()
            .is_some_and(|name| !py::strip(name).is_empty())
        && (kind == "function" || call["custom"]["input"].is_string())
}

/// The whole completion, checked.
async fn complete(request: http::Request) -> Result<Value, Failure> {
    let unavailable = |why: String| {
        crate::error!("responses relay backend failed: {why}");
        failure(
            502,
            "The response backend is unavailable",
            "inference_unavailable",
        )
    };
    let text = |why: http::Error| why.to_string();
    let reply = request
        .timeout(300.0)
        .send()
        .await
        .map_err(|e| unavailable(text(e)))?;
    let status = reply.status;
    let body = reply.json().await;
    if status >= 400 {
        let error = body.ok().map(|body| body["error"].clone());
        let error = error.filter(Value::is_object).unwrap_or_else(
            || json!({"message": "The response backend rejected the request", "type": "api_error"}),
        );
        return Err((status, error));
    }
    let completion = body.map_err(|e| unavailable(text(e)))?;
    let choices = &completion["choices"];
    if !completion.is_object() || py::truthy(choices) && !choices[0].is_object() {
        return Err(unavailable("the completion has no usable choices".into()));
    }
    let message = &choices[0]["message"];
    let calls = &message["tool_calls"];
    let content = &message["content"];
    let answers = content
        .as_str()
        .is_some_and(|text| !py::strip(text).is_empty())
        || py::truthy(calls)
        || cut_short(choices[0]["finish_reason"].as_str()).is_some();
    if !message.is_object() || !answers {
        return Err(failure(
            503,
            "The configured inference backend returned no output",
            "inference_unavailable",
        ));
    }
    let malformed = |what: &str| {
        let message = format!("The inference backend returned malformed {what}");
        Err(failure(502, &message, "invalid_backend_response"))
    };
    if !content.is_null() && !content.is_string() {
        return malformed("text content");
    }
    if !completion["usage"].is_null() && !valid_usage(&completion["usage"]) {
        return malformed("token usage");
    }
    let sound = match calls {
        Value::Array(calls) => calls.iter().all(valid_call),
        other => !py::truthy(other),
    };
    if !sound {
        return malformed("tool calls");
    }
    Ok(completion)
}

/// The answer's text and the output items of a checked completion.
fn output_items(completion: &Value) -> (String, Vec<Value>) {
    let choice = &completion["choices"][0];
    let message = &choice["message"];
    let status = match cut_short(choice["finish_reason"].as_str()) {
        Some(_) => "incomplete",
        None => "completed",
    };
    let mut items = Vec::new();
    let reasoning = or(&message["reasoning_content"], &message["reasoning"]);
    if let Some(text) = reasoning.as_str().filter(|text| !text.is_empty()) {
        items.push(
            json!({"type": "reasoning", "id": new_id("rs_", 24), "status": status,
            "summary": [{"type": "summary_text", "text": text}]}),
        );
    }
    let answer = py::str_or_empty(&message["content"]);
    if !answer.is_empty() {
        items.push(
            json!({"type": "message", "id": new_id("msg_", 24), "status": status,
            "role": "assistant",
            "content": [{"type": "output_text", "text": answer, "annotations": []}]}),
        );
    }
    for call in message["tool_calls"].as_array().into_iter().flatten() {
        let kind = CallKind::of(call["type"] == "custom");
        let payload = &call[kind.name];
        let value = match &payload[kind.value] {
            Value::String(text) if kind.custom || !text.is_empty() => text.clone(),
            other if py::truthy(other) => py::dumps(other),
            _ => "{}".into(),
        };
        let mut item = json!({"type": kind.item, "id": new_id(kind.prefix, 24), "status": status,
            "call_id": or(&call["id"], &Value::from(new_id("call_", 12))),
            "name": payload["name"], kind.value: value});
        if let Some(namespace) = call.get("namespace") {
            item["namespace"] = namespace.clone();
        }
        items.push(item);
    }
    (answer, items)
}

/// How the two kinds of tool call are named on the wire.
#[derive(Clone, Copy)]
struct CallKind {
    custom: bool,
    /// Its `type` in a chat, and the key of its payload.
    name: &'static str,
    /// The key of what the tool is given.
    value: &'static str,
    item: &'static str,
    prefix: &'static str,
    delta: &'static str,
}

impl CallKind {
    fn of(custom: bool) -> CallKind {
        if custom {
            CallKind {
                custom,
                name: "custom",
                value: "input",
                item: "custom_tool_call",
                prefix: "ctc_",
                delta: "response.custom_tool_call_input.delta",
            }
        } else {
            CallKind {
                custom,
                name: "function",
                value: "arguments",
                item: "function_call",
                prefix: "fc_",
                delta: "response.function_call_arguments.delta",
            }
        }
    }
}

// ---- the stream ----------------------------------------------------------------------------------

/// One output item of the stream; its place in `Events::rows` is its output index.
struct Row {
    item: Value,
    closed: bool,
}

/// A tool call that arrives in pieces.
struct ToolCall {
    index: u64,
    kind: CallKind,
    id: String,
    name: String,
    value: String,
    namespace: Option<Value>,
    row: Option<usize>,
}

/// Turns chat chunks into Responses events. A chunk's events are written to `out`, also when the chunk then fails.
struct Events {
    envelope: Envelope,
    out: Vec<String>,
    sequence: u64,
    rows: Vec<Row>,
    /// The open reasoning items: whose they are, and their row.
    reasoning: Vec<(String, usize)>,
    /// The last sequence number of each participant.
    sequences: HashMap<String, i64>,
    finished: HashSet<String>,
    calls: Vec<ToolCall>,
    text: Option<usize>,
    finish_reason: Option<String>,
    usage: Value,
    /// The message of the error the stream ended with.
    error: Option<String>,
}

/// The stream broke its own rules.
#[derive(Debug)]
struct Invalid;

/// A text that may be missing or null.
fn optional_text(value: &Value) -> Result<&str, Invalid> {
    match value {
        Value::Null => Ok(""),
        Value::String(text) => Ok(text),
        _ => Err(Invalid),
    }
}

/// A list that may be missing or empty.
fn optional_rows(value: &Value) -> Result<&[Value], Invalid> {
    match value {
        Value::Array(rows) => Ok(rows),
        other if !py::truthy(other) => Ok(&[]),
        _ => Err(Invalid),
    }
}

impl Events {
    fn new(envelope: Envelope) -> Events {
        Events {
            envelope,
            out: Vec::new(),
            sequence: 0,
            rows: Vec::new(),
            reasoning: Vec::new(),
            sequences: HashMap::new(),
            finished: HashSet::new(),
            calls: Vec::new(),
            text: None,
            finish_reason: None,
            usage: json!({}),
            error: None,
        }
    }

    fn event(&mut self, kind: &str, fields: Value) {
        let mut data = json!({"type": kind, "sequence_number": self.sequence});
        for (key, value) in fields.as_object().into_iter().flatten() {
            data[key] = value.clone();
        }
        self.sequence += 1;
        self.out
            .push(format!("event: {kind}\ndata: {}\n\n", py::dumps(&data)));
    }

    /// An event about one item, with its id and place.
    fn item_event(&mut self, row: usize, kind: &str, fields: Value) {
        let mut all = json!({"item_id": self.rows[row].item["id"], "output_index": row});
        for (key, value) in fields.as_object().into_iter().flatten() {
            all[key] = value.clone();
        }
        self.event(kind, all);
    }

    fn in_progress(&mut self, kind: &str) {
        let response = self.envelope.object("in_progress", Vec::new(), Value::Null);
        self.event(kind, json!({"response": response}));
    }

    fn open(&mut self, item: Value) -> usize {
        let row = self.rows.len();
        self.event(
            "response.output_item.added",
            json!({"output_index": row, "item": item}),
        );
        self.rows.push(Row {
            item,
            closed: false,
        });
        row
    }

    fn close(&mut self, row: usize, status: &str) {
        if std::mem::replace(&mut self.rows[row].closed, true) {
            return;
        }
        self.rows[row].item["status"] = status.into();
        let item = self.rows[row].item.clone();
        match item["type"].as_str() {
            Some("reasoning") => {
                let part = &item["summary"][0];
                self.item_event(
                    row,
                    "response.reasoning_summary_text.done",
                    json!({"summary_index": 0, "text": part["text"]}),
                );
                self.item_event(
                    row,
                    "response.reasoning_summary_part.done",
                    json!({"summary_index": 0, "part": part}),
                );
            }
            Some("message") => {
                let part = &item["content"][0];
                self.item_event(
                    row,
                    "response.output_text.done",
                    json!({"content_index": 0, "text": part["text"], "logprobs": []}),
                );
                self.item_event(
                    row,
                    "response.content_part.done",
                    json!({"content_index": 0, "part": part}),
                );
            }
            Some("custom_tool_call") => self.item_event(
                row,
                "response.custom_tool_call_input.done",
                json!({"input": item["input"]}),
            ),
            _ => self.item_event(
                row,
                "response.function_call_arguments.done",
                json!({"arguments": item["arguments"], "name": item["name"]}),
            ),
        }
        self.event(
            "response.output_item.done",
            json!({"output_index": row, "item": item}),
        );
    }

    fn close_reasoning(&mut self) {
        for (_, row) in std::mem::take(&mut self.reasoning) {
            self.close(row, "completed");
        }
    }

    /// The open reasoning item of `who`, started when there is none.
    fn open_reasoning(&mut self, who: &str, participant: Option<&Value>) -> usize {
        if let Some((_, row)) = self.reasoning.iter().find(|(have, _)| have == who) {
            return *row;
        }
        let mut item = json!({"type": "reasoning", "id": new_id("rs_", 24),
            "status": "in_progress", "summary": []});
        if let Some(participant) = participant {
            item["mios_participant"] = participant.clone();
        }
        let row = self.open(item);
        self.reasoning.push((who.to_owned(), row));
        let part = json!({"type": "summary_text", "text": ""});
        self.rows[row].item["summary"] = json!([part]);
        self.item_event(
            row,
            "response.reasoning_summary_part.added",
            json!({"summary_index": 0, "part": part}),
        );
        row
    }

    /// Start or go on with a call's item. It waits for the call's name, and for its id until the stream is over.
    fn open_call(&mut self, at: usize, last: bool) {
        let call = &mut self.calls[at];
        let kind = call.kind;
        let row = match call.row {
            Some(row) => row,
            None if call.name.is_empty() || call.id.is_empty() && !last => return,
            None => {
                if call.id.is_empty() {
                    call.id = new_id("call_", 12);
                }
                let mut item = json!({"type": kind.item, "id": new_id(kind.prefix, 24),
                    "call_id": call.id, "name": call.name, "status": "in_progress",
                    kind.value: ""});
                if let Some(namespace) = &call.namespace {
                    item["namespace"] = namespace.clone();
                }
                let row = self.open(item);
                self.calls[at].row = Some(row);
                row
            }
        };
        let call = &self.calls[at];
        let item = &mut self.rows[row].item;
        item["name"] = call.name.as_str().into();
        let shown = item[kind.value].as_str().map_or(0, str::len);
        let more = call.value[shown..].to_owned();
        if !more.is_empty() {
            item[kind.value] = call.value.as_str().into();
            self.item_event(row, kind.delta, json!({"delta": more}));
        }
    }

    fn participant(&mut self, participant: &Value) -> Result<(), Invalid> {
        let who = participant["id"].as_str().ok_or(Invalid)?;
        let sequence = participant["sequence"].as_i64().ok_or(Invalid)?;
        if self.finished.contains(who) || sequence <= *self.sequences.get(who).unwrap_or(&-1) {
            return Err(Invalid);
        }
        self.sequences.insert(who.to_owned(), sequence);
        let ended = match participant["kind"].as_str() {
            Some("done") => Some("completed"),
            Some("error") => Some("incomplete"),
            _ => None,
        };
        // The final answer is a message item; every other participant has a reasoning item of its own.
        if participant["stage"] != "final" {
            let row = self.open_reasoning(who, Some(participant));
            self.rows[row].item["mios_participant"] = participant.clone();
            if let Some(status) = ended {
                self.close(row, status);
                self.reasoning.retain(|(have, _)| have != who);
            }
        } else if ended == Some("incomplete") && participant["retryable"] != true {
            self.error = Some("The combined inference stream failed".into());
        }
        if ended.is_some() {
            self.finished.insert(who.to_owned());
        }
        Ok(())
    }

    fn consume(&mut self, chunk: &Value) -> Result<(), Invalid> {
        if !chunk.is_object() {
            return Err(Invalid);
        }
        if py::truthy(&chunk["error"]) {
            let message = chunk["error"]["message"].as_str();
            self.error = Some(message.unwrap_or("The inference stream failed").to_owned());
            return Ok(());
        }
        if !chunk["usage"].is_null() {
            if !valid_usage(&chunk["usage"]) {
                return Err(Invalid);
            }
            self.usage = chunk["usage"].clone();
        }
        let participant = chunk.get("mios_participant").filter(|p| !p.is_null());
        if let Some(participant) = participant {
            self.participant(participant)?;
            if self.error.is_some() {
                return Ok(());
            }
        }
        for choice in optional_rows(&chunk["choices"])? {
            if !choice.is_object()
                || choice
                    .get("index")
                    .is_some_and(|at| at.as_f64() != Some(0.0) && at != false)
            {
                return Err(Invalid);
            }
            let delta = &choice["delta"];
            if py::truthy(delta) && !delta.is_object() {
                return Err(Invalid);
            }
            let thought = optional_text(or(&delta["reasoning_content"], &delta["reasoning"]))?;
            if !thought.is_empty() {
                let who = match participant {
                    Some(participant) => &participant["id"],
                    None => or(&chunk["model"], &self.envelope.model),
                };
                let who = who.as_str().ok_or(Invalid)?.to_owned();
                let row = self.open_reasoning(&who, participant);
                append(&mut self.rows[row].item["summary"][0]["text"], thought);
                self.item_event(
                    row,
                    "response.reasoning_summary_text.delta",
                    json!({"summary_index": 0, "delta": thought}),
                );
            }
            let text = optional_text(&delta["content"])?;
            if !text.is_empty() {
                self.close_reasoning();
                self.say(text, participant);
            }
            let calls = optional_rows(&delta["tool_calls"])?;
            if !calls.is_empty() {
                self.close_reasoning();
            }
            for call in calls {
                self.call(call)?;
            }
            match &choice["finish_reason"] {
                Value::Null => {}
                Value::String(reason) => self.finish_reason = Some(reason.clone()),
                _ => return Err(Invalid),
            }
        }
        Ok(())
    }

    /// More of the answer.
    fn say(&mut self, text: &str, participant: Option<&Value>) {
        let row = match self.text {
            Some(row) => row,
            None => {
                let mut item = json!({"type": "message", "id": new_id("msg_", 24),
                    "status": "in_progress", "role": "assistant", "content": []});
                if let Some(participant) = participant {
                    item["mios_participant"] = participant.clone();
                }
                let row = self.open(item);
                self.text = Some(row);
                let part = json!({"type": "output_text", "text": "", "annotations": []});
                self.rows[row].item["content"] = json!([part]);
                self.item_event(
                    row,
                    "response.content_part.added",
                    json!({"content_index": 0, "part": part}),
                );
                row
            }
        };
        append(&mut self.rows[row].item["content"][0]["text"], text);
        self.item_event(
            row,
            "response.output_text.delta",
            json!({"content_index": 0, "delta": text, "logprobs": []}),
        );
    }

    /// A piece of a tool call.
    fn call(&mut self, call: &Value) -> Result<(), Invalid> {
        if !call.is_object() {
            return Err(Invalid);
        }
        let id = optional_text(&call["id"])?;
        let index = match call.get("index") {
            None => 0,
            Some(Value::Bool(index)) => u64::from(*index),
            Some(index) => index.as_u64().ok_or(Invalid)?,
        };
        let at = self.calls.iter().position(|have| have.index == index);
        let custom = match &call["type"] {
            kind if !py::truthy(kind) => at.is_some_and(|at| self.calls[at].kind.custom),
            kind if kind == "function" => false,
            kind if kind == "custom" => true,
            _ => return Err(Invalid),
        };
        let at = at.unwrap_or_else(|| {
            self.calls.push(ToolCall {
                index,
                kind: CallKind::of(custom),
                id: String::new(),
                name: String::new(),
                value: String::new(),
                namespace: None,
                row: None,
            });
            self.calls.len() - 1
        });
        let state = &mut self.calls[at];
        let kind = state.kind;
        if kind.custom != custom {
            return Err(Invalid);
        }
        if !id.is_empty() {
            if !state.id.is_empty() && state.id != id {
                return Err(Invalid);
            }
            state.id = id.to_owned();
        }
        if let Some(namespace) = call.get("namespace") {
            optional_text(namespace)?;
            state.namespace = Some(namespace.clone()).filter(|n| !n.is_null());
        }
        let payload = &call[kind.name];
        if py::truthy(payload) && !payload.is_object() {
            return Err(Invalid);
        }
        let piece = |key: &str| match payload.get(key) {
            None => Ok(""),
            Some(text) => text.as_str().ok_or(Invalid),
        };
        let (name, value) = (piece("name")?, piece(kind.value)?);
        state.name.push_str(name);
        state.value.push_str(value);
        self.open_call(at, false);
        Ok(())
    }

    /// The stream is over: what is still missing makes it a failure.
    fn settle(&mut self) -> Result<(), Invalid> {
        if self.error.is_some() {
            return Ok(());
        }
        for at in 0..self.calls.len() {
            if self.calls[at].name.is_empty() {
                return Err(Invalid);
            }
            self.open_call(at, true);
        }
        let silent = self.text.is_none() && self.calls.is_empty();
        self.error = match self.finish_reason.as_deref() {
            None => Some("The inference stream ended without a completion".into()),
            reason if silent && cut_short(reason).is_none() => {
                Some("The configured inference backend returned no output".into())
            }
            _ => None,
        };
        Ok(())
    }

    /// Close every item and send the one event that ends the stream.
    fn finish(&mut self) {
        let reason = cut_short(self.finish_reason.as_deref());
        let status = match (&self.error, reason) {
            (Some(_), _) => "failed",
            (None, Some(_)) => "incomplete",
            _ => "completed",
        };
        for row in 0..self.rows.len() {
            self.close(
                row,
                if status == "completed" {
                    status
                } else {
                    "incomplete"
                },
            );
        }
        let output = self.rows.iter().map(|row| row.item.clone()).collect();
        let usage = response_usage(&self.usage);
        let mut response = self.envelope.object(status, output, usage);
        if let Some(message) = &self.error {
            response["error"] = json!({"code": "server_error", "message": message});
        } else if let Some(reason) = reason {
            response["incomplete_details"] = json!({"reason": reason});
        }
        response["output_text"] = match self.text {
            Some(row) => self.rows[row].item["content"][0]["text"].clone(),
            None => "".into(),
        };
        self.event(&format!("response.{status}"), json!({"response": response}));
    }

    async fn flush(&mut self, out: &ctx::Yield) {
        for event in std::mem::take(&mut self.out) {
            out.send(event).await;
        }
    }

    /// Read the chat route's stream to its end.
    async fn relay(
        &mut self,
        request: http::Request,
        heartbeat: Duration,
        out: &ctx::Yield,
    ) -> Result<(), Invalid> {
        let reply = request.send().await.map_err(|_| Invalid)?;
        if reply.status >= 400 {
            let message = match reply.json().await {
                Ok(body) => body["error"]["message"].as_str().map(str::to_owned),
                Err(_) => None,
            };
            let refused = || "The response backend rejected the request".to_owned();
            self.error = Some(message.unwrap_or_else(refused));
            return self.settle();
        }
        let mut lines = reply.lines();
        let mut data: Vec<String> = Vec::new();
        loop {
            // A slow model must still produce events: a client's parser drops comment lines before its idle timer
            // sees them, so it would give up and cancel the answer it waits for.
            let line = match tokio::time::timeout(heartbeat, lines.next()).await {
                Err(_) => {
                    self.in_progress("response.in_progress");
                    self.flush(out).await;
                    continue;
                }
                Ok(Some(line)) => Some(line.map_err(|_| Invalid)?),
                Ok(None) => None,
            };
            if let Some(line) = &line {
                if line.starts_with(':') {
                    out.send(": keepalive\n\n").await;
                }
                if let Some(rest) = line.strip_prefix("data:") {
                    data.push(rest.trim_start().to_owned());
                }
            }
            let ends = line.as_ref().is_none_or(String::is_empty);
            if ends && !data.is_empty() {
                let whole = std::mem::take(&mut data).join("\n");
                if whole.trim() == "[DONE]" {
                    break;
                }
                let chunk: Value = serde_json::from_str(&whole).map_err(|_| Invalid)?;
                let result = self.consume(&chunk);
                self.flush(out).await;
                result?;
                if self.error.is_some() {
                    break;
                }
            }
            if line.is_none() {
                break;
            }
        }
        self.settle()
    }
}

fn append(text: &mut Value, more: &str) {
    if let Value::String(text) = text {
        text.push_str(more);
    }
}

/// Seconds without a word from the model before the stream says `response.in_progress` again:
/// `[agent_pipe].stream_keepalive_s`, or 15 when that is unset or no usable time.
fn heartbeat(app: &Arc<App>) -> Duration {
    py::float(&toml_section(app, "agent_pipe")["stream_keepalive_s"])
        .filter(|seconds| *seconds > 0.0)
        .and_then(|seconds| Duration::try_from_secs_f64(seconds).ok())
        .unwrap_or(Duration::from_secs(15))
}

/// Err when this server's own port is not configured.
pub async fn respond(app: &Arc<App>, headers: &HeaderMap, body: &[u8]) -> Result<Response, String> {
    let body = match body {
        [] => Some(json!({})),
        bytes => loads_lenient(&String::from_utf8_lossy(bytes)),
    };
    let Some(body) = body.filter(Value::is_object) else {
        let error =
            json!({"error": {"message": "invalid JSON body", "type": "invalid_request_error"}});
        return Ok(json_reply(400, error));
    };
    let default = Value::from(app.part::<Config>().backend_model.as_str());
    let model = or(&body["model"], &default).clone();
    let messages = match chat_messages(&body) {
        Ok(messages) => messages,
        Err(why) => return Ok(input_error(why)),
    };
    if messages.is_empty() {
        return Ok(json_reply(
            400,
            json!({"error": {
            "message": "you must provide 'input'", "type": "invalid_request_error",
            "param": "input", "code": null}}),
        ));
    }
    let mut chat = chat_request(&body, &model, messages);
    let port = agent_pipe_port(app).map_err(|e| e.to_string())?;
    let streaming = py::truthy(&body["stream"]);
    if streaming {
        chat["stream"] = true.into();
        chat["stream_options"] = json!({"include_usage": true});
    }
    let mut request = on_behalf(http::post(
        format!("http://127.0.0.1:{port}/v1/chat/completions"),
        &chat,
    ));
    if let Some(caller) = header_text(headers, "authorization") {
        request = request.header("Authorization", caller);
    }
    let envelope = Envelope::new(&body, &model);
    if !streaming {
        let completion = match complete(request).await {
            Ok(completion) => completion,
            Err((status, error)) => return Ok(json_reply(status, json!({"error": error}))),
        };
        let (answer, items) = output_items(&completion);
        let reason = cut_short(completion["choices"][0]["finish_reason"].as_str());
        let status = reason.map_or("completed", |_| "incomplete");
        let mut response = envelope.object(status, items, response_usage(&completion["usage"]));
        if let Some(reason) = reason {
            response["incomplete_details"] = json!({"reason": reason});
        }
        response["output_text"] = answer.into();
        return Ok(json_reply(200, response));
    }
    let request = request.timeout(http::Timeout {
        connect: Some(15.0),
        read: None,
    });
    let heartbeat = heartbeat(app);
    // Dropping the stream closes the connection to the chat route, also while that waits for the model.
    Ok(event_stream(ctx::stream(move |out| async move {
        let mut events = Events::new(envelope);
        events.in_progress("response.created");
        events.in_progress("response.in_progress");
        events.flush(&out).await;
        if events.relay(request, heartbeat, &out).await.is_err() {
            events.error =
                Some("The inference stream returned invalid or unavailable output".into());
        }
        events.finish();
        events.flush(&out).await;
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatch::Without;
    use axum::{body::Body, http::StatusCode, routing::post, Router};
    use std::{convert::Infallible, sync::Mutex};
    use tokio::sync::{mpsc, oneshot};

    /// An App whose chat route is `chat`, on a port of its own.
    async fn beside(chat: axum::routing::MethodRouter) -> Arc<App> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let routes = Router::new().route("/v1/chat/completions", chat);
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let toml = format!("[ports]\nagent_pipe = {port}\n[agent_pipe]\nstream_keepalive_s = 0.05");
        App::for_test(&toml, &[])
    }

    /// What the caller gets when the chat route answers `status` and `text`.
    async fn answer(status: u16, text: impl Into<String>, stream: bool) -> (u16, String) {
        let (status, text) = (StatusCode::from_u16(status).unwrap(), text.into());
        let app = beside(post(move || async move { (status, text) })).await;
        let body = json!({"model": "m", "input": "hi", "stream": stream}).to_string();
        let reply = respond(&app, &HeaderMap::new(), body.as_bytes())
            .await
            .unwrap();
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(bytes.to_vec()).unwrap())
    }

    fn frames(chunks: &[Value]) -> String {
        let data = chunks.iter().map(|chunk| format!("data: {chunk}\n\n"));
        data.chain(["data: [DONE]\n\n".into()]).collect()
    }

    fn delta(delta: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": delta}]})
    }

    fn events(text: &str) -> Vec<Value> {
        let data = text.lines().filter_map(|line| line.strip_prefix("data: "));
        data.map(|data| serde_json::from_str(data).unwrap())
            .collect()
    }

    #[test]
    fn history_and_tools_become_a_chat_request() {
        let body = json!({
            "instructions": "be",
            "input": [
                {"role": "user", "content": [{"type": "input_text", "text": "q"},
                    {"type": "input_image", "image_url": "data:x", "detail": "low"}]},
                {"type": "reasoning", "summary": []},
                {"type": "function_call", "call_id": "a", "name": "f", "arguments": {"é": [1, 2.0]}},
                {"type": "custom_tool_call", "id": "b", "name": "g", "input": "i", "namespace": "n"},
                {"type": "function_call_output", "call_id": "a", "output": "r"},
                {"type": "custom_tool_call_output", "id": "b", "output": {"x": 1}},
            ],
            "tools": [{"type": "function", "name": "f", "parameters": {"type": "object"}}, 5],
            "tool_choice": {"type": "function", "name": "f", "namespace": "z"},
            "max_output_tokens": 9,
        });
        let request = chat_request(&body, &"m".into(), chat_messages(&body).unwrap());
        assert_eq!(
            request["messages"],
            json!([
                {"role": "system", "content": "be"},
                {"role": "user", "content": [{"type": "text", "text": "q"},
                    {"type": "image_url", "image_url": {"url": "data:x", "detail": "low"}}]},
                {"role": "assistant", "content": null, "tool_calls": [
                    {"id": "a", "type": "function", "function": {"name": "f",
                        "arguments": "{\"\\u00e9\": [1, 2.0]}"}},
                    {"id": "b", "type": "custom", "custom": {"name": "g", "input": "i"}, "namespace": "n"}]},
                {"role": "tool", "tool_call_id": "a", "content": "r"},
                {"role": "tool", "tool_call_id": "b", "content": "{\"x\": 1}"},
            ])
        );
        assert_eq!(request["tools"][0]["function"]["name"], "f");
        let choice = json!({"type": "function", "function": {"name": "f", "namespace": "z"}});
        assert_eq!(request["tool_choice"], choice);
        assert_eq!(request["max_tokens"], 9);
    }

    #[test]
    fn unusable_input_is_refused() {
        // Python's strip() also takes away the separators U+001C to U+001F.
        assert!(chat_messages(&json!({"input": "\u{1c} \u{85}"}))
            .unwrap()
            .is_empty());
        for (input, why) in [
            (json!(5), "input must be a string or a list"),
            (json!(["a"]), "input items must be objects"),
            (
                json!([{"type": "item_reference"}]),
                "unsupported input item type",
            ),
            (
                json!([{"role": "tool", "content": "d"}]),
                "unsupported message role",
            ),
            (
                json!([{"role": "user", "content": [{"type": "input_file"}]}]),
                "unsupported message content type",
            ),
            (
                json!([{"role": "user", "content": [{"type": "input_image", "image_url": "u",
                "detail": "big"}]}]),
                "input_image requires an image_url and a valid detail",
            ),
            (
                json!([{"role": "user", "content": [{"type": "input_image", "image_url": "\u{1f}"}]}]),
                "input_image requires an image_url and a valid detail",
            ),
        ] {
            assert_eq!(chat_messages(&json!({"input": input})).unwrap_err(), why);
        }
    }

    #[tokio::test]
    async fn a_streamed_tool_call_becomes_ordered_events() {
        let call = |call: Value| delta(json!({"tool_calls": [call]}));
        let chunks = [
            call(json!({"index": 0, "id": "c1", "function": {"name": "f", "arguments": "{\"a\""}})),
            call(
                json!({"index": 1, "id": "c2", "type": "custom", "custom": {"name": "g", "input": "é"}}),
            ),
            call(json!({"index": 0, "function": {"arguments": ":1}"}})),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
        ];
        let events = events(&answer(200, frames(&chunks), true).await.1);
        let kinds: Vec<&str> = events.iter().map(|e| e["type"].as_str().unwrap()).collect();
        assert_eq!(
            kinds,
            [
                "response.created",
                "response.in_progress",
                "response.output_item.added",
                "response.function_call_arguments.delta",
                "response.output_item.added",
                "response.custom_tool_call_input.delta",
                "response.function_call_arguments.delta",
                "response.function_call_arguments.done",
                "response.output_item.done",
                "response.custom_tool_call_input.done",
                "response.output_item.done",
                "response.completed",
            ]
        );
        assert!(events
            .iter()
            .enumerate()
            .all(|(n, e)| e["sequence_number"] == n));
        let output = &events[11]["response"]["output"];
        assert_eq!(output[0]["arguments"], "{\"a\":1}");
        assert_eq!(
            (&output[1]["call_id"], &output[1]["input"]),
            (&json!("c2"), &json!("é"))
        );
    }

    #[tokio::test]
    async fn a_broken_or_cut_stream_is_never_completed() {
        let text = delta(json!({"content": "a"}));
        let cut = json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]});
        for (sent, end) in [
            (frames(&[text.clone(), cut]), "response.incomplete"),
            (frames(std::slice::from_ref(&text)), "response.failed"),
            (
                frames(&[text, json!({"error": {"message": "boom"}})]),
                "response.failed",
            ),
            ("data: {\n\n".into(), "response.failed"),
        ] {
            let events = events(&answer(200, sent, true).await.1);
            assert_eq!(events.last().unwrap()["type"], end);
        }
    }

    /// Python counts true and false among the whole numbers.
    #[tokio::test]
    async fn an_index_may_be_a_bool() {
        let chunk = json!({"choices": [{"index": false, "finish_reason": "tool_calls", "delta": {
            "tool_calls": [{"index": true, "id": "a", "function": {"name": "f", "arguments": "{}"}}]}}]});
        let events = events(&answer(200, frames(&[chunk]), true).await.1);
        let response = &events.last().unwrap()["response"];
        assert_eq!(response["status"], "completed");
        assert_eq!(response["output"][0]["name"], "f");
    }

    #[tokio::test]
    async fn the_chat_route_hears_what_the_caller_may_not_do() {
        for stream in [false, true] {
            for without in [None, Some("desktop")] {
                let (tell, mut told) = mpsc::unbounded_channel();
                let chat = move |headers: HeaderMap| async move {
                    tell.send(header_text(&headers, "mios-without")).unwrap();
                    "{}"
                };
                let app = beside(post(chat)).await;
                let body = json!({"input": "hi", "stream": stream}).to_string();
                ctx::scope(async {
                    without.map(|without| ctx::set(Without(without.into())));
                    let reply = respond(&app, &HeaderMap::new(), body.as_bytes()).await;
                    let _ = axum::body::to_bytes(reply.unwrap().into_body(), usize::MAX).await;
                })
                .await;
                let got = told.recv().await.unwrap();
                assert_eq!(got.as_deref(), without, "stream {stream}");
            }
        }
    }

    #[tokio::test]
    async fn a_whole_completion_is_checked_first() {
        let reply = |message: Value, usage: Value| {
            json!({"choices": [{"message": message, "finish_reason": "stop"}], "usage": usage})
                .to_string()
        };
        let usage = json!({"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5});
        let message = json!({"content": "hé", "reasoning": "why"});
        let (status, body) = answer(200, reply(message.clone(), usage), false).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!((status, &body["output_text"]), (200, &json!("hé")));
        assert_eq!(body["output"][0]["type"], "reasoning");
        assert_eq!(body["usage"]["input_tokens"], 3);
        for (upstream, sent, status, part) in [
            (
                200,
                reply(json!({"content": " "}), Value::Null),
                503,
                "returned no output",
            ),
            (
                200,
                reply(json!({"content": "\u{a0}\u{1c}"}), Value::Null),
                503,
                "returned no output",
            ),
            (
                200,
                reply(
                    json!({"tool_calls": [{"function": {"name": "\u{1c}"}}]}),
                    Value::Null,
                ),
                502,
                "malformed tool calls",
            ),
            (
                200,
                reply(message, json!({"prompt_tokens": -1})),
                502,
                "malformed token usage",
            ),
            (
                200,
                reply(
                    json!({"tool_calls": [{"function": {"name": " "}}]}),
                    Value::Null,
                ),
                502,
                "malformed tool calls",
            ),
            (200, "<html>".into(), 502, "backend is unavailable"),
            (
                400,
                json!({"error": {"message": "too long"}}).to_string(),
                400,
                "too long",
            ),
            (500, "[1]".into(), 500, "rejected the request"),
        ] {
            let (got, body) = answer(upstream, sent, false).await;
            assert!(got == status && body.contains(part), "{got} {body}");
        }
    }

    #[tokio::test]
    async fn a_quiet_model_gives_heartbeats_and_leaving_stops_it() {
        let (out, pieces) = mpsc::channel::<Result<String, Infallible>>(1);
        let kept = Arc::new(Mutex::new(Some(pieces)));
        let app = beside(post(move || async move {
            let pieces: mpsc::Receiver<_> = kept.lock().unwrap().take().unwrap();
            Body::from_stream(futures_util::stream::unfold(pieces, |mut pieces| async {
                pieces.recv().await.map(|piece| (piece, pieces))
            }))
        }))
        .await;
        let body = br#"{"input": "hi", "stream": true}"#;
        let reply = respond(&app, &HeaderMap::new(), body).await.unwrap();
        let (seen, twice) = oneshot::channel();
        let reader = tokio::spawn(async move {
            let mut text = String::new();
            let mut parts = reply.into_body().into_data_stream();
            while text.matches("event: response.in_progress").count() < 3 {
                text += std::str::from_utf8(&parts.next().await.unwrap().unwrap()).unwrap();
            }
            seen.send(()).unwrap();
        });
        let limit = Duration::from_secs(10);
        tokio::time::timeout(limit, twice).await.unwrap().unwrap();
        reader.await.unwrap();
        tokio::time::timeout(limit, out.closed()).await.unwrap();
    }
}
