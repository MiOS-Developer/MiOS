// AI-hint: Turns harness, chat, Responses, A2A and MCP task frames into loop.v1 events and their projections; refuses credentials and unproven success.
// AI-related: usr/lib/mios/mios_translate.py, usr/libexec/mios/mios-mcp-server
use crate::support::{self, Json};
use std::io::{Read, Write};

pub const TOOLS: &[crate::Tool] = &[("mios_translate.py", main)];

const DOC: &str = "Translate agent frames between wire formats.\n\n\
  translate   read {\"source\", \"frames\", ...} as JSON on stdin, print the loop.v1 result\n\
  strip-ansi  copy stdin to stdout without terminal escape sequences\n\n\
A refused request exits 1 with the reason on stderr.";

type Res<T> = Result<T, String>;
type Reader = fn(&[Json]) -> Res<Vec<Json>>;

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    if let Some(code) = support::standard_flags("mios_translate.py", DOC, args) {
        return code;
    }
    let work: fn(&str) -> Res<String> = match args {
        [verb] if verb == "translate" => |text| {
            let request = parse(text).map_err(|e| format!("INVALID TRANSLATE REQUEST: {e}"))?;
            Ok(translate(&request)?.dumps(false, true) + "\n")
        },
        [verb] if verb == "strip-ansi" => strip_ansi,
        _ => {
            eprintln!("usage: mios_translate.py translate|strip-ansi < INPUT");
            return 2;
        }
    };
    let mut input = Vec::new();
    let done = std::io::stdin()
        .read_to_end(&mut input)
        .map_err(|e| e.to_string())
        .and_then(|_| work(&String::from_utf8_lossy(&input)))
        .and_then(|out| {
            let mut stdout = std::io::stdout();
            stdout
                .write_all(out.as_bytes())
                .and_then(|()| stdout.flush())
                .map_err(|e| e.to_string())
        });
    match done {
        Ok(()) => 0,
        Err(reason) => {
            eprintln!("{reason}");
            1
        }
    }
}

pub fn strip_ansi(text: &str) -> Result<String, String> {
    let escape = regex::Regex::new(r"\x1b(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~]|\].*?(?:\x1b\\|\x07))")
        .map_err(|e| e.to_string())?;
    Ok(escape.replace_all(text, "").into_owned())
}

/// `Json::parse` with exact numbers. serde_json may miss a float's last digit and reads -0 as a
/// float, so each float is parsed here and the text given to serde_json carries its index instead.
fn parse(text: &str) -> Res<Json> {
    Json::parse(text).map_err(|e| e.to_string())?;
    let token = regex::Regex::new(r#"(?s)"(?:[^"\\]|\\.)*"|-?[0-9][-+.0-9eE]*"#)
        .map_err(|e| e.to_string())?;
    let mut floats: Vec<f64> = Vec::new();
    let marked = token.replace_all(text, |found: &regex::Captures| {
        let token = &found[0];
        if token.starts_with('"') {
            return token.to_owned();
        }
        if let Ok(whole) = token.parse::<i64>() {
            return whole.to_string();
        }
        floats.push(token.parse().unwrap_or(f64::NAN));
        format!("{}.5", floats.len() - 1)
    });
    let mut tree = Json::parse(&marked).map_err(|e| e.to_string())?;
    restore(&mut tree, &floats);
    Ok(tree)
}

fn restore(value: &mut Json, floats: &[f64]) {
    match value {
        Json::Float(index) => *index = floats.get(*index as usize).copied().unwrap_or(f64::NAN),
        Json::List(rows) => rows.iter_mut().for_each(|row| restore(row, floats)),
        Json::Dict(rows) => rows.iter_mut().for_each(|row| restore(&mut row.1, floats)),
        _ => {}
    }
}

fn s(text: impl Into<String>) -> Json {
    Json::Str(text.into())
}

macro_rules! row {
    ($($key:literal: $value:expr),* $(,)?) => {
        Json::Dict(vec![$(($key.to_owned(), $value)),*])
    };
}

fn unknown<T>(what: &str, kind: Option<&Json>) -> Res<T> {
    Err(format!("{what}: {}", text_of(kind.unwrap_or(&Json::Null))))
}

fn set(target: &mut Json, key: &str, value: Json) {
    if let Json::Dict(rows) = target {
        match rows.iter_mut().find(|row| row.0 == key) {
            Some(row) => row.1 = value,
            None => rows.push((key.to_owned(), value)),
        }
    }
}

/// A member of something that has to be an object.
fn field<'a>(value: &'a Json, key: &str) -> Res<Option<&'a Json>> {
    match value {
        Json::Dict(_) => Ok(value.get(key)),
        _ => Err(format!("MALFORMED FRAME: no object to read {key} from")),
    }
}

/// `field`, with null, false, zero and empty values read as absent.
fn filled<'a>(value: &'a Json, key: &str) -> Res<Option<&'a Json>> {
    Ok(field(value, key)?.filter(|v| truthy(v)))
}

fn need<'a>(value: &'a Json, key: &str, missing: &str) -> Res<&'a Json> {
    filled(value, key)?.ok_or_else(|| missing.to_owned())
}

/// An array member; absent or empty reads as no rows, any other type is refused.
fn rows<'a>(value: &'a Json, key: &str) -> Res<&'a [Json]> {
    match filled(value, key)? {
        None => Ok(&[]),
        Some(Json::List(rows)) => Ok(rows),
        Some(_) => Err(format!("MALFORMED FRAME: {key} is not an array")),
    }
}

fn or(value: Option<&Json>, default: &str) -> Json {
    value.cloned().unwrap_or_else(|| s(default))
}

fn is(value: Option<&Json>, text: &str) -> bool {
    value.and_then(Json::as_str) == Some(text)
}

fn is_zero(value: &Json) -> bool {
    matches!(value, Json::Int(0) | Json::Bool(false))
        || matches!(value, Json::Float(n) if *n == 0.0)
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        number => !is_zero(number),
    }
}

/// Python's str(): existing consumers see non-string content in this form.
fn text_of(value: &Json) -> String {
    match value {
        Json::Str(text) => text.clone(),
        other => repr(other),
    }
}

fn repr(value: &Json) -> String {
    let join = |rows: Vec<String>| rows.join(", ");
    match value {
        Json::Null => "None".into(),
        Json::Bool(value) => if *value { "True" } else { "False" }.into(),
        Json::Str(text) => {
            let mark = if text.contains('\'') && !text.contains('"') {
                '"'
            } else {
                '\''
            };
            let mut out = String::from(mark);
            for c in text.chars() {
                match c {
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if c == '\\' || c == mark => out.extend(['\\', c]),
                    c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push(mark);
            out
        }
        Json::List(rows) => format!("[{}]", join(rows.iter().map(repr).collect())),
        Json::Dict(rows) => {
            let pair =
                |(key, value): &(String, Json)| format!("{}: {}", repr(&s(key)), repr(value));
            format!("{{{}}}", join(rows.iter().map(pair).collect()))
        }
        number => number.dumps(false, false),
    }
}

struct State {
    event: &'static str,
    a2a: &'static str,
    /// MCP tasks cannot say "submitted".
    mcp: Option<&'static str>,
}

const fn state(event: &'static str, a2a: &'static str, mcp: Option<&'static str>) -> State {
    State { event, a2a, mcp }
}

// A reverse lookup takes the first match, so MCP "failed" reads as errored, never refused.
const STATES: [State; 7] = [
    state("queued", "TASK_STATE_SUBMITTED", None),
    state("working", "TASK_STATE_WORKING", Some("working")),
    state(
        "blocked",
        "TASK_STATE_INPUT_REQUIRED",
        Some("input_required"),
    ),
    state("delivered", "TASK_STATE_COMPLETED", Some("completed")),
    state("errored", "TASK_STATE_FAILED", Some("failed")),
    state("refused", "TASK_STATE_REJECTED", Some("failed")),
    state("cancelled", "TASK_STATE_CANCELED", Some("cancelled")),
];

/// The state `value` names in `wire`. A bare receipt is only ever "queued": it certifies no work.
fn state_from(wire: &str, value: &Json) -> Res<&'static State> {
    let text = text_of(value);
    let text = text.trim();
    let lower = text.to_lowercase();
    let event = match lower.as_str() {
        "submitted" => "queued",
        "in_progress" => "working",
        "input_required" | "incomplete" | "unverified" => "blocked",
        "completed" => "delivered",
        "failed" | "gate_failed" | "vacuous" | "timed_out" | "control_invalid" => "errored",
        "rejected" => "refused",
        "canceled" => "cancelled",
        other => other,
    };
    STATES
        .iter()
        .find(|state| {
            if lower == "received" {
                return state.event == "queued";
            }
            match wire {
                "a2a" => state.a2a == text,
                "mcp_tasks" => state.mcp == Some(&lower),
                _ => state.event == event,
            }
        })
        .ok_or_else(|| format!("Unknown {wire} task state: {text}"))
}

fn plain_key(key: &str) -> String {
    key.to_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

fn credential_key(value: &Json) -> Option<&String> {
    match value {
        Json::Dict(rows) => rows.iter().find_map(|(key, inner)| {
            let secret = matches!(
                plain_key(key).as_str(),
                "apikey"
                    | "xapikey"
                    | "accesstoken"
                    | "refreshtoken"
                    | "authorization"
                    | "clientsecret"
                    | "password"
                    | "privatekey"
            );
            if secret {
                Some(key)
            } else {
                credential_key(inner)
            }
        }),
        Json::List(rows) => rows.iter().find_map(credential_key),
        _ => None,
    }
}

fn detect_source(frame: &Json) -> Option<&'static str> {
    let has = |key| frame.get(key).is_some();
    let text = |key| frame.get(key).and_then(Json::as_str).unwrap_or_default();
    let (object, kind, status) = (text("object"), text("type"), frame.get("status"));
    if has("event") {
        return Some("agy");
    }
    if object == "response" || kind.starts_with("response.") {
        return Some("openai");
    }
    if matches!(object, "chat.completion" | "chat.completion.chunk")
        || has("tool_call_id")
        || has("tool_calls")
    {
        return Some("openai_chat");
    }
    if matches!(kind, "result" | "system" | "assistant" | "user")
        && (has("message") || has("result") || has("is_error"))
    {
        return Some("claude");
    }
    if matches!(kind, "function_call" | "function_call_output") {
        return Some("openai");
    }
    if let ("message", Some(Json::List(blocks))) = (kind, frame.get("content")) {
        let any = |name| blocks.iter().any(|block| is(block.get("type"), name));
        if any("output_text") || any("input_text") {
            return Some("openai");
        }
        if any("text") {
            return Some("claude");
        }
    }
    if has("messageId")
        || matches!(text("role"), "ROLE_AGENT" | "ROLE_USER")
        || matches!(frame.get("parts"), Some(Json::List(_)))
        || status
            .and_then(|v| v.get("state"))
            .is_some_and(|v| text_of(v).starts_with("TASK_STATE_"))
        || (has("taskId") && has("contextId"))
            && (status.is_some() || has("history") || has("artifacts"))
    {
        return Some("a2a");
    }
    if has("taskId")
        && STATES
            .iter()
            .any(|row| row.mcp.is_some_and(|name| is(status, name)))
    {
        return Some("mcp_tasks");
    }
    (text("schema") == "loop.v1"
        || has("events")
        || matches!(
            text("kind"),
            "text" | "tool_call" | "tool_output" | "terminal" | "handoff"
        ))
    .then_some("loop.v1")
}

fn text_event(role: Json, text: Json) -> Json {
    row! { "kind": s("text"), "role": role, "text": text }
}

fn output_event(call_id: Json, output: Json) -> Json {
    row! { "kind": s("tool_output"), "call_id": call_id, "output": output }
}

fn terminal(status: &str, text: Json, error: Json) -> Json {
    row! { "kind": s("terminal"), "status": s(status), "text": text, "error": error }
}

fn call_event(call_id: Json, name: &Json, arguments: Json) -> Res<Json> {
    let mut event = row! {
        "kind": s("tool_call"),
        "call_id": call_id,
        "name": name.clone(),
        "arguments": arguments,
    };
    let name = name
        .as_str()
        .ok_or("MALFORMED FRAME: tool name is not a string")?;
    if let Some(agent) = name.strip_prefix("transfer_to_") {
        set(&mut event, "handoff_agent", s(agent));
    }
    Ok(event)
}

fn arguments(value: Option<&Json>) -> Res<Json> {
    match value {
        Some(Json::Str(text)) => parse(text).map_err(|_| "MALFORMED TOOL ARGUMENTS".to_owned()),
        Some(value @ Json::Dict(_)) => Ok(value.clone()),
        _ => Ok(row! {}),
    }
}

fn agy(frame: &Json) -> Res<Vec<Json>> {
    let event = field(frame, "event")?;
    if event.is_none() && frame.get("status").is_some() {
        return agy_result(frame);
    }
    match event.and_then(Json::as_str) {
        Some("init") => Ok(vec![]),
        Some("step_update") => match frame.get("step_update") {
            Some(step @ Json::Dict(_)) => agy_step(frame, step),
            _ => Err("AGY STEP MISSING".into()),
        },
        Some("result") => agy_result(frame.get("result").unwrap_or(&Json::Null)),
        _ => unknown("AGY UNKNOWN EVENT", event),
    }
}

fn agy_result(result: &Json) -> Res<Vec<Json>> {
    if !matches!(result, Json::Dict(_)) {
        return Err("AGY RESULT MISSING".into());
    }
    let good = is(result.get("status"), "SUCCESS");
    Ok(vec![terminal(
        if good { "delivered" } else { "errored" },
        or(filled(result, "response")?, ""),
        result.get("error").cloned().unwrap_or(Json::Null),
    )])
}

fn agy_step(frame: &Json, step: &Json) -> Res<Vec<Json>> {
    let kind = step.get("step_type");
    match kind.and_then(Json::as_str) {
        Some("agent_response") => Ok(filled(step, "text_delta")?
            .map(|text| text_event(s("assistant"), text.clone()))
            .into_iter()
            .collect()),
        Some("tool") if is(step.get("state"), "DONE") => {
            let none = row! {};
            let info = filled(step, "tool_info")?.unwrap_or(&none);
            let call_id = filled(step, "call_id")?.cloned().unwrap_or_else(|| {
                let session = frame
                    .get("conversation_id")
                    .map_or("session".into(), text_of);
                let index = step.get("step_index").map_or("0".into(), text_of);
                s(format!("agy:{session}:{index}"))
            });
            let name = match filled(step, "tool_name")? {
                Some(name) => name,
                None => need(info, "name", "AGY TOOL NAME MISSING")?,
            };
            let mut events = vec![row! {
                "kind": s("tool_call"),
                "call_id": call_id.clone(),
                "name": name.clone(),
                "arguments": filled(info, "parameters")?.cloned().unwrap_or(row! {}),
            }];
            if let Some(output) = info.get("output").filter(|v| **v != Json::Null) {
                events.push(output_event(call_id, output.clone()));
            }
            Ok(events)
        }
        Some("tool" | "subagent" | "user_input" | "system_message") => Ok(vec![]),
        _ => unknown("AGY UNKNOWN STEP TYPE", kind),
    }
}

fn claude(frame: &Json) -> Res<Vec<Json>> {
    let kind = field(frame, "type")?;
    match kind.and_then(Json::as_str) {
        Some("system") => Ok(vec![]),
        Some(kind @ ("assistant" | "user")) => {
            let message = frame.get("message").unwrap_or(&Json::Null);
            if !matches!(message, Json::Dict(_)) {
                return Err("CLAUDE MESSAGE MISSING".into());
            }
            let Some(Json::List(blocks)) = message.get("content") else {
                return Err("CLAUDE CONTENT MISSING".into());
            };
            let role = or(filled(message, "role")?, kind);
            blocks
                .iter()
                .map(|block| claude_block(block, &role))
                .collect()
        }
        Some("result") => Ok(claude_result(frame)),
        None if kind.is_none() && frame.get("result").is_some() => Ok(claude_result(frame)),
        _ => unknown("CLAUDE UNKNOWN EVENT", kind),
    }
}

fn claude_result(frame: &Json) -> Vec<Json> {
    let text = or(frame.get("result").filter(|v| truthy(v)), "");
    vec![if frame.get("is_error") == Some(&Json::Bool(true)) {
        terminal("errored", s(""), text)
    } else {
        terminal("delivered", text, Json::Null)
    }]
}

fn claude_block(block: &Json, role: &Json) -> Res<Json> {
    let kind = field(block, "type")?;
    match kind.and_then(Json::as_str) {
        Some("text") => match block.get("text") {
            None | Some(Json::Null) => Err("CLAUDE TEXT MISSING".into()),
            Some(text) => Ok(text_event(role.clone(), text.clone())),
        },
        Some("tool_use") => Ok(row! {
            "kind": s("tool_call"),
            "call_id": need(block, "id", "CLAUDE TOOL ID MISSING")?.clone(),
            "name": need(block, "name", "CLAUDE TOOL NAME MISSING")?.clone(),
            "arguments": filled(block, "input")?.cloned().unwrap_or(row! {}),
        }),
        Some("tool_result") => Ok(output_event(
            need(block, "tool_use_id", "CLAUDE TOOL RESULT ID MISSING")?.clone(),
            block.get("content").cloned().unwrap_or(Json::Null),
        )),
        _ => unknown("CLAUDE UNKNOWN CONTENT", kind),
    }
}

fn responses_item(item: &Json) -> Res<Vec<Json>> {
    let kind = field(item, "type")?;
    match kind.and_then(Json::as_str) {
        Some("message") => {
            let Some(Json::List(blocks)) = item.get("content") else {
                return Err("RESPONSES MESSAGE CONTENT MISSING".into());
            };
            let role = or(filled(item, "role")?, "assistant");
            let event = |block: &Json| {
                let kind = field(block, "type")?;
                match (kind.and_then(Json::as_str), block.get("text")) {
                    (Some("output_text" | "input_text"), None | Some(Json::Null)) => {
                        Err("RESPONSES TEXT MISSING".into())
                    }
                    (Some("output_text" | "input_text"), Some(text)) => {
                        Ok(text_event(role.clone(), text.clone()))
                    }
                    _ => unknown("RESPONSES UNKNOWN CONTENT", kind),
                }
            };
            blocks.iter().map(event).collect()
        }
        Some("function_call") => {
            let call_id = need(item, "call_id", "RESPONSES CALL ID MISSING")?;
            let name = need(item, "name", "RESPONSES FUNCTION NAME MISSING")?;
            let given = item.get("arguments").filter(|v| **v != Json::Null);
            let given = given.ok_or("RESPONSES ARGUMENTS MISSING")?;
            Ok(vec![call_event(
                call_id.clone(),
                name,
                arguments(Some(given))?,
            )?])
        }
        Some("function_call_output") => {
            let call_id = need(item, "call_id", "RESPONSES OUTPUT CALL ID MISSING")?;
            let output = item.get("output").ok_or("RESPONSES OUTPUT MISSING")?;
            Ok(vec![output_event(call_id.clone(), output.clone())])
        }
        _ => unknown("RESPONSES UNKNOWN ITEM", kind),
    }
}

fn responses(frame: &Json) -> Res<Vec<Json>> {
    let end = |good: bool, holder: &Json| {
        let error = holder.get("error");
        let message = error.and_then(|e| e.get("message")).cloned();
        let good = good && !error.is_some_and(truthy);
        terminal(
            if good { "delivered" } else { "errored" },
            s(""),
            message.unwrap_or(Json::Null),
        )
    };
    if is(field(frame, "object")?, "response") {
        let Some(Json::List(output)) = frame.get("output") else {
            return Err("RESPONSES OUTPUT ARRAY MISSING".into());
        };
        let mut events = each(output, responses_item)?;
        events.push(end(is(frame.get("status"), "completed"), frame));
        return Ok(events);
    }
    let kind = frame.get("type");
    match kind.and_then(Json::as_str) {
        Some("response.output_item.done") => match frame.get("item") {
            Some(item @ Json::Dict(_)) => responses_item(item),
            _ => Err("RESPONSES STREAM ITEM MISSING".into()),
        },
        Some(kind @ ("response.completed" | "response.failed")) => {
            let none = row! {};
            let response = filled(frame, "response")?.unwrap_or(&none);
            field(response, "error")?;
            Ok(vec![end(kind == "response.completed", response)])
        }
        Some("response.output_item.added" | "response.output_text.delta") => Ok(vec![]),
        Some("message" | "function_call" | "function_call_output") => responses_item(frame),
        _ => unknown("RESPONSES UNKNOWN EVENT", kind),
    }
}

fn chat_message(frame: &Json) -> Res<Vec<Json>> {
    if is(field(frame, "role")?, "tool") {
        return Ok(vec![output_event(
            or(filled(frame, "tool_call_id")?, ""),
            frame.get("content").cloned().unwrap_or(Json::Null),
        )]);
    }
    let mut events = chat_text(frame)?;
    if let Some(Json::List(calls)) = frame.get("tool_calls") {
        for call in calls {
            let function = field(call, "function")?.unwrap_or(&Json::Null);
            if !matches!(function, Json::Dict(_)) {
                return Err("CHAT TOOL FUNCTION MISSING".into());
            }
            let call_id = need(call, "id", "CHAT TOOL ID MISSING")?;
            let name = need(function, "name", "CHAT TOOL NAME MISSING")?;
            let given = function.get("arguments").ok_or("CHAT ARGUMENTS MISSING")?;
            events.push(call_event(call_id.clone(), name, arguments(Some(given))?)?);
        }
    }
    Ok(events)
}

fn chat_text(message: &Json) -> Res<Vec<Json>> {
    let role = or(filled(message, "role")?, "assistant");
    Ok(filled(message, "content")?
        .map(|content| text_event(role, s(text_of(content))))
        .into_iter()
        .collect())
}

fn chat_finish(reason: &Json) -> Json {
    match reason.as_str() {
        Some("stop" | "tool_calls") => terminal("delivered", s(""), Json::Null),
        _ => terminal(
            "errored",
            s(""),
            s(format!("CHAT FINISH REASON: {}", text_of(reason))),
        ),
    }
}

#[derive(Clone, Default)]
struct Call {
    id: Option<Json>,
    name: Option<Json>,
    arguments: String,
}

/// Streamed tool calls arrive in fragments keyed by index; they become events when the choice ends.
fn chat_flush(pending: &mut Vec<Option<Call>>, events: &mut Vec<Json>) -> Res<()> {
    for call in std::mem::take(pending).into_iter().flatten() {
        let (Some(id), Some(name)) = (call.id, call.name) else {
            return Err("CHAT STREAM TOOL ID OR NAME MISSING".into());
        };
        let given = (!call.arguments.is_empty()).then_some(Json::Str(call.arguments));
        events.push(call_event(id, &name, arguments(given.as_ref())?)?);
    }
    Ok(())
}

fn chat_delta(delta: &Json, pending: &mut Vec<Option<Call>>) -> Res<()> {
    let Some(Json::List(calls)) = delta.get("tool_calls") else {
        return Ok(());
    };
    for call in calls {
        let index = match field(call, "index")? {
            None => 0,
            Some(Json::Int(index @ 0..=255)) => *index as usize,
            Some(_) => return Err("CHAT TOOL INDEX OUT OF RANGE".into()),
        };
        if pending.len() <= index {
            pending.resize(index + 1, None);
        }
        let slot = pending[index].get_or_insert_default();
        if let Some(id) = filled(call, "id")? {
            slot.id = Some(id.clone());
        }
        if let Some(function) = filled(call, "function")? {
            if let Some(name) = filled(function, "name")? {
                slot.name = Some(name.clone());
            }
            if let Some(part) = filled(function, "arguments")? {
                slot.arguments
                    .push_str(part.as_str().ok_or("MALFORMED TOOL ARGUMENTS")?);
            }
        }
    }
    Ok(())
}

fn chat(frames: &[Json]) -> Res<Vec<Json>> {
    let (mut events, mut pending, none) = (Vec::new(), Vec::new(), row! {});
    for frame in frames {
        let object = field(frame, "object")?.and_then(Json::as_str);
        let streamed = object == Some("chat.completion.chunk");
        if !streamed {
            chat_flush(&mut pending, &mut events)?;
        }
        if !streamed && object != Some("chat.completion") {
            events.extend(chat_message(frame)?);
            continue;
        }
        for choice in rows(frame, "choices")? {
            let finish = filled(choice, "finish_reason")?;
            if streamed {
                let delta = filled(choice, "delta")?.unwrap_or(&none);
                events.extend(chat_text(delta)?);
                chat_delta(delta, &mut pending)?;
                if finish.is_some() {
                    chat_flush(&mut pending, &mut events)?;
                }
            } else {
                let message = filled(choice, "message")?.unwrap_or(&none);
                events.extend(chat_message(message)?);
            }
            events.extend(finish.map(chat_finish));
        }
    }
    chat_flush(&mut pending, &mut events)?;
    Ok(events)
}

/// Proof that a gate ran both ways on a real change and left the tree as it was.
fn proven(evidence: Option<&Json>) -> bool {
    let Some(evidence) = evidence else {
        return false;
    };
    let yes = |key| evidence.get(key) == Some(&Json::Bool(true));
    matches!(evidence.get("diff_bytes"), Some(Json::Int(1..)))
        && yes("positive")
        && yes("negative")
        && yes("tree_restored")
        && evidence.get("exit_code") == Some(&Json::Int(0))
        && !evidence.get("timed_out").is_some_and(truthy)
}

fn task_evidence(frame: &Json) -> Res<Option<&Json>> {
    for artifact in rows(frame, "artifacts")? {
        for part in rows(artifact, "parts")? {
            let evidence = field(part, "data")?.and_then(|data| data.get("gate_evidence"));
            if proven(evidence) {
                return Ok(evidence);
            }
        }
    }
    Ok(None)
}

fn a2a(frame: &Json) -> Res<Vec<Json>> {
    let mut events = Vec::new();
    if !matches!(frame, Json::Dict(_)) {
        return Ok(events);
    }
    let status = frame.get("status");
    let received = |v: Option<&Json>| {
        v.and_then(Json::as_str)
            .is_some_and(|text| text.to_lowercase() == "received")
    };
    if received(status) || received(frame.get("receipt").and_then(|r| r.get("status"))) {
        return Ok(vec![terminal("queued", s(""), Json::Null)]);
    }

    if let Some(Json::List(parts)) = frame.get("parts") {
        let role = text_of(frame.get("role").unwrap_or(&Json::Null)).to_uppercase();
        let user = matches!(role.as_str(), "ROLE_USER" | "USER");
        let role = if user { "user" } else { "assistant" };
        for (index, part) in parts.iter().enumerate() {
            events.extend(a2a_part(part, index, role, frame.get("messageId"))?);
        }
    }

    if let Some(state) = status.and_then(|v| v.get("state")) {
        if truthy(state) {
            let event = state_from("a2a", state)?.event;
            let evidence = task_evidence(frame)?;
            let task_id = filled(frame, "id")?.or(frame.get("taskId"));
            let context = ("context_id", or(frame.get("contextId"), ""));
            let failure = format!("Task state: {}", text_of(state));
            events.push(task_event(event, task_id, Some(context), evidence, failure));
        }
        for artifact in rows(frame, "artifacts")? {
            let id = filled(artifact, "artifactId")?.or(artifact.get("id"));
            let id = or(id.filter(|v| truthy(v)), "artifact");
            for part in rows(artifact, "parts")? {
                match (part.get("data"), part.get("text")) {
                    (Some(data), _) if data.get("gate_evidence").is_some() => {}
                    (Some(data), _) => events.push(output_event(id.clone(), data.clone())),
                    (None, Some(text)) => {
                        events.push(text_event(s("assistant"), s(text_of(text))));
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(Json::List(history)) = frame.get("history") {
        events.extend(each(history, a2a)?);
    }
    Ok(events)
}

fn a2a_part(part: &Json, index: usize, role: &str, id: Option<&Json>) -> Res<Option<Json>> {
    if let Some(text) = part.get("text") {
        let mut event = text_event(s(role), s(text_of(text)));
        set(&mut event, "message_id", or(id, ""));
        return Ok(Some(event));
    }
    let Some(data) = part.get("data") else {
        return Ok(None);
    };
    let call_id = |holder: &Json| -> Res<Json> {
        let id = filled(holder, "call_id")?.or(filled(holder, "id")?);
        Ok(or(id, &format!("call_{index}")))
    };
    Ok(Some(if let Some(call) = data.get("tool_call") {
        let given = arguments(field(call, "arguments")?)?;
        call_event(call_id(call)?, &or(call.get("name"), ""), given)?
    } else if let Some(output) = data.get("tool_output") {
        let id = call_id(output)?;
        output_event(id, output.get("output").cloned().unwrap_or(Json::Null))
    } else {
        output_event(s(format!("data_{index}")), data.clone())
    }))
}

/// The terminal event of a remote task; without proof its "completed" is only "unverified".
fn task_event(
    event: &str,
    task_id: Option<&Json>,
    context: Option<(&str, Json)>,
    evidence: Option<&Json>,
    failure: String,
) -> Json {
    let good = event == "delivered" && proven(evidence);
    let status = if event == "delivered" && !good {
        "unverified"
    } else {
        event
    };
    let mut row = row! {
        "kind": s("terminal"),
        "status": s(status),
        "text": s(""),
        "task_id": or(task_id, ""),
    };
    if let Some((key, value)) = context {
        set(&mut row, key, value);
    }
    set(
        &mut row,
        "evidence",
        evidence.cloned().unwrap_or(Json::Null),
    );
    set(
        &mut row,
        "error",
        if good { Json::Null } else { s(failure) },
    );
    row
}

fn mcp_task(frame: &Json) -> Res<Vec<Json>> {
    if !matches!(frame, Json::Dict(_)) {
        return Ok(vec![]);
    }
    let status = need(frame, "status", "MCP TASK STATUS MISSING")?;
    let event = state_from("mcp_tasks", status)?.event;
    let evidence = match filled(frame, "metadata")? {
        Some(metadata) => field(metadata, "gate_evidence")?,
        None => None,
    };
    let task_id = filled(frame, "taskId")?.or(frame.get("id"));
    let failure = format!("MCP task: {}", text_of(status));
    Ok(vec![task_event(event, task_id, None, evidence, failure)])
}

fn loop_v1(frame: &Json) -> Res<Vec<Json>> {
    Ok(match frame.get("events") {
        Some(Json::List(events)) => events.clone(),
        _ if frame.get("kind").is_some() => vec![frame.clone()],
        _ => vec![],
    })
}

fn each(frames: &[Json], read: fn(&Json) -> Res<Vec<Json>>) -> Res<Vec<Json>> {
    let mut events = Vec::new();
    for frame in frames {
        events.extend(read(frame)?);
    }
    Ok(events)
}

fn responses_items(events: &[Json]) -> Vec<Json> {
    let call = |event: &Json, id: String, name: Json| {
        let given = match event.get("arguments") {
            None => "{}".into(),
            Some(value @ Json::Dict(_)) => value.dumps(false, false),
            Some(value) => text_of(value),
        };
        row! {
            "type": s("function_call"),
            "call_id": or(event.get("call_id"), &id),
            "name": name,
            "arguments": s(given),
        }
    };
    let item = |event: &Json| {
        Some(match event.get("kind")?.as_str()? {
            "text" => {
                let role = or(event.get("role"), "assistant");
                let said = is(Some(&role), "assistant");
                let part = row! {
                    "type": s(if said { "output_text" } else { "input_text" }),
                    "text": or(event.get("text"), ""),
                };
                row! {
                    "type": s("message"),
                    "role": role,
                    "content": Json::List(vec![part]),
                }
            }
            "tool_call" => call(event, String::new(), or(event.get("name"), "")),
            "tool_output" => row! {
                "type": s("function_call_output"),
                "call_id": or(event.get("call_id"), ""),
                "output": event.get("output").cloned().unwrap_or(Json::Null),
            },
            "handoff" => {
                let target = text_of(&or(event.get("target_agent"), ""));
                let id = format!("call_handoff_{target}");
                call(event, id, s(format!("transfer_to_{target}")))
            }
            _ => return None,
        })
    };
    events.iter().filter_map(item).collect()
}

fn a2a_items(events: &[Json], context: &str) -> Res<Vec<Json>> {
    let (mut items, mut index) = (Vec::new(), 0);
    for event in events {
        let context = if context.is_empty() {
            or(event.get("context_id"), "")
        } else {
            s(context)
        };
        let id = |prefix: &str| {
            let call_id = event.get("call_id").map_or(index.to_string(), text_of);
            s(format!("{prefix}_{call_id}"))
        };
        let call_id = or(event.get("call_id"), &format!("call_{index}"));
        let given = event.get("arguments").cloned().unwrap_or(row! {});
        let (message_id, role, part) = match event.get("kind").and_then(Json::as_str) {
            Some("text") => (
                or(filled(event, "message_id")?, &format!("msg_{index}")),
                if is(event.get("role"), "user") {
                    "ROLE_USER"
                } else {
                    "ROLE_AGENT"
                },
                row! { "text": or(event.get("text"), "") },
            ),
            Some("tool_call") => {
                let call = row! {
                    "name": or(event.get("name"), ""),
                    "call_id": call_id,
                    "arguments": given,
                };
                let data = row! { "tool_call": call };
                (id("call"), "ROLE_AGENT", row! { "data": data })
            }
            Some("tool_output") => {
                let output = event.get("output").cloned().unwrap_or(Json::Null);
                let output = row! { "call_id": call_id, "output": output };
                let data = row! { "tool_output": output };
                (id("out"), "ROLE_AGENT", row! { "data": data })
            }
            Some("handoff") => {
                let target = text_of(&or(event.get("target_agent"), ""));
                let name = s(format!("transfer_to_{target}"));
                let call = row! { "name": name, "arguments": given };
                let data = row! { "tool_call": call };
                let id = s(format!("handoff_{index}"));
                (id, "ROLE_AGENT", row! { "data": data })
            }
            Some("terminal") => {
                items.push(a2a_task(event, context)?);
                continue;
            }
            _ => continue,
        };
        let mut item = row! {
            "role": s(role),
            "messageId": message_id,
            "contextId": context,
            "parts": Json::List(vec![part]),
        };
        if is(event.get("kind"), "handoff") {
            let agent = or(event.get("target_agent"), "");
            set(&mut item, "metadata", row! { "agent": agent });
        }
        items.push(item);
        index += 1;
    }
    Ok(items)
}

/// The status a terminal event may claim outside, and whether its evidence goes with it.
fn claimed(event: &Json) -> (Json, bool) {
    let status = or(event.get("status"), "unverified");
    if !is(Some(&status), "delivered") {
        return (status, false);
    }
    match proven(event.get("evidence")) {
        true => (status, true),
        false => (s("unverified"), false),
    }
}

fn a2a_task(event: &Json, context: Json) -> Res<Json> {
    let (status, good) = claimed(event);
    let state = state_from("loop.v1", &status)?;
    let mut artifacts = Vec::new();
    if let Some(evidence) = event.get("evidence").filter(|_| good) {
        let data = row! { "gate_evidence": evidence.clone() };
        artifacts.push(row! {
            "artifactId": uuid4()?,
            "parts": Json::List(vec![row! { "data": data }]),
        });
    }
    let status = row! { "state": s(state.a2a), "timestamp": now() };
    Ok(row! {
        "id": task_id(event)?,
        "contextId": context,
        "status": status,
        "artifacts": Json::List(artifacts),
    })
}

fn mcp_items(events: &[Json]) -> Res<Vec<Json>> {
    let mut items = Vec::new();
    for event in events.iter().filter(|e| is(e.get("kind"), "terminal")) {
        let (status, good) = claimed(event);
        if matches!(status.as_str(), Some("queued" | "submitted")) {
            continue;
        }
        let state = state_from("loop.v1", &status)?
            .mcp
            .ok_or("RECEIPT INVARIANT VIOLATION: MCP tasks has no submitted/queued state")?;
        let proof = event.get("evidence").filter(|_| good);
        items.push(row! {
            "taskId": task_id(event)?,
            "status": s(state),
            "metadata": proof.map_or(row! {}, |e| row! { "gate_evidence": e.clone() }),
            "lastUpdatedAt": now(),
        });
    }
    Ok(items)
}

fn task_id(event: &Json) -> Res<Json> {
    filled(event, "task_id")?.cloned().map_or_else(uuid4, Ok)
}

fn uuid4() -> Res<Json> {
    std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .map(|id| s(id.trim()))
        .map_err(|e| format!("no random id: {e}"))
}

fn now() -> Json {
    s(chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.6f+00:00")
        .to_string())
}

const AGENT_ID: &str = "gen_ai.agent.id";
const AGENT_NAME: &str = "gen_ai.agent.name";
const CONVERSATION: &str = "gen_ai.conversation.id";
const OPERATION: &str = "gen_ai.operation.name";

/// Later frames override earlier ones; inside one frame the standard names win.
fn otel_attributes(frame: &Json, all: &mut Json) {
    if let Json::List(frames) = frame {
        for frame in frames {
            otel_attributes(frame, all);
        }
    }
    let mut own = row! {};
    let metadata = frame.get("metadata").unwrap_or(&Json::Null);
    for holder in [frame, metadata] {
        for name in [AGENT_ID, AGENT_NAME, CONVERSATION, OPERATION] {
            if let Some(value) = holder.get(name) {
                set(&mut own, name, s(text_of(value)));
            }
        }
    }
    let agent = frame.get("agent").filter(|v| v.as_str().is_some());
    for (name, value) in [
        (AGENT_NAME, metadata.get("agent").or(agent)),
        (AGENT_ID, metadata.get("agent_id")),
        (
            CONVERSATION,
            frame.get("contextId").or(frame.get("conversation_id")),
        ),
    ] {
        if let (None, Some(value)) = (own.get(name), value) {
            set(&mut own, name, s(text_of(value)));
        }
    }
    if let Json::Dict(rows) = own {
        for (name, value) in rows {
            set(all, &name, value);
        }
    }
}

/// What gate evidence makes of a claimed delivery.
fn verdict(evidence: &Json) -> Res<&'static str> {
    let on = |key| evidence.get(key).is_some_and(truthy);
    Ok(if filled(evidence, "timed_out")?.is_some() {
        "timed_out"
    } else if evidence.get("exit_code").is_some_and(|code| !is_zero(code)) {
        "errored"
    } else if evidence.get("tree_restored").is_some_and(|v| !truthy(v)) {
        "control_invalid"
    } else if !on("positive") || !on("negative") {
        "gate_failed"
    } else if evidence.get("diff_bytes").is_none_or(is_zero) {
        "vacuous"
    } else if proven(Some(evidence)) {
        "delivered"
    } else {
        "gate_failed"
    })
}

fn reader(source: &str) -> Option<Reader> {
    Some(match source {
        "agy" => |frames| each(frames, agy),
        "claude" => |frames| each(frames, claude),
        "openai" | "openai_responses" | "codex" => |frames| each(frames, responses),
        "openai_chat" | "chat_completions" | "openai_compatible" | "generic" => chat,
        "a2a" => |frames| each(frames, a2a),
        "mcp_tasks" => |frames| each(frames, mcp_task),
        "loop.v1" => |frames| each(frames, loop_v1),
        _ => return None,
    })
}

/// The error is the text of the exception the Python raised.
pub fn translate(request: &Json) -> Result<Json, String> {
    if !matches!(request, Json::Dict(_)) {
        return Err("INVALID TRANSLATE REQUEST".into());
    }
    let Some(Json::List(frames)) = request.get("frames") else {
        return Err("INVALID TRANSLATE REQUEST: frames must be a list".into());
    };
    let source = or(request.get("source"), "");
    let mut read = source.as_str().and_then(reader);
    if read.is_none() && !is(Some(&source), "auto") {
        return Err(format!("UNKNOWN SOURCE: {}", text_of(&source)));
    }
    if let Some(key) = frames.iter().find_map(credential_key) {
        return Err(format!("CREDENTIAL FIELD REFUSED: {key}"));
    }
    if read.is_none() {
        read = frames.iter().find_map(detect_source).and_then(reader);
    }
    let mut events = read.ok_or("AUTO DETECTION FAILED: no known frame shape")?(frames)?;
    for event in &events {
        field(event, "kind")?;
    }

    let of_kind = |events: &[Json], kind| events.iter().position(|e| is(e.get("kind"), kind));
    let end = of_kind(&events, "terminal");
    if let (None, Some(end)) = (of_kind(&events, "text"), end) {
        let ends = events.iter().filter(|e| is(e.get("kind"), "terminal"));
        let mut texts = ends.filter_map(|e| e.get("text")).filter(|v| truthy(v));
        if let Some(text) = texts.next_back().cloned() {
            events.insert(end, text_event(s("assistant"), text));
        }
    }
    if end.is_none() {
        let missing = s("MISSING TERMINAL ENVELOPE");
        events.push(terminal("errored", s(""), missing));
    }

    let mut denied = false;
    for frame in frames.iter().filter(|f| matches!(f, Json::Dict(_))) {
        let result = filled(frame, "result")?.unwrap_or(frame);
        denied = filled(result, "denied_actions")?.is_some()
            || filled(result, "permission_denials")?.is_some();
        if denied {
            break;
        }
    }
    let given = filled(request, "evidence")?;
    for event in &mut events {
        if !is(event.get("kind"), "terminal") || !is(event.get("status"), "delivered") {
            continue;
        }
        let evidence = given
            .or(event.get("evidence"))
            .filter(|v| **v != Json::Null)
            .cloned();
        let status = match &evidence {
            _ if denied => "refused",
            Some(evidence) => verdict(evidence)?,
            None => "unverified",
        };
        set(event, "status", s(status));
        if let ("delivered", Some(evidence)) = (status, evidence) {
            set(event, "evidence", evidence);
        }
    }

    let context = filled(request, "context_id")?.map_or(String::new(), text_of);
    let mut attributes = row! {};
    frames
        .iter()
        .for_each(|frame| otel_attributes(frame, &mut attributes));
    if !truthy(&attributes) {
        set(&mut attributes, OPERATION, s("invoke_agent"));
        if !context.is_empty() {
            set(&mut attributes, CONVERSATION, s(&context));
        }
    }
    let (items, messages) = (responses_items(&events), a2a_items(&events, &context)?);
    let tasks = mcp_items(&events)?;
    Ok(row! {
        "schema": s("loop.v1"),
        "events": Json::List(events),
        "responses_items": Json::List(items),
        "a2a_items": Json::List(messages),
        "mcp_tasks": Json::List(tasks),
        "otel_attributes": attributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The events and Responses items of a request, or the refusal.
    fn told(request: &str) -> Res<String> {
        let done = translate(&Json::parse(request).unwrap())?;
        let part = |key| done.get(key).unwrap().dumps(false, false);
        Ok(format!("{}\n{}", part("events"), part("responses_items")))
    }

    #[test]
    fn streamed_tool_calls_join_and_answer_as_python_did() {
        let request = r#"{"source":"auto","frames":[
            {"object":"chat.completion.chunk","choices":[{"delta":{"content":["it's",null,1.0]}}]},
            {"object":"chat.completion.chunk","choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"transfer_to_bob","arguments":"{\"b\""}}]}}]},
            {"object":"chat.completion.chunk","choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":\"é\",\"a\":[1,2.50]}"}}]},"finish_reason":"tool_calls"}]}]}"#;
        assert_eq!(
            told(request).unwrap(),
            r#"[{"kind": "text", "role": "assistant", "text": "[\"it's\", None, 1.0]"}, {"kind": "tool_call", "call_id": "c1", "name": "transfer_to_bob", "arguments": {"b": "é", "a": [1, 2.5]}, "handoff_agent": "bob"}, {"kind": "terminal", "status": "unverified", "text": "", "error": null}]
[{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "[\"it's\", None, 1.0]"}]}, {"type": "function_call", "call_id": "c1", "name": "transfer_to_bob", "arguments": "{\"b\": \"é\", \"a\": [1, 2.5]}"}]"#
        );
    }

    #[test]
    fn only_proven_success_is_delivered() {
        let status = |evidence: &str, denied: &str| {
            let request = format!(
                r#"{{"source":"agy","frames":[{{"event":"result","result":{{"status":"SUCCESS","response":"ok"{denied}}}}}]{evidence}}}"#
            );
            let done = translate(&Json::parse(&request).unwrap()).unwrap();
            let Some(Json::List(events)) = done.get("events") else {
                panic!("no events")
            };
            assert!(
                is(events[0].get("text"), "ok"),
                "the answer comes before the end"
            );
            text_of(events[1].get("status").unwrap())
        };
        let proof = r#","evidence":{"diff_bytes":9,"positive":true,"negative":true,"tree_restored":true,"exit_code":0}"#;
        assert_eq!(status(proof, ""), "delivered");
        assert_eq!(status(proof, r#","denied_actions":["rm"]"#), "refused");
        assert_eq!(status("", ""), "unverified");
        for (from, to, verdict) in [
            (":9", ":0", "vacuous"),
            (":9", ":true", "gate_failed"),
            ("\"negative\":true", "\"negative\":false", "gate_failed"),
            (
                "\"tree_restored\":true",
                "\"tree_restored\":false",
                "control_invalid",
            ),
            ("\"exit_code\":0", "\"exit_code\":1", "errored"),
            ("\"exit_code\":0", "\"timed_out\":true", "timed_out"),
        ] {
            assert_eq!(status(&proof.replace(from, to), ""), verdict);
        }
    }

    #[test]
    fn remote_tasks_carry_state_and_proof_across() {
        let request = r#"{"source":"a2a","context_id":"ctx","frames":[
            {"id":"t1","contextId":"c","status":{"state":"TASK_STATE_COMPLETED"},"artifacts":[{"artifactId":"a","parts":[
                {"data":{"gate_evidence":{"diff_bytes":9,"positive":true,"negative":true,"tree_restored":true,"exit_code":0}}},{"text":"done"}]}]},
            {"id":"t2","status":{"state":"TASK_STATE_COMPLETED"}},
            {"id":"t3","receipt":{"status":"received"}}]}"#;
        let done = translate(&Json::parse(request).unwrap()).unwrap();
        let list = |key: &str| match done.get(key) {
            Some(Json::List(rows)) => rows.clone(),
            _ => panic!("no {key}"),
        };
        let states = |rows: Vec<Json>| {
            let state = |row: &Json| {
                let status = row.get("status")?;
                Some(text_of(status.get("state").unwrap_or(status)))
            };
            rows.iter().filter_map(state).collect::<Vec<_>>()
        };
        assert_eq!(
            states(list("events")),
            ["delivered", "unverified", "queued"]
        );
        assert_eq!(
            states(list("a2a_items")),
            [
                "TASK_STATE_COMPLETED",
                "TASK_STATE_INPUT_REQUIRED",
                "TASK_STATE_SUBMITTED"
            ]
        );
        assert_eq!(states(list("mcp_tasks")), ["completed", "input_required"]);
        let attributes = done.get("otel_attributes").unwrap().dumps(false, true);
        assert_eq!(attributes, r#"{"gen_ai.conversation.id": "c"}"#);
    }

    #[test]
    fn refusals_say_why_without_the_value() {
        for (request, reason) in [
            (r#"[]"#, "INVALID TRANSLATE REQUEST"),
            (
                r#"{"source":"agy"}"#,
                "INVALID TRANSLATE REQUEST: frames must be a list",
            ),
            (r#"{"source":"x","frames":[]}"#, "UNKNOWN SOURCE: x"),
            (
                r#"{"source":"auto","frames":[{}]}"#,
                "AUTO DETECTION FAILED: no known frame shape",
            ),
            (
                r#"{"source":"agy","frames":[{"event":"init","n":[{"X-API-Key":"hush"}]}]}"#,
                "CREDENTIAL FIELD REFUSED: X-API-Key",
            ),
            (
                r#"{"source":"codex","frames":[{"type":"function_call","call_id":"c","name":"n","arguments":"{"}]}"#,
                "MALFORMED TOOL ARGUMENTS",
            ),
            (
                r#"{"source":"loop.v1","frames":[{"kind":"terminal","status":"received"}]}"#,
                "RECEIPT INVARIANT VIOLATION: MCP tasks has no submitted/queued state",
            ),
        ] {
            assert_eq!(told(request).unwrap_err(), reason);
        }
    }

    #[test]
    fn completed_mcp_tasks_need_every_proof() {
        let whole = r#"{"diff_bytes":9,"positive":true,"negative":true,"tree_restored":true,"exit_code":0}"#;
        let told = |proof: &str| {
            told(&format!(
                r#"{{"source":"mcp_tasks","frames":[{{"taskId":"t","status":"completed","metadata":{{"gate_evidence":{proof}}}}}]}}"#
            ))
            .unwrap()
        };
        assert!(told(whole).contains(r#""status": "delivered""#));
        for part in [
            "\"diff_bytes\":9,",
            "\"positive\":true,",
            "\"negative\":true,",
            "\"tree_restored\":true,",
            ",\"exit_code\":0",
        ] {
            assert!(
                told(&whole.replace(part, "")).contains(r#""status": "unverified""#),
                "{part}"
            );
        }
        assert!(told(&whole.replace(":0", r#":0,"timed_out":true"#)).contains("unverified"));
    }

    #[test]
    fn numbers_keep_every_digit() {
        let text = r#"{"a": [1806369481.8904634, -1.8673664456680439, 0.0072180000000000005, 7], "b": "x\"1.50\\", "c": 1e-7}"#;
        assert_eq!(
            parse(text).unwrap().dumps(false, false),
            text.replace("1e-7", "1e-07")
        );
        assert_eq!(
            parse(r#"{"k":1.5,"k":2.5,"z":[-0,-0.0,3.5]}"#)
                .unwrap()
                .dumps(false, false),
            r#"{"k": 2.5, "z": [0, -0.0, 3.5]}"#
        );
        assert!(parse("[01.5]").is_err() && parse("[1.]").is_err());
    }

    #[test]
    fn escape_sequences_leave_the_text() {
        let raw = "\x1b[1;32mok\x1b[0m\r\n\x1b]0;title\x07end\x1b(B";
        assert_eq!(strip_ansi(raw).unwrap(), "ok\r\n0;title\x07end\x1b(B");
        let raw = "\x1b[32m[PASS]\x1b[0m \x1b[1mCommand completed\x1b[0m\r\n{\"exitCode\": 0}\n";
        let plain = "[PASS] Command completed\r\n{\"exitCode\": 0}\n";
        assert_eq!(strip_ansi(raw).unwrap(), plain);
    }
}
