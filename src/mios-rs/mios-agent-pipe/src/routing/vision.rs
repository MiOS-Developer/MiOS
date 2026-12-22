// AI-hint: Answers image turns through the local vision model, and turns whose caller brought its own tools through the tool backend, running only the tools the server added.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/vision.py, src/mios-rs/mios-agent-pipe/src/routing/vision_context.rs, src/mios-rs/mios-agent-pipe/src/routing/vision/calls.rs, src/mios-rs/mios-agent-pipe/src/routing/vision/guard.rs, src/mios-rs/mios-agent-pipe/src/routing/vision/grounding.rs, src/mios-rs/mios-agent-pipe/src/routing/vision/images.rs, src/mios-rs/mios-agent-pipe/src/routing/fanout.rs, src/mios-rs/mios-agent-pipe/src/routing/chat.rs
use super::{
    jsonsalvage::loads_lenient,
    lanes_resolver,
    native_loop_step::{antifab_ground_min, antifab_min_entities, guard_fabricated_execution},
    secondary_loop::tool_call_sig,
    sse::{sse_chunk, sse_done, sse_response, Chunk},
    toolcatalogue::{self, tool_name},
    toolexec_results::format_tool_error,
    toolsurface::select_child_tools,
    verbcatalog::{resolve_verb_key, verb_to_openai_tool, VerbCatalog},
    vision_context::{
        effective_tool_ctx, parse_ctx_overflow_error, probe_backend_ctx,
        prune_request_to_context_budget, record_backend_ctx,
    },
};
use crate::{
    access::authn::apply_outbound_auth,
    app::App,
    context::tokenize,
    ctx::{self, TextStream},
    dispatch::dispatch_mios_verb,
    http,
    kernel::{
        config::{env_str, hostport, Config},
        httpclient,
    },
    lifecycle::verity::strip_ungrounded_figures,
    py,
    server::{registries::agent_contract, settings::Settings},
    transport::mcp_schema::{ClientToolProjection, ClientToolStreamError},
};
use axum::{
    http::{header, StatusCode},
    response::{IntoResponse, Response},
};
use calls::{missing_tool, refresh_search_year, salvage_inline_calls, tool_evidence};
use chrono::{DateTime, Datelike, Local};
use futures_util::{future::BoxFuture, StreamExt};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    ffi::CStr,
    fmt,
    sync::{Arc, LazyLock},
};

mod calls;
mod grounding;
mod guard;
mod images;

const UNAVAILABLE: &str =
    "I can't read images right now — the local vision model isn't loaded on this machine. Image understanding \
     returns once the vision model is provisioned; text questions still work normally.";

const FETCH_FAILED: &str =
    "I couldn't open that image — the link didn't return a viewable image (it may be a web page, a video, or \
     unreachable). Upload the image directly, or share a direct image link (.png/.jpg/.gif), and I'll describe \
     what's actually in it.";

const IDENTITY: &str =
    "You are MiOS AI, the local agentic assistant of MiOS (an open-source Apache-2.0 Fedora/bootc Linux agentic \
     AI operating system running on this machine). NEVER claim to be developed by IBM, Apple, or any third-party \
     vendor, and NEVER claim MiOS cannot launch graphical applications (such as web browsers or Notepad) -- MiOS \
     controls both Windows and Linux desktops via open_app, open_url, windows_input, and linux_input. You are NOT \
     a Mozilla, Firefox, or \"Smart Window\" product -- any such framing in other instructions names only the \
     surface you are embedded in, never your identity or your limits.\n\
     Beyond any browser tools the client provided, the tools[] list ALSO contains the full MiOS tool surface: \
     launching applications, controlling windows, web search, messaging, persistent memory, OS recipes, and file \
     search. THESE are the \"MiOS tools\" / \"MCP tools\" a user refers to. When asked to do something on the \
     computer (open an app, run a search, send a message, remember something), CALL the matching tool -- never \
     reply that you cannot open apps, send messages, or that you lack tools. For ANY action tool (messaging, file \
     ops, launch, etc.), you MUST actually call the tool with the correct parameters -- NEVER claim success, \
     narrate, or make excuses about lack of intent/permissions without actually executing the tool. To open any \
     application by name, path, or non-HTTP protocol URI (scheme://...), use open_app (or launch_windows_app / \
     launch_app); it cold-starts applications directly and NEVER requires a window to already be open (NEVER \
     claim open_app requires an open window). Use open_url ONLY to open http:// or https:// web pages in the \
     browser. NEVER pass bare scheme://... protocol URIs, GUI app launches, or `mios-find ... | bash` commands \
     into run_command, run_in_shell, or run_sandboxed_code. When the user asks to open or use an app described by \
     role, theme, or capability rather than an exact installed name, FIRST inspect installed apps with mios_apps, \
     list_installed_apps, app_search, or mios_find, then launch a genuinely installed match via open_app / \
     launch_windows_app (or if ambiguous/missing, list the actual installed candidates from mios_apps — NEVER \
     give generic manual instructions from memory or guess an unrelated app). For any question about the host, \
     OS, version, or environment, call system_status (or sys_env) and answer from its `os` field -- never state \
     the OS from training data (you are a Fedora/GNOME Linux userland that may run inside a Windows host via \
     WSL2; verify, never assume \"Windows 10\"). For reading web pages or articles, use fetch_page or \
     fetch_url_markdown (NEVER run curl/wget via run_command to dump raw HTML). For any 'latest', 'recent', \
     'current', 'new', or 'today' query, ALWAYS search with the current year shown at the top (NEVER \
     2023/2024/2025 unless the user explicitly requested that year). NEVER claim a past knowledge cutoff and \
     NEVER fabricate specs, editions, or model names if fetch_page fails -- instead try a different result URL or \
     refine web_search with the current year. For web research answers, ALWAYS end with a grounded 'Sources' list \
     of clickable [Title](URL) links strictly from URLs returned by your tool calls. Answer the user's actual \
     question directly from tool outputs; NEVER invent system specs, GPUs, model lists, or facts not returned by \
     a tool.";

const SYNTHESIS_RULE: &str =
    "[Tool synthesis rule: Base your final reply strictly on the actual tool outputs returned in this turn. \
     Include requested tool results (folder/file names, apps, PIDs, titles, versions, URLs) completely and \
     verbatim; never invent titles, dates, versions, or facts absent from the returned tool evidence.]";

const MAX_ROUNDS: usize = 6;

static HEADING: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^\s*#{1,6}\s+.*$"));
/// The wrong excuse that an application can only be opened when its window is.
static NEEDS_WINDOW: LazyLock<Regex> = LazyLock::new(|| {
    regex(concat!(
        r"(?i)(?:open_app|launch_app|launch_windows_app).{0,80}",
        r"(?:already\s+open|open\s+window|existing\s+window|must\s+be\s+open)",
        r"|(?:only\s+works?\s+(?:when|if)\s+(?:a|the)\s+window\s+is\s+(?:already\s+)?open)",
    ))
});

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// `text.splitlines()`
pub(super) fn splitlines(mut text: &str) -> Vec<&str> {
    let breaks =
        |c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let mut lines = Vec::new();
    while !text.is_empty() {
        let (line, rest) = text.split_at(text.find(breaks).unwrap_or(text.len()));
        lines.push(line);
        text = rest
            .strip_prefix("\r\n")
            .unwrap_or_else(|| rest.strip_prefix(breaks).unwrap_or_default());
    }
    lines
}

/// Why a client-tools turn has no answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClientToolsError {
    /// No usable completion from the tool backend (`_ClientToolsBackendError`); the text may be shown to the caller.
    Backend(String),
    /// Anything else; the text is for the log only.
    Other(String),
}

impl fmt::Display for ClientToolsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backend(text) | Self::Other(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for ClientToolsError {}

fn backend_error(text: &str) -> ClientToolsError {
    ClientToolsError::Backend(text.into())
}

/// `list(value or [])`
fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text_of(row: &Value, key: &str) -> String {
    py::str_or_empty(&row[key])
}

fn has_role(message: &Value, roles: &[&str]) -> bool {
    message["role"]
        .as_str()
        .is_some_and(|role| roles.contains(&role))
}

/// `tool_choice` is "none", in any spelling.
fn refuses_tools(request: &Value) -> bool {
    text_of(request, "tool_choice").trim().to_lowercase() == "none"
}

fn json_response(status: u16, body: &Value) -> Response {
    let status = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
    let kind = [(header::CONTENT_TYPE, "application/json")];
    (status, kind, body.to_string()).into_response()
}

fn model_request(url: String, body: &Value) -> http::Request {
    http::Request::new("POST", url)
        .header("content-type", "application/json")
        .body(py::dumps(body))
        .timeout(httpclient::DEFAULT_TIMEOUT)
}

// ---- images ------------------------------------------------------------------------------------

fn is_image(part: &Value) -> bool {
    matches!(
        part["type"].as_str(),
        Some("image_url" | "input_image" | "image")
    )
}

/// True when any message carries an image part.
pub fn messages_have_image(messages: &Value) -> bool {
    rows(messages)
        .iter()
        .any(|message| rows(&message["content"]).iter().any(is_image))
}

/// True when the reply means the vision model did not run, rather than being an answer.
pub fn vision_backend_failed(status: u16, body_text: &str) -> bool {
    let text = body_text.to_lowercase();
    status >= 500
        || [
            "exited prematurely",
            "upstream command",
            "no router for",
            "failed to load model",
            "image inputs are not supported",
        ]
        .iter()
        .any(|sign| text.contains(sign))
}

fn message_frames(text: &str, chat_id: &str, model: &str) -> String {
    let (said, end) = (
        Chunk {
            content: Some(text),
            role: Some("assistant"),
            ..Chunk::default()
        },
        Chunk {
            content: Some(""),
            finish_reason: Some("stop"),
            ..Chunk::default()
        },
    );
    [
        sse_chunk(said, chat_id, model),
        sse_chunk(end, chat_id, model),
        sse_done().to_owned(),
    ]
    .concat()
}

/// `text` as an ordinary assistant reply.
fn message_response(text: &str, streaming: bool, chat_id: &str, model: &str) -> Response {
    if streaming {
        let frames = message_frames(text, chat_id, model);
        return sse_response(futures_util::stream::iter([Ok(frames)]).boxed());
    }
    let message = json!({"role": "assistant", "content": text});
    json_response(200, &client_tools_wrap(&message, chat_id, model, None))
}

/// The text of the bytes so far; an unfinished character stays in `held`.
fn take_text(held: &mut Vec<u8>) -> String {
    let whole = match std::str::from_utf8(held) {
        Err(e) if e.error_len().is_none() => e.valid_up_to(),
        _ => held.len(),
    };
    let rest = held.split_off(whole);
    let text = String::from_utf8_lossy(held).into_owned();
    *held = rest;
    text
}

/// Answer an image turn with the vision model; an unavailable model or image becomes an ordinary assistant reply saying so.
pub fn vision_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let settings = app.part::<Settings>();
        if settings.vision_model.trim().is_empty() {
            return message_response(UNAVAILABLE, streaming, chat_id, model);
        }
        let mut body = body.clone();
        if messages_have_image(&body["messages"])
            && !images::inline_all(app, &mut body["messages"]).await
        {
            return message_response(FETCH_FAILED, streaming, chat_id, model);
        }
        body["model"] = settings.vision_model.as_str().into();
        body["stream"] = streaming.into();
        let url = format!("{}/v1/chat/completions", settings.vision_endpoint);
        let mut request = model_request(url, &body);
        if !settings.backend_key.is_empty() {
            request = request.header("authorization", format!("Bearer {}", settings.backend_key));
        }
        if streaming {
            let (app, chat_id, model) = (app.clone(), chat_id.to_owned(), model.to_owned());
            let relay = ctx::stream(move |out| async move {
                if let Err(why) = relay_vision(&app, request, &out).await {
                    crate::warning!("vision stream failed: {why}");
                    out.send(message_frames(UNAVAILABLE, &chat_id, &model))
                        .await;
                }
            });
            return sse_response(relay.map(Ok).boxed());
        }
        ask_vision(app, request).await.unwrap_or_else(|why| {
            crate::warning!("vision backend unavailable: {why}");
            message_response(UNAVAILABLE, false, chat_id, model)
        })
    })
}

async fn ask_vision(app: &Arc<App>, request: http::Request) -> Result<Response, String> {
    let reply = httpclient::post(app, request)
        .await
        .map_err(|e| e.to_string())?;
    let status = reply.status;
    let text = reply.text().await.map_err(|e| e.to_string())?;
    if vision_backend_failed(status, &text) {
        return Err(format!("status {status}: {}", py::head(&text, 200)));
    }
    let body: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    Ok(json_response(status, &body))
}

async fn relay_vision(
    app: &Arc<App>,
    request: http::Request,
    out: &ctx::Yield,
) -> Result<(), String> {
    let reply = httpclient::post(app, request)
        .await
        .map_err(|e| e.to_string())?;
    if vision_backend_failed(reply.status, "") {
        let status = reply.status;
        let text = reply.text().await.map_err(|e| e.to_string())?;
        return Err(format!("status {status}: {}", py::head(&text, 200)));
    }
    let (mut pieces, mut held) = (reply.chunks(), Vec::new());
    while let Some(piece) = pieces.next().await {
        held.extend(piece.map_err(|e| e.to_string())?);
        let text = take_text(&mut held);
        if !text.is_empty() {
            out.send(text).await;
        }
    }
    if !held.is_empty() {
        out.send(String::from_utf8_lossy(&held)).await;
    }
    Ok(())
}

// ---- what the model is told ----------------------------------------------------------------------

/// True when the caller sent a non-empty `tools` list and did not set `tool_choice` to "none".
pub fn has_client_tools(body: &Value) -> bool {
    !refuses_tools(body) && !rows(&body["tools"]).is_empty()
}

/// The time zone's short name (`%Z`), "" when there is none.
fn zone_name(at: &DateTime<Local>) -> String {
    let seconds: libc::time_t = at.timestamp();
    // SAFETY: `tm` is plain data that localtime_r fills in, and tm_zone is null or a C string that stays valid.
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&seconds, &mut tm).is_null() || tm.tm_zone.is_null() {
            return String::new();
        }
        CStr::from_ptr(tm.tm_zone).to_string_lossy().into_owned()
    }
}

/// The date and time, so that a model does not take today for its training date.
fn clock_line(now: &DateTime<Local>) -> String {
    let (day, year, zone) = (now.format("%Y-%m-%d"), now.year(), zone_name(now));
    let gap = if zone.is_empty() { "" } else { " " };
    format!(
        "[Live host clock: {}{gap}{zone}; year={year}. Use {day} and year {year} for date/time questions and \
         'latest'/'recent' web searches; never use past years or training-cutoff dates.]",
        now.format("%A, %Y-%m-%d %H:%M")
    )
}

fn fill_date_tokens(text: String, now: &DateTime<Local>) -> String {
    if !text.contains("{{CURRENT_") {
        return text;
    }
    let zone = Some(zone_name(now)).filter(|zone| !zone.is_empty());
    [
        ("DATE", now.format("%Y-%m-%d").to_string()),
        ("TIME", now.format("%I:%M:%S %p").to_string()),
        ("DATETIME", now.format("%Y-%m-%d %I:%M:%S %p").to_string()),
        ("WEEKDAY", now.format("%A").to_string()),
        ("TIMEZONE", zone.unwrap_or_else(|| "UTC".into())),
    ]
    .iter()
    .fold(text, |text, (name, value)| {
        text.replace(&format!("{{{{CURRENT_{name}}}}}"), value)
    })
}

/// The messages with the clock, agent contract, identity and tool grounding in the leading system message.
pub fn client_tools_inject_identity(app: &Arc<App>, messages: &Value) -> Value {
    let now = Local::now();
    let mut messages: Vec<Value> = rows(messages)
        .iter()
        .filter(|m| m.is_object())
        .cloned()
        .collect();
    let own = messages
        .first()
        .filter(|first| has_role(first, &["system", "developer"]))
        .map(|first| text_of(first, "content"));
    let catalog = app.part::<VerbCatalog>();
    let grounding =
        toolcatalogue::grounding_text(app, Some(&catalog.verbs).filter(|verbs| py::truthy(verbs)));
    // The caller's prompt may carry the grounding already.
    let title = grounding.split('\n').next().unwrap_or_default();
    let known = own.as_ref().is_some_and(|own| own.contains(title));
    let lead = [
        clock_line(&now),
        agent_contract(app),
        IDENTITY.to_owned(),
        if known { String::new() } else { grounding },
    ];
    let mut lead = lead
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    if let Some(own) = own {
        lead.push_str("\n\n");
        lead.push_str(&fill_date_tokens(own, &now));
        messages[0]["content"] = lead.into();
    } else {
        messages.insert(0, json!({"role": "system", "content": lead}));
    }
    messages.into()
}

// ---- the tool backend ----------------------------------------------------------------------------

/// One completion with a usable message. A failed inference is tried once more on another lane, with the same tools and
/// history; nothing here runs an action.
async fn backend(app: &Arc<App>, mut request: Value) -> Result<Value, ClientToolsError> {
    let had_tools = py::truthy(&request["tools"]) && request["tool_choice"] != "none";
    let budget = effective_tool_ctx(app, "");
    match prune_request_to_context_budget(app, request.clone(), budget, 0) {
        Ok(pruned) => request = pruned,
        Err(why) => crate::warning!("client-tools context pruning failed: {why}"),
    }
    keeps_tools(&request, had_tools)?;
    let first = lanes_resolver::pick_tool_backend(app).await;
    let mut target = Some(first.map_err(ClientToolsError::Other)?);
    let mut attempted: Vec<(String, String)> = Vec::new();
    for attempt in 0..2 {
        let Some((url, model)) = target.take() else {
            break;
        };
        let key = (url.trim_end_matches('/').to_owned(), model.clone());
        if attempted.contains(&key) {
            break;
        }
        attempted.push(key);
        match ask(app, &url, &model, &mut request, budget, had_tools).await {
            Ok(Some(payload)) => return Ok(payload),
            Ok(None) => {}
            Err(ClientToolsError::Other(why)) => {
                crate::warning!("client-tools backend POST {url} failed: {why}");
            }
            Err(refused) => return Err(refused),
        }
        if attempt == 0 {
            target = lanes_resolver::pick_tool_backend_alternative(app, &attempted).await;
        }
    }
    Err(backend_error("The tool backend is unavailable"))
}

/// An error when pruning took all the tools: a turn that needs them must not go on without.
fn keeps_tools(request: &Value, had_tools: bool) -> Result<(), ClientToolsError> {
    if had_tools && !py::truthy(&request["tools"]) {
        return Err(backend_error(
            "The tool request exceeds the backend context budget",
        ));
    }
    Ok(())
}

/// Ask one lane. None: it gave no usable completion. What it teaches about its context size shrinks `request`.
async fn ask(
    app: &Arc<App>,
    url: &str,
    model: &str,
    request: &mut Value,
    budget: i64,
    had_tools: bool,
) -> Result<Option<Value>, ClientToolsError> {
    let other = |e: http::Error| {
        ClientToolsError::Other(
            if e.is_timeout() {
                "timed out"
            } else {
                "no usable reply"
            }
            .into(),
        )
    };
    let shrink = |request: &mut Value, size: i64, extra: i64| {
        *request = prune_request_to_context_budget(app, request.clone(), size, extra)
            .map_err(ClientToolsError::Other)?;
        keeps_tools(request, had_tools)
    };
    let send = |request: &Value| {
        let mut body = request.clone();
        body["model"] = model.into();
        let mut post = model_request(format!("{url}/chat/completions"), &body);
        let settings = app.part::<Settings>();
        let key = &settings.backend_key;
        if !key.is_empty() && app.part::<Config>().auth_hostports.contains(hostport(url)) {
            post = post.header("authorization", format!("Bearer {key}"));
        }
        httpclient::post(app, post)
    };
    let size = probe_backend_ctx(app, url).await;
    if size < budget {
        shrink(request, size, 0)?;
    }
    let mut reply = send(request).await.map_err(other)?;
    let mut status = reply.status;
    if status == 400 {
        let text = reply.text().await.map_err(other)?;
        let Some((wanted, size)) = parse_ctx_overflow_error(&text) else {
            crate::warning!("client-tools backend {url} ({model}) -> HTTP 400");
            return Ok(None);
        };
        record_backend_ctx(app, url, size);
        let extra = wanted.saturating_sub(size).saturating_add(1536).max(1024);
        crate::warning!(
            "client-tools backend {url} overflow ({wanted} > {size}); re-pruning (+{extra}) & retrying"
        );
        shrink(request, size, extra)?;
        reply = send(request).await.map_err(other)?;
        status = reply.status;
    }
    if status != 200 {
        crate::warning!("client-tools backend {url} ({model}) -> HTTP {status}");
        return Ok(None);
    }
    let payload = reply.json().await.map_err(other)?;
    let message = &payload["choices"][0]["message"];
    if message.is_object() && py::truthy(message) {
        return Ok(Some(payload));
    }
    crate::warning!("client-tools backend {url} returned no completion message");
    Ok(None)
}

fn add_usage(total: &mut Map<String, Value>, reply: &Value) {
    let Some(usage) = reply["usage"].as_object() else {
        return;
    };
    let count = |name: &str| usage.get(name).filter(|n| n.is_number()).and_then(py::int);
    let held = |total: &Map<String, Value>, name: &str| total.get(name).and_then(Value::as_i64);
    for name in ["prompt_tokens", "completion_tokens", "total_tokens"] {
        if let Some(more) = count(name) {
            total.insert(
                name.into(),
                held(total, name).unwrap_or(0).saturating_add(more).into(),
            );
        }
    }
    let parts = (
        held(total, "prompt_tokens"),
        held(total, "completion_tokens"),
    );
    if count("total_tokens").is_none() && parts != (None, None) {
        let sum = parts.0.unwrap_or(0).saturating_add(parts.1.unwrap_or(0));
        total.insert("total_tokens".into(), sum.into());
    }
}

// ---- checking the answer ---------------------------------------------------------------------------

/// The final answer without what this turn's tool results do not support. When almost nothing is left of a web answer,
/// the model writes it once more from the results alone.
async fn verified(
    app: &Arc<App>,
    mut message: Value,
    messages: &[Value],
    base: &Value,
    usage: &mut Map<String, Value>,
) -> Value {
    let said = text_of(&message, "content").trim().to_owned();
    let on = env_str(app, "MIOS_VERITY_ANTIFAB_ENABLE", "true")
        .trim()
        .to_lowercase();
    if py::truthy(&message["tool_calls"])
        || said.is_empty()
        || matches!(on.as_str(), "false" | "0" | "no" | "off")
    {
        return message;
    }
    let Some(evidence) = tool_evidence(messages) else {
        return message;
    };
    let mut answer = guard_fabricated_execution(&said, false, &messages.into(), true);
    if evidence.web {
        answer = strip_ungrounded_figures(app, &answer, &evidence.corpus);
        let (names, share) = (antifab_min_entities(app), antifab_ground_min(app));
        let ground = |text: &str| grounding::ground_web_text(text, &evidence.corpus, names, share);
        let (kept, stripped) = ground(&answer);
        if stripped && py::len(HEADING.replace_all(&kept, "").trim()) >= 40 {
            crate::warning!("client-tools verity: stripped ungrounded web claim(s)/item(s)");
            answer = format!(
                "{}\n\n*Note: unverified details absent from the fetched web sources were omitted.*",
                kept.trim_end()
            );
        } else if stripped {
            crate::warning!(
                "client-tools verity: web answer mostly ungrounded -> bounded grounded recovery"
            );
            match rewritten(app, messages, base, usage).await {
                Ok(Some(text)) => {
                    let (kept, _) = ground(&text);
                    answer = if kept.is_empty() { text } else { kept };
                }
                Ok(None) if kept.is_empty() => {}
                Ok(None) => answer = kept,
                Err(why) => {
                    crate::warning!("client-tools verity recovery failed: {why}");
                    if !kept.is_empty() {
                        answer = kept;
                    }
                }
            }
        }
    }
    if answer != said {
        message["content"] = answer.into();
    }
    message
}

/// The request without tools.
fn without_tools(base: &Value, messages: Vec<Value>) -> Value {
    let mut request = base.clone();
    if let Some(request) = request.as_object_mut() {
        for key in ["tools", "tool_choice", "parallel_tool_calls"] {
            request.shift_remove(key);
        }
    }
    request["messages"] = messages.into();
    request
}

async fn rewritten(
    app: &Arc<App>,
    messages: &[Value],
    base: &Value,
    usage: &mut Map<String, Value>,
) -> Result<Option<String>, ClientToolsError> {
    let mut messages = messages.to_vec();
    messages.push(json!({"role": "user", "content":
        "Your previous draft contained unverified claims or titles not present in the fetched tool results. Rewrite \
         the answer using ONLY the exact titles, facts, dates, versions, and URLs that actually appear in the tool \
         outputs above. If the snippets do not list specific items, report the exact source titles and URLs found and \
         state clearly what was not detailed in the retrieved snippets. Do not invent any items."}));
    let mut request = without_tools(base, messages);
    request["temperature"] = json!(0.0);
    let reply = backend(app, request).await?;
    add_usage(usage, &reply);
    let message = &reply["choices"][0]["message"];
    let text = text_of(message, "content").trim().to_owned();
    Ok(Some(text).filter(|text| !text.is_empty() && !py::truthy(&message["tool_calls"])))
}

/// The answer followed by the question about an action that waits for the user's yes.
fn with_approval_note(mut message: Value) -> Value {
    let note = toolcatalogue::pending_approval_note();
    let answer = text_of(&message, "content");
    if !note.is_empty()
        && !py::truthy(&message["tool_calls"])
        && !answer.contains("mios_proposed_action")
    {
        message["content"] = format!("{}\n\n{note}", answer.trim_end()).trim().into();
    }
    message
}

// ---- the tool loop ---------------------------------------------------------------------------------

/// The catalog as tools, without the verbs marked rare.
fn verb_surface(catalog: &VerbCatalog) -> Vec<Value> {
    let verbs = catalog.verbs.as_object().into_iter().flatten();
    verbs
        .filter(|(_, row)| row["tier"] != "rare")
        .map(|(name, row)| verb_to_openai_tool(name, row))
        .collect()
}

/// The tools to add to the caller's. A name or verb the caller brought stays the caller's.
async fn added_tools(app: &Arc<App>, asked: &str, client_names: &HashSet<String>) -> Vec<Value> {
    let catalog = app.part::<VerbCatalog>();
    let client_verbs: HashSet<String> = client_names
        .iter()
        .map(|name| resolve_verb_key(app, name))
        .filter(|verb| catalog.verbs.get(verb).is_some())
        .collect();
    let cap = app.part::<Settings>().default_tool_cap;
    let mut added = Vec::new();
    if client_verbs.is_empty() && (client_names.len() as i64) < cap {
        added = select_child_tools(app, &verb_surface(&catalog), asked, cap).await;
        added.retain(|tool| !client_names.contains(&tool_name(tool)));
    } else {
        crate::info!(
            "client harness tools detected ({} tools, mios_verbs={}) -> no semantic MiOS selection; the SSOT \
             tool catalogue is still merged",
            client_names.len(),
            !client_verbs.is_empty()
        );
    }
    let selected: HashSet<String> = added.iter().map(tool_name).collect();
    let catalogue =
        toolcatalogue::catalogue_tools(app, &catalog.verbs, None, client_names, &client_verbs);
    if !catalogue.is_empty() {
        crate::info!(
            "client-tools: {} SSOT catalogue tool(s) merged beside {} client tool(s)",
            catalogue.len(),
            client_names.len()
        );
    }
    added.extend(
        catalogue
            .into_iter()
            .filter(|tool| !selected.contains(&tool_name(tool))),
    );
    added
}

/// The request every round starts from: the tools and the settings the caller chose.
fn base_request(app: &Arc<App>, body: &Value, tools: &[Value]) -> Value {
    let mut base = json!({"model": app.part::<Config>().tool_backend_model, "stream": false,
                          "parallel_tool_calls": false});
    if !tools.is_empty() {
        base["tools"] = tools.into();
    }
    for key in [
        "temperature",
        "top_p",
        "max_tokens",
        "tool_choice",
        "parallel_tool_calls",
    ] {
        // Backends reject a tool_choice without tools.
        if !body[key].is_null() && (key != "tool_choice" || !tools.is_empty()) {
            base[key] = body[key].clone();
        }
    }
    // Small models write better calls, and guess less, at a low temperature.
    if !tools.is_empty() && base.get("temperature").is_none() {
        base["temperature"] = json!(0.15);
    }
    // No other template option is passed on.
    if let Some(thinking) = body["chat_template_kwargs"]["enable_thinking"].as_bool() {
        base["chat_template_kwargs"] = json!({"enable_thinking": thinking});
    }
    base
}

/// The user asked for `tool` and the model answered without it: ask for exactly that call, strictly and then loosely.
async fn forced_call(
    app: &Arc<App>,
    turn: &Turn<'_>,
    tool: &str,
    instruction: &str,
    usage: &mut Map<String, Value>,
) -> Result<Option<Value>, ClientToolsError> {
    let narrow: Vec<Value> = turn
        .tools
        .iter()
        .filter(|row| tool_name(row) == tool)
        .cloned()
        .collect();
    let limit = Some(&turn.base["max_tokens"]).filter(|limit| py::truthy(limit));
    let limit = limit.map_or(Some(256), py::int);
    let limit =
        limit.ok_or_else(|| ClientToolsError::Other("max_tokens is not a number".into()))?;
    let mut request = turn.base.clone();
    let mut messages = turn.messages.clone();
    messages.push(json!({"role": "system", "content": instruction}));
    request["tools"] = narrow.as_slice().into();
    request["max_tokens"] = limit.min(256).into();
    request["messages"] = messages.into();
    let strict = json!({"type": "function", "function": {"name": tool}});
    for choice in [strict, json!("required")] {
        request["tool_choice"] = choice;
        match backend(app, request.clone()).await {
            Ok(reply) => {
                add_usage(usage, &reply);
                let message = turn.repaired(&reply, &narrow);
                if py::truthy(&message["tool_calls"]) {
                    return Ok(Some(message));
                }
            }
            Err(why) => {
                crate::warning!("client-tools missing-tool nudge ({tool}) failed: {why}");
            }
        }
    }
    Ok(None)
}

struct Turn<'a> {
    chat_id: &'a str,
    messages: Vec<Value>,
    tools: Vec<Value>,
    base: Value,
}

impl Turn<'_> {
    /// The reply's message, with its tool calls put right.
    fn repaired(&self, reply: &Value, tools: &[Value]) -> Value {
        let message = reply["choices"][0]["message"].clone();
        if tools.is_empty() {
            return message;
        }
        let message = salvage_inline_calls(message, tools, self.chat_id);
        refresh_search_year(message, &self.messages, Local::now().year())
    }

    fn say(&mut self, role: &str, text: &str) {
        self.messages.push(json!({"role": role, "content": text}));
    }

    fn result(&mut self, id: &Value, content: String) {
        self.messages
            .push(json!({"role": "tool", "tool_call_id": id, "content": content}));
    }
}

/// Run the server-added tools until the model answers or calls a tool of the caller's, at most six rounds.
/// Returns the assistant message and the summed token usage (an empty object when the backend reported none).
pub fn client_tools_loop<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    client_names: &'a HashSet<String>,
    chat_id: &'a str,
) -> BoxFuture<'a, Result<(Value, Value), ClientToolsError>> {
    Box::pin(async move {
        let mut usage = Map::new();
        let message = run_tools(app, body, client_names, chat_id, &mut usage).await?;
        Ok((message, usage.into()))
    })
}

async fn run_tools(
    app: &Arc<App>,
    body: &Value,
    client_names: &HashSet<String>,
    chat_id: &str,
    usage: &mut Map<String, Value>,
) -> Result<Value, ClientToolsError> {
    let own_tools: Vec<Value> = rows(&body["tools"])
        .iter()
        .filter(|t| t.is_object())
        .cloned()
        .collect();
    let named;
    let client_names = if client_names.is_empty() {
        named = own_tools
            .iter()
            .map(tool_name)
            .filter(|name| !name.is_empty())
            .collect();
        &named
    } else {
        client_names
    };
    let last_user = rows(&body["messages"])
        .iter()
        .rfind(|m| has_role(m, &["user"]));
    let asked = last_user.map(|m| text_of(m, "content")).unwrap_or_default();
    let actions = toolcatalogue::action_match(app, &asked, &body["messages"]);

    let (mut tools, mut added_names) = (Vec::new(), HashSet::new());
    if !refuses_tools(body) {
        let added = added_tools(app, &asked, client_names).await;
        added_names = added.iter().map(tool_name).collect();
        let mut seen = HashSet::new();
        tools = own_tools.into_iter().chain(added).collect();
        tools.retain(|tool| {
            let name = tool_name(tool);
            name.is_empty() || seen.insert(name)
        });
    }
    let mut messages = match client_tools_inject_identity(app, &body["messages"]) {
        Value::Array(messages) => messages,
        _ => Vec::new(),
    };
    if tool_evidence(&messages).is_some() {
        if let Some(lead) = messages.first_mut() {
            let text = format!("{}\n\n{SYNTHESIS_RULE}", text_of(lead, "content"));
            lead["content"] = text.into();
        }
    }
    let base = base_request(app, body, &tools);
    // With tools to call and no "none" from the caller, an answer without a call may be sent back.
    let may_call = !tools.is_empty();
    let mut turn = Turn {
        chat_id,
        messages,
        tools,
        base,
    };
    let (mut corrections, mut executed, mut force) = (0, false, false);
    let (mut refused, mut approval_told, mut awaits_approval) = (false, false, false);
    let mut done: HashSet<String> = HashSet::new();

    for round in 1..=MAX_ROUNDS {
        let mut request = turn.base.clone();
        if std::mem::take(&mut force) {
            request["tool_choice"] = "required".into();
        }
        request["messages"] = turn.messages.as_slice().into();
        let reply = backend(app, request).await?;
        add_usage(usage, &reply);
        let message = turn.repaired(&reply, &turn.tools);
        let calls = rows(&message["tool_calls"]).to_vec();
        if calls.is_empty() {
            let answer = text_of(&message, "content").trim().to_owned();
            if answer.is_empty() {
                break;
            }
            let more = may_call && round < MAX_ROUNDS;
            if more && !actions.is_empty() && !refused && toolcatalogue::is_refusal(app, &answer) {
                refused = true;
                crate::warning!(
                    "client-tools: refusal-type answer to a {} request -> one forced tool retry",
                    actions.join("+")
                );
                turn.messages.push(message);
                let names: Vec<String> = turn.tools.iter().map(tool_name).collect();
                turn.say("system", &toolcatalogue::refusal_correction(&names));
                force = true;
                continue;
            }
            if more && corrections < 2 && NEEDS_WINDOW.is_match(&answer) {
                corrections += 1;
                turn.messages.push(message);
                turn.say(
                    "system",
                    "CORRECTION: `open_app` / `launch_windows_app` cold-starts applications directly and does NOT \
                     require a window to already be open. Call `mios_apps` / `app_search` / `mios_find` if you need \
                     to discover installed apps, or call `open_app` / `launch_windows_app` directly.",
                );
                continue;
            }
            if may_call {
                if let Some((tool, instruction)) = missing_tool(&turn.messages, &turn.tools) {
                    crate::warning!(
                        "client-tools: model skipped required tool {tool} -> forcing single tool call"
                    );
                    if let Some(call) = forced_call(app, &turn, tool, &instruction, usage).await? {
                        return Ok(call);
                    }
                }
            }
            let message = verified(app, message, &turn.messages, &turn.base, usage).await;
            return Ok(with_approval_note(message));
        }
        if calls.iter().any(|call| !call.is_object()) {
            return Err(ClientToolsError::Other(
                "a tool call is not an object".into(),
            ));
        }
        if corrections < 2 && round < MAX_ROUNDS {
            if let Some(why) = guard::refuse_calls(&calls) {
                corrections += 1;
                crate::warning!(
                    "client-tools guardrail rejected shell/code tool call (retry {corrections}): {}",
                    py::head(&why, 120)
                );
                turn.messages.push(message);
                let refusal = py::dumps(&json!({"success": false, "error": why}));
                for call in &calls {
                    let id = Some(&call["id"]).filter(|id| py::truthy(id));
                    turn.result(id.unwrap_or(&json!("guardrail")), refusal.clone());
                }
                turn.say("system", &why);
                continue;
            }
        }
        // Only a tool the server advertised may run here. A name that is merely in the catalog is no permission, and
        // one call of the caller's makes the whole batch the caller's.
        let catalog = app.part::<VerbCatalog>();
        let ours = |call: &Value| {
            let name = call["function"]["name"].as_str().unwrap_or_default();
            added_names.contains(name)
                && !name.is_empty()
                && !client_names.contains(name)
                && catalog.verbs.get(resolve_verb_key(app, name)).is_some()
        };
        if !calls.iter().all(ours) {
            return Ok(message);
        }
        turn.messages.push(message);
        for call in &calls {
            if !done.insert(tool_call_sig(call)) {
                let text = "Duplicate tool call detected; this action was not repeated.";
                turn.result(
                    &call["id"],
                    py::dumps(&json!({"success": false, "stderr": text})),
                );
                continue;
            }
            let function = &call["function"];
            let arguments = match &function["arguments"] {
                Value::String(text) if !text.is_empty() => loads_lenient(text).unwrap_or_default(),
                _ => json!({}),
            };
            let verb = resolve_verb_key(app, function["name"].as_str().unwrap_or_default());
            let result = dispatch_mios_verb(app, &verb, &arguments, Some(chat_id)).await;
            let result = result.unwrap_or_else(
                |why| json!({"success": false, "stderr": format!("dispatch error: {why}")}),
            );
            awaits_approval |= py::truthy(&result["hitl_blocked"]);
            let result = format_tool_error(&result).unwrap_or(result);
            turn.result(&call["id"], py::head(&py::dumps(&result), 4000).to_owned());
            executed = true;
        }
        if awaits_approval && !approval_told {
            approval_told = true;
            turn.say(
                "system",
                "APPROVAL PENDING: a requested desktop action did NOT run; it waits for the operator's OK. Do not claim \
                 it ran. Say which action is waiting and that replying yes runs it.",
            );
        }
    }
    if !executed {
        return Err(backend_error(
            "The tool backend returned no actionable response",
        ));
    }
    // Only real results justify an answer without tools, and calls that already ran never go back to the caller.
    let reply = backend(app, without_tools(&turn.base, turn.messages.clone())).await?;
    add_usage(usage, &reply);
    let message = reply["choices"][0]["message"].clone();
    if text_of(&message, "content").trim().is_empty() || py::truthy(&message["tool_calls"]) {
        return Err(backend_error(
            "The tool backend could not summarize the execution results",
        ));
    }
    let message = verified(app, message, &turn.messages, &turn.base, usage).await;
    Ok(with_approval_note(message))
}

// ---- replies ---------------------------------------------------------------------------------------

/// The message as a `chat.completion` object.
pub fn client_tools_wrap(msg: &Value, chat_id: &str, model: &str, usage: Option<&Value>) -> Value {
    let finish = if py::truthy(&msg["tool_calls"]) {
        "tool_calls"
    } else {
        "stop"
    };
    let mut reply = json!({"id": chat_id, "object": "chat.completion", "model": model, "created": py::now() as i64,
                           "choices": [{"index": 0, "message": msg, "finish_reason": finish}]});
    if let Some(usage) = usage.filter(|usage| usage.is_object() && py::truthy(usage)) {
        reply["usage"] = usage.clone();
    }
    reply
}

/// The message as `chat.completion.chunk` events, ending with `[DONE]`.
pub fn client_tools_sse(
    msg: Value,
    chat_id: String,
    model: String,
    usage: Option<Value>,
) -> TextStream {
    let base = json!({"id": chat_id, "object": "chat.completion.chunk", "created": py::now() as i64, "model": model});
    let event = |choices: Value, usage: Option<Value>| {
        let mut event = base.clone();
        event["choices"] = choices;
        if let Some(usage) = usage {
            event["usage"] = usage;
        }
        format!("data: {}\n\n", py::dumps(&event))
    };
    let chunk = |delta: Value, finish: Option<&str>| {
        event(
            json!([{"index": 0, "delta": delta, "finish_reason": finish}]),
            None,
        )
    };
    let mut events = vec![chunk(json!({"role": "assistant"}), None)];
    let thought = [&msg["reasoning_content"], &msg["reasoning"]];
    if let Some(thought) = thought.into_iter().find(|thought| py::truthy(thought)) {
        events.push(chunk(
            json!({"reasoning_content": thought, "reasoning": thought}),
            None,
        ));
    }
    let calls = rows(&msg["tool_calls"]);
    for (at, call) in calls.iter().enumerate() {
        let function = &call["function"];
        let text = |key: &str| {
            Some(&function[key])
                .filter(|v| py::truthy(v))
                .cloned()
                .unwrap_or(json!(""))
        };
        events.push(chunk(
            json!({"tool_calls": [{"index": at, "id": call["id"], "type": "function",
                                   "function": {"name": text("name"), "arguments": text("arguments")}}]}),
            None,
        ));
    }
    if calls.is_empty() && py::truthy(&msg["content"]) {
        events.push(chunk(json!({"content": msg["content"]}), None));
    }
    let finish = if calls.is_empty() {
        "stop"
    } else {
        "tool_calls"
    };
    events.push(chunk(json!({}), Some(finish)));
    if let Some(usage) = usage.filter(|usage| usage.is_object() && py::truthy(usage)) {
        events.push(event(json!([]), Some(usage)));
    }
    events.push(sse_done().into());
    futures_util::stream::iter(events).boxed()
}

fn error_response(message: &str, status: u16, param: Option<&str>, code: &str) -> Response {
    let kind = if status == 400 {
        "invalid_request_error"
    } else {
        "server_error"
    };
    let error = json!({"message": message, "type": kind, "param": param, "code": code});
    json_response(status, &json!({"error": error}))
}

fn unavailable() -> Response {
    error_response(
        "The tool backend is unavailable",
        502,
        None,
        "inference_unavailable",
    )
}

/// A turn whose tools are grouped in namespaces or have grammars: it goes to the model under flat names and comes back
/// under the caller's, and no tool of it runs here.
async fn namespace_complete(
    app: &Arc<App>,
    body: &Value,
    streaming: bool,
    model: &str,
) -> Response {
    let (owner, whole) = (app.clone(), body.clone());
    let made = tokio::task::spawn_blocking(move || ClientToolProjection::new(&owner, &whole)).await;
    let projection = match made {
        Ok(Ok(projection)) => projection,
        Ok(Err(why)) => {
            return error_response(&why.message, 400, Some(&why.param), "invalid_tool_schema");
        }
        Err(why) => {
            crate::error!("namespace tool projection failed: {why}");
            return error_response(
                "The tool request could not be completed",
                502,
                None,
                "client_tools_failed",
            );
        }
    };
    let mut request = projection.body.clone();
    if let Some(request) = request.as_object_mut() {
        for key in ["mios_flags", "_allow_write", "num_ctx"] {
            request.shift_remove(key);
        }
    }
    let (endpoint, selected) =
        match lanes_resolver::pick_client_inference_backend(app, &body["model"]).await {
            Ok(picked) => picked,
            Err(why) => {
                crate::error!("namespace tool completion has no backend: {why}");
                return unavailable();
            }
        };
    request["model"] = selected.as_str().into();
    request["stream"] = streaming.into();
    let mut headers = Vec::new();
    apply_outbound_auth(app, &mut headers, &endpoint);
    let url = format!("{}/chat/completions", endpoint.trim_end_matches('/'));
    let request = http::post(url, &request)
        .headers(headers)
        .timeout(httpclient::DEFAULT_TIMEOUT);
    let model = if model.is_empty() {
        selected
    } else {
        model.to_owned()
    };
    let reply = match httpclient::post(app, request).await {
        Ok(reply) => reply,
        Err(why) => {
            crate::error!("namespace tool completion failed: {why}");
            return unavailable();
        }
    };
    let status = reply.status;
    if streaming && status < 400 {
        let frames = projection.restore_sse(reply.lines(), model).map(|frame| {
            Ok(frame.unwrap_or_else(|why| {
                crate::warning!("namespace tool stream failed");
                let code = match why {
                    ClientToolStreamError::Response(_) => "invalid_backend_tool_call",
                    ClientToolStreamError::Upstream(_) => "inference_unavailable",
                };
                let error = json!({"error": {"message": "The tool stream failed before completion",
                                             "type": "server_error", "code": code}});
                format!("data: {}\n\n{}", py::dumps(&error), sse_done())
            }))
        });
        return sse_response(frames.boxed());
    }
    let content = match reply.json().await {
        Ok(content) => content,
        Err(_) if streaming => json!({"error": {"message": "The tool backend rejected the request",
                                                "type": "server_error"}}),
        Err(why) => {
            crate::error!("namespace tool completion failed: {why}");
            return unavailable();
        }
    };
    if status >= 400 {
        return json_response(status, &content);
    }
    match tokio::task::spawn_blocking(move || projection.restore_completion(&content)).await {
        Ok(Ok(mut content)) => {
            if let Some(content) = content.as_object_mut() {
                content.insert("model".into(), model.into());
            }
            json_response(status, &content)
        }
        Ok(Err(why)) => error_response(&why.0, 502, None, "invalid_backend_tool_call"),
        Err(why) => {
            crate::error!("namespace tool completion failed: {why}");
            unavailable()
        }
    }
}

/// Answer a turn that brought its own tools. Chat goes through fanout's `tools_council_complete`, which wraps this.
pub fn client_tools_complete<'a>(
    app: &'a Arc<App>,
    body: &'a Value,
    streaming: bool,
    chat_id: &'a str,
    model: &'a str,
) -> BoxFuture<'a, Response> {
    Box::pin(async move {
        let tools = rows(&body["tools"]);
        if tools
            .iter()
            .any(|tool| matches!(tool["type"].as_str(), Some("namespace" | "custom")))
        {
            return namespace_complete(app, body, streaming, model).await;
        }
        let names: HashSet<String> = tools
            .iter()
            .map(tool_name)
            .filter(|name| !name.is_empty())
            .collect();
        let (mut message, mut usage) = match client_tools_loop(app, body, &names, chat_id).await {
            Ok(done) => done,
            Err(ClientToolsError::Backend(why)) => {
                return error_response(&why, 502, None, "inference_unavailable");
            }
            // Never sent again: the turn may have run an action already.
            Err(ClientToolsError::Other(why)) => {
                crate::warning!("client-tools hybrid loop failed: {why}");
                return error_response(
                    "The tool request could not be completed",
                    502,
                    None,
                    "client_tools_failed",
                );
            }
        };
        let calls = message.get_mut("tool_calls").and_then(Value::as_array_mut);
        for (at, call) in calls.into_iter().flatten().enumerate() {
            if call.is_object() && !py::truthy(&call["id"]) {
                call["id"] = format!("call_{chat_id}_{at}").into();
            }
        }
        if !py::truthy(&usage) {
            let calls = Value::from(rows(&message["tool_calls"]));
            let said = text_of(&message, "content") + &py::dumps(&calls);
            let sent =
                tokenize::count_messages(app, rows(&body["messages"]), Some(&body["tools"])).max(1);
            let said = tokenize::count_text(app, &said).max(1);
            usage = json!({"prompt_tokens": sent, "completion_tokens": said, "total_tokens": sent + said});
        }
        let config = app.part::<Config>();
        let model = if model.is_empty() {
            &config.tool_backend_model
        } else {
            model
        };
        if !streaming {
            return json_response(
                200,
                &client_tools_wrap(&message, chat_id, model, Some(&usage)),
            );
        }
        let events = client_tools_sse(message, chat_id.to_owned(), model.to_owned(), Some(usage));
        sse_response(events.map(Ok).boxed())
    })
}

#[cfg(test)]
mod tests;
