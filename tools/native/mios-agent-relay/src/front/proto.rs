// AI-hint: The MCP server protocol: JSON-RPC, version negotiation of both eras, cancellation, elicitation and stdio transport.
// AI-related: usr/libexec/mios/mios-mcp-server
//! A transport decodes a body with `decode`, then gives requests to `Session::answer` and the rest to
//! `Session::notice`. Over HTTP a session is
//! - `Session::new(Era::Handshake, out)` per Mcp-Session-Id, `out` writing to its open GET stream;
//! - `Session::new(Era::Stateless, out)` per POST to a server without sessions;
//! - `Session::new(Era::Modern, out)` per POST whose version header is not in `HANDSHAKE`. Check it first with
//!   `envelope`, whose rung compares the headers; a posted notification is acknowledged and not given to `notice`.
//!
//! `answer` runs the handler on the calling thread and returns the whole JSON-RPC reply, or None for a request
//! the client cancelled. `Session::close` ends every running request. After `serve_stdio` returns, handlers that
//! were still running may be finishing: the process exit waits for them.
use super::{
    catalog::{SERVER_NAME, SERVER_VERSION},
    common::*,
};
use crate::obj;
use mios_runtime::support::Json;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::{AsFd, AsRawFd},
        unix::net::UnixStream,
    },
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc, Arc, Condvar, Mutex,
    },
    time::Duration,
};

/// What a tool handler knows about its request.
pub struct Ctx {
    /// Set for a request that came over HTTP.
    pub http: Option<HttpInfo>,
    /// Set when the client declared the elicitation capability and can be asked.
    pub elicit: Option<Box<super::catalog::Elicit<'static>>>,
    pub cancelled: Arc<AtomicBool>,
}
#[derive(Clone, Default)]
pub struct HttpInfo {
    pub without: String,
    pub control_user: Option<String>,
    /// Every Mcp-Method and Mcp-Name header, decoded; None for a malformed one.
    pub methods: Vec<Option<String>>,
    pub names: Vec<Option<String>>,
}
impl HttpInfo {
    /// Someone between here and the client reads only the headers, so one that is given says what is called.
    pub fn routes_to(&self, tool: &str) -> bool {
        let all = |given: &[Option<String>], want| given.iter().all(|x| x.as_deref() == Some(want));
        all(&self.methods, "tools/call") && all(&self.names, tool)
    }
}
/// The application behind the protocol. Lists return the result object without protocol fields the engine adds.
pub trait Handler: Send + Sync {
    fn list_tools(&self, ctx: &Ctx) -> Result<Json, RpcError>;
    fn call_tool(&self, ctx: &Ctx, name: &str, arguments: Json) -> Result<Json, RpcError>;
    fn has_resources(&self) -> bool;
    fn list_resources(&self, ctx: &Ctx) -> Result<Json, RpcError>;
    fn read_resource(&self, ctx: &Ctx, uri: &str) -> Result<Json, RpcError>;
}

pub const HANDSHAKE: [&str; 4] = ["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"];
pub const MODERN: &str = "2026-07-28";
pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;
pub const UNSUPPORTED_VERSION: i64 = -32022;
pub const CONNECTION_CLOSED: i64 = -32000;
const VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_KEY: &str = "io.modelcontextprotocol/serverInfo";
/// Handlers running at once for a stdio client; more requests wait their turn.
const RUNNING_LIMIT: usize = 64;

// ---- Shapes: which fields a message has, by the published schema. Unknown fields and nulls are dropped.

enum Is {
    Any,
    Str,
    Bool,
    Int,
    /// A number from 0 to 1.
    Share,
    Token,
    Map,
    /// What a form's field may hold.
    Plain,
    One(&'static [&'static str]),
    /// May be absent but not null.
    Set(&'static Is),
    Row(&'static [Field]),
    List(&'static Is),
    Dict(&'static Is),
    Either(&'static [Is]),
    Block,
}
/// Name, kind, required.
type Field = (&'static str, Is, bool);

const TEXTS: Is = Is::Dict(&Is::Str);
const ROLE: Is = Is::One(&["assistant", "user"]);
const TOKEN: Field = ("progressToken", Is::Set(&Is::Token), false);
const ICON: &[Field] = &[
    ("mimeType", Is::Str, false),
    ("sizes", Is::List(&Is::Str), false),
    ("src", Is::Str, true),
    ("theme", Is::One(&["dark", "light"]), false),
];
const IMPLEMENTATION: &[Field] = &[
    ("description", Is::Str, false),
    ("icons", Is::List(&Is::Row(ICON)), false),
    ("name", Is::Str, true),
    ("title", Is::Str, false),
    ("version", Is::Str, true),
    ("websiteUrl", Is::Str, false),
];
const MODES: Is = Is::Row(&[("form", Is::Map, false), ("url", Is::Map, false)]);
const SAMPLING: Is = Is::Row(&[("context", Is::Map, false), ("tools", Is::Map, false)]);
const CAPABILITIES: &[Field] = &[
    ("elicitation", MODES, false),
    ("experimental", Is::Dict(&Is::Map), false),
    ("extensions", Is::Dict(&Is::Map), false),
    ("roots", Is::Row(&[("listChanged", Is::Bool, false)]), false),
    ("sampling", SAMPLING, false),
    (
        "tasks",
        Is::Row(&[
            ("cancel", Is::Map, false),
            ("list", Is::Map, false),
            (
                "requests",
                Is::Row(&[
                    ("elicitation", Is::Row(&[("create", Is::Map, false)]), false),
                    (
                        "sampling",
                        Is::Row(&[("createMessage", Is::Map, false)]),
                        false,
                    ),
                ]),
                false,
            ),
        ]),
        false,
    ),
];
const MODERN_CAPABILITIES: &[Field] = &[
    ("elicitation", MODES, false),
    ("experimental", Is::Dict(&Is::Map), false),
    ("extensions", Is::Dict(&Is::Map), false),
    ("roots", Is::Map, false),
    ("sampling", SAMPLING, false),
];
const LEVELS: Is = Is::One(&[
    "debug",
    "info",
    "notice",
    "warning",
    "error",
    "critical",
    "alert",
    "emergency",
]);
const ENVELOPE: &[Field] = &[
    (CAPABILITIES_KEY, Is::Row(MODERN_CAPABILITIES), true),
    (
        "io.modelcontextprotocol/clientInfo",
        Is::Row(IMPLEMENTATION),
        false,
    ),
    ("io.modelcontextprotocol/logLevel", LEVELS, false),
    (VERSION_KEY, Is::Str, true),
    TOKEN,
];
const ANNOTATIONS: Field = (
    "annotations",
    Is::Row(&[
        ("audience", Is::List(&ROLE), false),
        ("lastModified", Is::Str, false),
        ("priority", Is::Share, false),
    ]),
    false,
);
const META: Field = ("_meta", Is::Map, false);
const TOOL: &[Field] = &[
    META,
    (
        "annotations",
        Is::Row(&[
            ("destructiveHint", Is::Bool, false),
            ("idempotentHint", Is::Bool, false),
            ("openWorldHint", Is::Bool, false),
            ("readOnlyHint", Is::Bool, false),
            ("title", Is::Str, false),
        ]),
        false,
    ),
    ("description", Is::Str, false),
    (
        "execution",
        Is::Row(&[(
            "taskSupport",
            Is::One(&["forbidden", "optional", "required"]),
            false,
        )]),
        false,
    ),
    ("icons", Is::List(&Is::Row(ICON)), false),
    ("inputSchema", Is::Map, true),
    ("name", Is::Str, true),
    ("outputSchema", Is::Map, false),
    ("title", Is::Str, false),
];
const RESOURCE: &[Field] = &[
    META,
    ANNOTATIONS,
    ("description", Is::Str, false),
    ("icons", Is::List(&Is::Row(ICON)), false),
    ("mimeType", Is::Str, false),
    ("name", Is::Str, true),
    ("size", Is::Int, false),
    ("title", Is::Str, false),
    ("uri", Is::Str, true),
];
const TEXT_CONTENTS: &[Field] = &[
    META,
    ("mimeType", Is::Str, false),
    ("text", Is::Str, true),
    ("uri", Is::Str, true),
];
const BLOB_CONTENTS: &[Field] = &[
    META,
    ("blob", Is::Str, true),
    ("mimeType", Is::Str, false),
    ("uri", Is::Str, true),
];
const MEDIA: &[Field] = &[
    META,
    ANNOTATIONS,
    ("data", Is::Str, true),
    ("mimeType", Is::Str, true),
];
const BLOCKS: [(&str, &[Field]); 5] = [
    ("text", &[META, ANNOTATIONS, ("text", Is::Str, true)]),
    ("image", MEDIA),
    ("audio", MEDIA),
    ("resource_link", RESOURCE),
    (
        "resource",
        &[META, ANNOTATIONS, ("resource", CONTENTS, true)],
    ),
];
const CONTENTS: Is = Is::Either(&[Is::Row(TEXT_CONTENTS), Is::Row(BLOB_CONTENTS)]);
const CALL_RESULT: &[Field] = &[
    META,
    ("content", Is::List(&Is::Block), true),
    ("isError", Is::Set(&Is::Bool), false),
    ("resultType", Is::Set(&Is::Str), false),
    ("structuredContent", Is::Any, false),
];

const ELICITED: &[Field] = &[
    META,
    ("action", Is::One(&["accept", "cancel", "decline"]), true),
    ("content", Is::Dict(&Is::Plain), false),
];
/// What a client may send back for the questions of an earlier result.
const RESPONSES: Is = Is::Dict(&Is::Either(&[
    Is::Row(ELICITED),
    Is::Row(&[(
        "roots",
        Is::List(&Is::Row(&[
            META,
            ("name", Is::Str, false),
            ("uri", Is::Str, true),
        ])),
        true,
    )]),
    Is::Row(&[
        META,
        ("content", SAMPLED, true),
        ("model", Is::Str, true),
        ("role", ROLE, true),
        ("stopReason", Is::Str, false),
    ]),
]));
const SAMPLED: Is = Is::Either(&[SAMPLE, Is::List(&SAMPLE)]);
const SAMPLE: Is = Is::Either(&[
    Is::Row(&[
        META,
        ("id", Is::Str, true),
        ("input", Is::Map, true),
        ("name", Is::Str, true),
        ("type", Is::One(&["tool_use"]), true),
    ]),
    Is::Row(&[
        META,
        ("content", Is::List(&Is::Block), true),
        ("isError", Is::Bool, false),
        ("toolUseId", Is::Str, true),
        ("type", Is::One(&["tool_result"]), true),
    ]),
    Is::Block,
]);
const COMPLETE: &[Field] = &[
    (
        "argument",
        Is::Row(&[("name", Is::Str, true), ("value", Is::Str, true)]),
        true,
    ),
    ("context", Is::Row(&[("arguments", TEXTS, false)]), false),
    (
        "ref",
        Is::Either(&[
            Is::Row(&[
                ("name", Is::Str, true),
                ("title", Is::Str, false),
                ("type", Is::One(&["ref/prompt"]), true),
            ]),
            Is::Row(&[
                ("type", Is::One(&["ref/resource"]), true),
                ("uri", Is::Str, true),
            ]),
        ]),
        true,
    ),
];
const LISTEN: Is = Is::Row(&[
    ("promptsListChanged", Is::Bool, false),
    ("resourceSubscriptions", Is::List(&Is::Str), false),
    ("resourcesListChanged", Is::Bool, false),
    ("toolsListChanged", Is::Bool, false),
]);

/// VALUE as the schema's kind reads it. Numbers and flags may come as each other or as text, text only as text.
fn fit(value: &Json, kind: &Is) -> Option<Json> {
    let same = |good: bool| good.then(|| value.clone());
    match kind {
        Is::Any => same(true),
        Is::Str => same(value.as_str().is_some()),
        Is::Map => same(matches!(value, Json::Dict(_))),
        Is::One(names) => same(value.as_str().is_some_and(|text| names.contains(&text))),
        Is::Token if value.as_str().is_some() => same(true),
        Is::Token | Is::Int => whole(value).map(Json::Int),
        Is::Share => match value {
            Json::Bool(flag) => Some(f64::from(u8::from(*flag))),
            Json::Str(text) => text.trim().parse().ok(),
            _ => value.number(),
        }
        .filter(|share| (0.0..=1.0).contains(share))
        .map(Json::Float),
        Is::Bool => match value {
            Json::Bool(flag) => Some(*flag),
            Json::Str(text) => match text.to_lowercase().as_str() {
                "1" | "on" | "t" | "true" | "y" | "yes" => Some(true),
                "0" | "f" | "false" | "n" | "no" | "off" => Some(false),
                _ => None,
            },
            _ => whole(value)
                .filter(|flag| (0..=1).contains(flag))
                .map(|flag| flag == 1),
        }
        .map(Json::Bool),
        Is::Plain => match value {
            Json::Dict(_) => None,
            Json::List(_) => fit(value, &Is::List(&Is::Str)),
            _ => same(true),
        },
        Is::Set(kind) => fit(value, kind),
        Is::Row(fields) => fit_row(value, fields),
        Is::List(kind) => match value {
            Json::List(rows) => rows
                .iter()
                .map(|row| fit(row, kind))
                .collect::<Option<_>>()
                .map(Json::List),
            _ => None,
        },
        Is::Dict(kind) => match value {
            Json::Dict(rows) => rows
                .iter()
                .map(|(key, row)| Some((key.clone(), fit(row, kind)?)))
                .collect::<Option<_>>()
                .map(Json::Dict),
            _ => None,
        },
        Is::Either(kinds) => kinds.iter().find_map(|kind| fit(value, kind)),
        Is::Block => fit_block(value),
    }
}
/// The integer VALUE stands for.
fn whole(value: &Json) -> Option<i64> {
    match value {
        Json::Int(number) => Some(*number),
        Json::Bool(flag) => Some(i64::from(*flag)),
        Json::Float(number) if number.fract() == 0.0 && number.abs() < 9e18 => Some(*number as i64),
        Json::Str(text) => text.trim().parse().ok(),
        _ => None,
    }
}
fn fit_row(row: &Json, fields: &[Field]) -> Option<Json> {
    let Json::Dict(_) = row else { return None };
    let mut kept = Vec::new();
    for (name, kind, required) in fields {
        match row.get(name) {
            Some(Json::Null) if matches!(kind, Is::Set(_)) => return None,
            None | Some(Json::Null) if *required => return None,
            None | Some(Json::Null) => {}
            Some(value) => kept.push((name.to_string(), fit(value, kind)?)),
        }
    }
    Some(Json::Dict(kept))
}
fn fit_block(row: &Json) -> Option<Json> {
    BLOCKS
        .iter()
        .filter(|(kind, _)| {
            row.get("type")
                .is_none_or(|named| named.as_str() == Some(kind))
        })
        .find_map(|(kind, fields)| {
            let mut kept = fit_row(row, fields)?;
            kept.put("type", *kind);
            Some(kept)
        })
}
/// `types.Resource.model_validate(row)` would hold.
pub fn valid_resource(row: &Json) -> bool {
    fit_row(row, RESOURCE).is_some()
}

/// A tool's schema members as a client may read them; older versions restrict them further.
fn fit_tool(mut tool: Json, modern: bool) -> Option<Json> {
    for (key, input) in [("inputSchema", true), ("outputSchema", false)] {
        let Some(Json::Dict(mut rows)) = tool.take(key) else {
            continue;
        };
        rows.retain(|row| row.1 != Json::Null);
        let schema = Json::Dict(rows);
        let object = schema.s("type") == "object";
        let listed = schema
            .get("required")
            .is_none_or(|names| fit(names, &Is::List(&Is::Str)).is_some());
        let members = match schema.get("properties") {
            None => true,
            Some(Json::Dict(rows)) => rows
                .iter()
                .all(|row| matches!(row.1, Json::Dict(_) | Json::Bool(_))),
            Some(_) => false,
        };
        let text = |key: &str| schema.get(key).is_none_or(|value| value.as_str().is_some());
        if !text("$schema") || !(object || modern && !input) || !(modern || listed && members) {
            return None;
        }
        tool.put(key, schema);
    }
    if modern {
        tool.take("execution");
    }
    Some(tool)
}

/// The parameters of METHOD, or None for a method this version does not have.
fn parameters(method: &str, modern: bool) -> Option<&'static [Field]> {
    let known = match method {
        "initialize"
        | "ping"
        | "logging/setLevel"
        | "resources/subscribe"
        | "resources/unsubscribe" => !modern,
        "server/discover" | "subscriptions/listen" => modern,
        _ => true,
    };
    let fields: &[Field] = match method {
        "initialize" => &[
            ("capabilities", Is::Row(CAPABILITIES), true),
            ("clientInfo", Is::Row(IMPLEMENTATION), true),
            ("protocolVersion", Is::Str, true),
        ],
        "ping" | "server/discover" => &[],
        "tools/list" | "prompts/list" | "resources/list" | "resources/templates/list" => {
            &[("cursor", Is::Str, false)]
        }
        "tools/call" => &[
            ("arguments", Is::Map, false),
            ("inputResponses", RESPONSES, false),
            ("name", Is::Str, true),
            ("requestState", Is::Str, false),
            ("task", Is::Row(&[("ttl", Is::Int, false)]), false),
        ],
        "resources/read" => &[
            ("inputResponses", RESPONSES, false),
            ("requestState", Is::Str, false),
            ("uri", Is::Str, true),
        ],
        "resources/subscribe" | "resources/unsubscribe" => &[("uri", Is::Str, true)],
        "prompts/get" if modern => &[
            ("arguments", TEXTS, false),
            ("inputResponses", RESPONSES, false),
            ("name", Is::Str, true),
            ("requestState", Is::Str, false),
        ],
        "prompts/get" => &[("arguments", TEXTS, false), ("name", Is::Str, true)],
        "logging/setLevel" => &[("level", LEVELS, true)],
        "completion/complete" => COMPLETE,
        "subscriptions/listen" => &[("notifications", LISTEN, true)],
        _ => return None,
    };
    known.then_some(fields)
}

fn invalid_params() -> RpcError {
    with_data(INVALID_PARAMS, "Invalid request parameters", "")
}
fn not_found(method: &str) -> RpcError {
    with_data(METHOD_NOT_FOUND, "Method not found", method)
}
fn with_data(code: i64, message: &str, data: impl ToJson) -> RpcError {
    RpcError {
        data: Some(data.to_json()),
        ..rpc_error(code, message)
    }
}

// ---- Messages

pub struct Request {
    pub id: Json,
    pub method: String,
    pub params: Json,
}
pub enum Message {
    Request(Request),
    Notification {
        method: String,
        params: Json,
    },
    Response {
        id: Json,
        outcome: Result<Json, RpcError>,
    },
}
/// Text that is no message. `request` is false when nobody waits for an answer to it.
pub struct Reject {
    pub request: bool,
    pub id: Json,
    pub error: RpcError,
}

fn valid_id(id: &Json) -> bool {
    matches!(id, Json::Int(_) | Json::Str(_))
}
/// "7" and 7 are one id.
fn same_id(a: &Json, b: &Json) -> bool {
    let number = |id: &Json| match id {
        Json::Str(text) => text.trim().parse().map_or_else(|_| id.clone(), Json::Int),
        _ => id.clone(),
    };
    number(a) == number(b)
}
fn is_request(row: &Json) -> bool {
    // A client may write a notification's absent id as null.
    row.has("method")
        && row
            .get("id")
            .is_some_and(|id| valid_id(id) || !row.s("method").starts_with("notifications/"))
}

pub fn decode(text: &str) -> Result<Message, Reject> {
    let reject = |row: &Json, code, message| {
        let request = is_request(row);
        let id = row.get("id").filter(|id| {
            request && valid_id(id) && !id.as_str().is_some_and(|id| id.contains('\u{fffd}'))
        });
        Reject {
            request,
            id: id.cloned().unwrap_or(Json::Null),
            error: rpc_error(code, message),
        }
    };
    let row = match strict_json(text) {
        Ok(row) => row,
        Err(_) => {
            let (text, whole) = repair(text);
            let row = strict_json(&text).map(odd_numbers).unwrap_or(Json::Null);
            if !whole || row == Json::Null {
                return Err(reject(&row, PARSE_ERROR, "Parse error"));
            }
            row
        }
    };
    read_message(&row).ok_or_else(|| reject(&row, INVALID_REQUEST, "Invalid request"))
}
fn read_message(row: &Json) -> Option<Message> {
    if row.s("jsonrpc") != "2.0" {
        return None;
    }
    let id = row.get("id").filter(|id| valid_id(id));
    let params = match row.get("params") {
        None | Some(Json::Null) => Some(Json::Null),
        Some(params @ Json::Dict(_)) => Some(params.clone()),
        Some(_) => None,
    };
    if let (Some(method), Some(params)) = (row.get("method").and_then(Json::as_str), params) {
        let method = method.to_owned();
        match id {
            Some(id) => {
                return Some(Message::Request(Request {
                    id: id.clone(),
                    method,
                    params,
                }))
            }
            None if !is_request(row) => return Some(Message::Notification { method, params }),
            None => {}
        }
    }
    if let (Some(id), Some(result @ Json::Dict(_))) = (id, row.get("result")) {
        return Some(Message::Response {
            id: id.clone(),
            outcome: Ok(result.clone()),
        });
    }
    let error = row.get("error")?;
    Some(Message::Response {
        id: id
            .or(row.get("id").filter(|id| **id == Json::Null))?
            .clone(),
        outcome: Err(RpcError {
            code: error.int("code")?,
            message: error.get("message")?.as_str()?.to_owned(),
            data: error.get("data").cloned(),
        }),
    })
}
/// Marks a number JSON has no form for, such as the NaN some clients write.
const ODD: &str = "\0number ";
fn odd_numbers(value: Json) -> Json {
    match value {
        Json::Str(text) => match text.strip_prefix(ODD).map(str::parse) {
            Some(Ok(number)) => Json::Float(number),
            _ => Json::Str(text),
        },
        Json::List(rows) => Json::List(rows.into_iter().map(odd_numbers).collect()),
        Json::Dict(rows) => Json::Dict(
            rows.into_iter()
                .map(|row| (row.0, odd_numbers(row.1)))
                .collect(),
        ),
        _ => value,
    }
}
/// TEXT with NaN and numbers out of range marked, half surrogate pairs replaced and deep nesting cut, so that a
/// request the parser refuses still shows its id. True when only numbers changed: nothing is lost then.
fn repair(text: &str) -> (String, bool) {
    let (mut out, mut depth, mut quoted) = (String::with_capacity(text.len()), 0, false);
    let mut whole = true;
    let mut marked;
    let mut rest = text;
    let half = |text: &str, range: std::ops::Range<u32>| {
        text.strip_prefix("\\u")
            .and_then(|hex| hex.get(..4))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .is_some_and(|unit| range.contains(&unit))
    };
    while let Some(c) = rest.chars().next() {
        let mut piece = &rest[..c.len_utf8()];
        let mut shown = piece;
        match c {
            '\\' if quoted => {
                let next = rest[1..].chars().next().map_or(0, char::len_utf8);
                piece = &rest[..1 + next];
                shown = piece;
                if half(rest, 0xd800..0xdc00) && half(&rest[6..], 0xdc00..0xe000) {
                    piece = &rest[..12];
                    shown = piece;
                } else if half(rest, 0xd800..0xe000) {
                    piece = &rest[..6];
                    shown = "\\ufffd";
                    whole = false;
                }
            }
            '"' => quoted = !quoted,
            '[' | '{' if !quoted => depth += 1,
            '-' | '0'..='9' | 'I' | 'N' if !quoted => {
                let end = rest.find(|c: char| !c.is_ascii_alphanumeric() && !"+-.".contains(c));
                piece = &rest[..end.unwrap_or(rest.len())];
                shown = piece;
                let named = ["NaN", "Infinity", "-Infinity"].contains(&piece);
                let digits = piece
                    .trim_start_matches('-')
                    .starts_with(|c: char| c.is_ascii_digit());
                if named || digits && piece.parse().is_ok_and(f64::is_infinite) {
                    marked = format!("\"\\u0000{}{piece}\"", &ODD[1..]);
                    shown = &marked;
                }
            }
            _ => {}
        }
        if depth <= 100 {
            out.push_str(shown);
        } else {
            whole = false;
            if depth == 101 && !quoted && matches!(c, '[' | '{') {
                out.push('0');
            }
        }
        if !quoted && matches!(c, ']' | '}') {
            depth -= 1;
        }
        rest = &rest[piece.len()..];
    }
    (out, whole)
}

/// The complete JSON-RPC answer to request ID.
pub fn reply(id: &Json, outcome: Result<Json, RpcError>) -> Json {
    match outcome {
        Ok(result) => obj! { "jsonrpc" => "2.0", "id" => id, "result" => result },
        Err(error) => {
            let mut body = obj! { "code" => error.code, "message" => error.message };
            if let Some(data) = error.data {
                body.put("data", data);
            }
            obj! { "jsonrpc" => "2.0", "id" => id, "error" => body }
        }
    }
}

/// The checks a modern request's `_meta` passes before its method is looked at. RUNG gets the protocol version
/// and compares it, the method and the name with the HTTP headers; it runs before the version is judged.
pub fn envelope(
    params: &Json,
    rung: impl FnOnce(&Json) -> Result<(), RpcError>,
) -> Result<(), RpcError> {
    let Some(meta @ Json::Dict(_)) = params.get("_meta") else {
        return Err(rpc_error(
            INVALID_PARAMS,
            format!("params._meta must be an object carrying the required '{VERSION_KEY}' and '{CAPABILITIES_KEY}' envelope keys"),
        ));
    };
    let missing: Vec<&str> = [VERSION_KEY, CAPABILITIES_KEY]
        .into_iter()
        .filter(|key| !meta.has(key))
        .collect();
    if !missing.is_empty() {
        return Err(rpc_error(
            INVALID_PARAMS,
            format!(
                "params._meta is missing the required envelope key(s): {}",
                missing.join(", ")
            ),
        ));
    }
    let version = meta.get(VERSION_KEY).unwrap_or(&Json::Null);
    rung(version)?;
    match version.as_str() {
        None => Err(rpc_error(
            INVALID_PARAMS,
            "the protocol-version envelope value must be a string",
        )),
        Some(version) => served(version),
    }
}
/// Refuses a modern version this server does not serve.
pub fn served(version: &str) -> Result<(), RpcError> {
    if version == MODERN {
        return Ok(());
    }
    Err(with_data(
        UNSUPPORTED_VERSION,
        "Unsupported protocol version",
        obj! { "supported" => [MODERN], "requested" => version },
    ))
}
/// A modern request's `_meta` holds in full. Over HTTP such a request's -32602 is the handler's own, with status 200.
pub fn valid_envelope(params: &Json) -> bool {
    params
        .get("_meta")
        .is_some_and(|meta| fit_row(meta, ENVELOPE).is_some())
}

// ---- Sessions

#[derive(Clone, Copy, PartialEq)]
pub enum Era {
    /// The first request decides, and the other era is refused from then on.
    Opening,
    /// Ready after `initialize`.
    Handshake,
    /// One request of an older version, without `initialize`.
    Stateless,
    Modern,
}
type Out = Box<dyn Fn(&Json) + Send + Sync>;

struct State {
    era: Era,
    /// The era came from the first request.
    exclusive: bool,
    ready: bool,
    asks: bool,
    closed: bool,
    last_ask: i64,
    asked: BTreeMap<i64, Option<Result<Json, RpcError>>>,
    running: Vec<(Json, Arc<AtomicBool>)>,
}
pub struct Session {
    /// Sends the client a request or notification of the server's own.
    out: Out,
    state: Mutex<State>,
    changed: Condvar,
}

impl Session {
    pub fn new(era: Era, out: Out) -> Arc<Session> {
        Arc::new(Session {
            out,
            state: Mutex::new(State {
                exclusive: era == Era::Opening,
                ready: era == Era::Stateless,
                era,
                asks: false,
                closed: false,
                last_ask: 0,
                asked: BTreeMap::new(),
                running: Vec::new(),
            }),
            changed: Condvar::new(),
        })
    }

    /// Answer one request on this thread; None once the client cancelled it or the session closed.
    pub fn answer(
        self: &Arc<Self>,
        handler: &dyn Handler,
        request: &Request,
        http: Option<HttpInfo>,
    ) -> Option<Json> {
        let mark = self.begin(&request.id);
        let done = self
            .check(handler, request)
            .and_then(|done| done.map_or_else(|| self.run(handler, request, http, &mark), Ok));
        self.settle(&request.id, &mark, done)
    }

    fn begin(&self, id: &Json) -> Arc<AtomicBool> {
        let mut state = lock(&self.state);
        let mark = Arc::new(AtomicBool::new(state.closed));
        state.running.push((id.clone(), mark.clone()));
        mark
    }
    /// Whoever sets the mark first decides how the request ends.
    fn settle(
        &self,
        id: &Json,
        mark: &Arc<AtomicBool>,
        outcome: Result<Json, RpcError>,
    ) -> Option<Json> {
        lock(&self.state)
            .running
            .retain(|row| !Arc::ptr_eq(&row.1, mark));
        (!mark.swap(true, SeqCst)).then(|| reply(id, outcome))
    }

    /// Everything but the handler's work: the finished result, or None when REQUEST is for the handler.
    fn check(&self, handler: &dyn Handler, request: &Request) -> Result<Option<Json>, RpcError> {
        let Request { method, params, .. } = request;
        let mut state = lock(&self.state);
        let enveloped = method != "initialize"
            && matches!(params.get("_meta"), Some(meta @ Json::Dict(_)) if meta.has(VERSION_KEY));
        if state.era == Era::Opening {
            state.era = if enveloped {
                Era::Modern
            } else {
                Era::Handshake
            };
        }
        let modern = state.era == Era::Modern;
        if modern {
            if method == "initialize" {
                let mut data = obj! { "supported" => [MODERN] };
                if let Some(version) = params.get("protocolVersion").and_then(Json::as_str) {
                    data.put("requested", version);
                }
                return Err(with_data(UNSUPPORTED_VERSION, "connection is serving the 2026-07-28 protocol; the initialize handshake is not accepted", data));
            }
            envelope(params, |_| Ok(()))?;
        } else if enveloped && state.exclusive {
            return Err(rpc_error(INVALID_REQUEST, "this connection serves the handshake protocol era; requests carrying the 2026-07-28 envelope are not accepted on it"));
        }
        let fields = parameters(method, modern).ok_or_else(|| not_found(method))?;
        let given = if *params == Json::Null {
            &Json::Dict(Vec::new())
        } else {
            params
        };
        let meta = match given.get("_meta") {
            _ if modern => valid_envelope(given),
            None | Some(Json::Null) => true,
            Some(meta) => fit_row(meta, &[TOKEN]).is_some(),
        };
        if !meta || fit_row(given, fields).is_none() {
            return Err(invalid_params());
        }
        match method.as_str() {
            "initialize" => {
                let asked = params.s("protocolVersion");
                let version = HANDSHAKE.into_iter().find(|known| *known == asked);
                state.ready = true;
                state.asks = params
                    .at("capabilities.elicitation")
                    .is_some_and(|modes| *modes != Json::Null);
                return Ok(Some(obj! {
                    "protocolVersion" => version.unwrap_or(HANDSHAKE[3]),
                    "capabilities" => capabilities(handler),
                    "serverInfo" => server_info(),
                }));
            }
            "ping" => return Ok(Some(obj! {})),
            "server/discover" => {
                let found = obj! { "supportedVersions" => [MODERN], "capabilities" => capabilities(handler) };
                return Ok(Some(stamp(found, true)));
            }
            "tools/list" | "tools/call" => {}
            "resources/list" | "resources/read" if handler.has_resources() => {}
            _ => return Err(not_found(method)),
        }
        if !modern && !state.ready {
            return Err(with_data(
                INVALID_PARAMS,
                "Received request before initialization was complete",
                "",
            ));
        }
        Ok(None)
    }

    /// The handler's work on a checked request, as the client's version shows it.
    fn run(
        self: &Arc<Self>,
        handler: &dyn Handler,
        request: &Request,
        http: Option<HttpInfo>,
        mark: &Arc<AtomicBool>,
    ) -> Result<Json, RpcError> {
        let (modern, asks) = {
            let state = lock(&self.state);
            (state.era == Era::Modern, state.asks)
        };
        let elicit = asks.then(|| {
            let (session, mark) = (self.clone(), mark.clone());
            Box::new(move |message: &str, schema: &Json| session.elicit(&mark, message, schema))
                as Box<super::catalog::Elicit<'static>>
        });
        let ctx = Ctx {
            http,
            elicit,
            cancelled: mark.clone(),
        };
        let params = &request.params;
        let method = request.method.as_str();
        let found = catch_unwind(AssertUnwindSafe(|| match method {
            "tools/list" => handler.list_tools(&ctx),
            "tools/call" => {
                let arguments = params
                    .get("arguments")
                    .filter(|given| **given != Json::Null);
                let arguments = arguments.cloned().unwrap_or(obj! {});
                handler.call_tool(&ctx, params.s("name"), arguments)
            }
            "resources/list" => handler.list_resources(&ctx),
            _ => handler.read_resource(&ctx, params.s("uri")),
        }))
        .unwrap_or_else(|_| Err(rpc_error(INTERNAL_ERROR, "Internal server error")))?;
        let unfit = || rpc_error(INTERNAL_ERROR, "Handler returned an invalid result");
        let page = |key, kind| {
            fit_row(
                &found,
                &[META, ("nextCursor", Is::Str, false), (key, kind, true)],
            )
        };
        let mut result = match method {
            "tools/list" => page("tools", Is::List(&Is::Row(TOOL))),
            "tools/call" => fit_row(&found, CALL_RESULT),
            "resources/list" => page("resources", Is::List(&Is::Row(RESOURCE))),
            _ => fit_row(&found, &[("contents", Is::List(&CONTENTS), true)]),
        }
        .ok_or_else(invalid_params)?;
        if method == "tools/call" {
            if !result.has("isError") {
                result.put("isError", false);
            }
            let content = result.get("structuredContent");
            if !modern && !matches!(content, None | Some(Json::Dict(_))) {
                return Err(unfit());
            }
        }
        if let Some(Json::List(tools)) = result.take("tools") {
            let tools: Option<Vec<Json>> = tools
                .into_iter()
                .map(|tool| fit_tool(tool, modern))
                .collect();
            result.put("tools", tools.ok_or_else(unfit)?);
        }
        if !modern {
            result.take("resultType");
            return Ok(finite(result));
        }
        for key in ["content", "contents", "resources", "tools"] {
            if let Some(Json::List(mut rows)) = result.take(key) {
                rows.iter_mut().for_each(prune);
                result.put(key, rows);
            }
        }
        prune(&mut result);
        Ok(stamp(finite(result), method != "tools/call"))
    }

    /// Ask the client's person and wait for the answer, the request's cancellation or the end of the session.
    fn elicit(
        &self,
        mark: &AtomicBool,
        message: &str,
        schema: &Json,
    ) -> Result<(String, Json), String> {
        let mut state = lock(&self.state);
        if state.closed || mark.load(SeqCst) {
            // Nobody waits for this call any more, so nobody is asked.
            return Err("Connection closed".into());
        }
        state.last_ask += 1;
        let id = state.last_ask;
        state.asked.insert(id, None);
        drop(state);
        (self.out)(&obj! {
            "jsonrpc" => "2.0", "id" => id, "method" => "elicitation/create",
            "params" => obj! { "mode" => "form", "message" => message, "requestedSchema" => schema },
        });
        let state = lock(&self.state);
        let mut state = self
            .changed
            .wait_while(state, |state| {
                !state.closed
                    && !mark.load(SeqCst)
                    && !state.asked.get(&id).is_some_and(Option::is_some)
            })
            .unwrap_or_else(|held| held.into_inner());
        let answer = state.asked.remove(&id).flatten();
        let closed = state.closed;
        drop(state);
        match answer {
            Some(answer) => read_answer(&answer.map_err(|error| error.message)?),
            None if closed => Err("Connection closed".into()),
            None => {
                (self.out)(&obj! {
                    "jsonrpc" => "2.0", "method" => "notifications/cancelled",
                    "params" => obj! { "requestId" => id, "reason" => "caller cancelled" },
                });
                Err("Request cancelled".into())
            }
        }
    }

    /// Take a notification or a response from the client.
    pub fn notice(&self, message: Message) {
        let mut state = lock(&self.state);
        match message {
            Message::Notification { method, params } if method == "notifications/cancelled" => {
                let Some(id) = params.get("requestId") else {
                    return;
                };
                if let Some((_, mark)) = state.running.iter().rev().find(|row| same_id(&row.0, id))
                {
                    mark.store(true, SeqCst);
                }
            }
            Message::Notification { method, params } if method == "notifications/initialized" => {
                state.ready |= fit_row(&params, &[META]).is_some() || params == Json::Null;
            }
            Message::Response { id, outcome } => {
                let asked = state
                    .asked
                    .iter_mut()
                    .find(|row| same_id(&Json::Int(*row.0), &id));
                if let Some((_, slot @ None)) = asked {
                    *slot = Some(outcome);
                }
            }
            _ => {}
        }
        self.changed.notify_all();
    }

    /// End the session: every running request is cancelled. The ids that got no answer.
    pub fn close(&self) -> Vec<Json> {
        let mut state = lock(&self.state);
        state.closed = true;
        let running = std::mem::take(&mut state.running);
        self.changed.notify_all();
        running
            .into_iter()
            .filter(|(_, mark)| !mark.swap(true, SeqCst))
            .map(|(id, _)| id)
            .collect()
    }
}

fn read_answer(answer: &Json) -> Result<(String, Json), String> {
    let answer = fit_row(answer, ELICITED).ok_or("the client sent an invalid ElicitResult")?;
    let content = answer.get("content").cloned().unwrap_or(Json::Null);
    Ok((answer.s("action").into(), content))
}
fn server_info() -> Json {
    obj! { "name" => SERVER_NAME, "version" => SERVER_VERSION }
}
fn capabilities(handler: &dyn Handler) -> Json {
    let mut found = obj! {};
    if handler.has_resources() {
        found.put(
            "resources",
            obj! { "subscribe" => false, "listChanged" => false },
        );
    }
    found.put("tools", obj! { "listChanged" => false });
    found
}
/// Drops the nulls of ROW's `_meta`, which the modern schema has no use for.
fn prune(row: &mut Json) {
    if let Some(Json::Dict(mut rows)) = row.take("_meta") {
        rows.retain(|row| row.1 != Json::Null);
        row.put("_meta", Json::Dict(rows));
    }
    if let Some(mut inner @ Json::Dict(_)) = row.take("resource") {
        prune(&mut inner);
        row.put("resource", inner);
    }
}
/// JSON has no NaN or infinity, so a client reads null.
fn finite(value: Json) -> Json {
    match value {
        Json::Float(number) if !number.is_finite() => Json::Null,
        Json::List(rows) => Json::List(rows.into_iter().map(finite).collect()),
        Json::Dict(rows) => {
            Json::Dict(rows.into_iter().map(|row| (row.0, finite(row.1))).collect())
        }
        _ => value,
    }
}
/// The fields every modern result carries.
fn stamp(mut result: Json, cacheable: bool) -> Json {
    if !result.has("resultType") {
        result.put("resultType", "complete");
    }
    if cacheable {
        result.put("ttlMs", 0);
        result.put("cacheScope", "private");
    }
    let mut meta = result.take("_meta").unwrap_or(obj! {});
    if matches!(meta.get(SERVER_KEY), None | Some(Json::Null)) {
        meta.put(SERVER_KEY, server_info());
    }
    result.put("_meta", meta);
    result
}

// ---- stdio

/// Handlers now running for stdio clients.
static BUSY: Mutex<usize> = Mutex::new(0);
static IDLE: Condvar = Condvar::new();

/// Wait for handlers that outlived their client, such as a worker launch, for at most five minutes.
extern "C" fn finish_running() {
    let _ = IDLE.wait_timeout_while(lock(&BUSY), Duration::from_secs(300), |busy| *busy > 0);
}

/// A line for the client, or whom to tell once every line before it is out.
type Line = Result<String, mpsc::Sender<()>>;
struct Stdio {
    handler: Arc<dyn Handler>,
    session: Arc<Session>,
    lines: mpsc::Sender<Line>,
    waiting: Mutex<VecDeque<(Request, Arc<AtomicBool>)>>,
}
impl Stdio {
    fn new(handler: Arc<dyn Handler>, mut output: impl Write + Send + 'static) -> Res<Arc<Stdio>> {
        let (lines, queue) = mpsc::channel::<Line>();
        // A thread of its own: a client may write a lot before it reads, and the reader must not wait for that.
        std::thread::Builder::new().spawn(move || {
            for line in queue {
                let sent = match line {
                    Ok(line) => output
                        .write_all(line.as_bytes())
                        .and_then(|()| output.flush()),
                    Err(waiter) => {
                        let _ = waiter.send(());
                        Ok(())
                    }
                };
                if sent.is_err() {
                    // A client that is gone also closes our input, which ends the session.
                    return;
                }
            }
        })?;
        let own = lines.clone();
        let ask = move |message: &Json| {
            let _ = own.send(Ok(message.compact(false, false) + "\n"));
        };
        Ok(Arc::new(Stdio {
            handler,
            session: Session::new(Era::Opening, Box::new(ask)),
            lines,
            waiting: Mutex::default(),
        }))
    }
    fn write(&self, message: &Json) {
        let _ = self.lines.send(Ok(message.compact(false, false) + "\n"));
    }

    /// Read messages until EOF. Only a handler's work leaves this thread.
    fn read(self: &Arc<Self>, mut input: impl BufRead) {
        let mut line = Vec::new();
        while input
            .read_until(b'\n', &mut line)
            .is_ok_and(|count| count > 0)
        {
            // A carriage return ends a line too.
            for line in line.split(|byte| *byte == b'\r') {
                self.take(&String::from_utf8_lossy(line));
            }
            line.clear();
            line.shrink_to(1 << 16);
        }
    }
    fn take(self: &Arc<Self>, line: &str) {
        match decode(line) {
            Ok(Message::Request(request)) => self.accept(request),
            Ok(message) => self.session.notice(message),
            Err(reject) if reject.request => {
                eprintln!(
                    "Rejected malformed request (id {}): {}",
                    reject.id.dumps(false, true),
                    reject.error.message
                );
                self.write(&reply(&reject.id, Err(reject.error)));
            }
            Err(_) => {}
        }
    }
    fn accept(self: &Arc<Self>, request: Request) {
        let mark = self.session.begin(&request.id);
        let done = match self.session.check(&*self.handler, &request) {
            Ok(None) => return self.hand_over(request, mark),
            Ok(Some(result)) => Ok(result),
            Err(error) => Err(error),
        };
        self.finish(&request.id, &mark, done);
    }
    fn finish(&self, id: &Json, mark: &Arc<AtomicBool>, outcome: Result<Json, RpcError>) {
        if let Some(message) = self.session.settle(id, mark, outcome) {
            self.write(&message);
        }
    }
    fn hand_over(self: &Arc<Self>, request: Request, mark: Arc<AtomicBool>) {
        let mut waiting = lock(&self.waiting);
        waiting.push_back((request, mark));
        let mut busy = lock(&BUSY);
        if *busy >= RUNNING_LIMIT {
            return;
        }
        *busy += 1;
        drop((waiting, busy));
        let own = self.clone();
        if std::thread::Builder::new()
            .spawn(move || own.work())
            .is_err()
        {
            self.work();
        }
    }
    fn work(&self) {
        loop {
            let mut waiting = lock(&self.waiting);
            let Some((request, mark)) = waiting.pop_front() else {
                // Counted out under the queue's lock, so a request pushed next starts a thread again.
                *lock(&BUSY) -= 1;
                return IDLE.notify_all();
            };
            drop(waiting);
            if mark.load(SeqCst) {
                self.finish(&request.id, &mark, Ok(Json::Null));
                continue;
            }
            let done = self.session.run(&*self.handler, &request, None, &mark);
            self.finish(&request.id, &mark, done);
        }
    }
    /// End the session; the receiver hears when the client has every line.
    fn close(&self) -> mpsc::Receiver<()> {
        for id in self.session.close() {
            self.write(&reply(
                &id,
                Err(rpc_error(CONNECTION_CLOSED, "Connection closed")),
            ));
        }
        let (waiter, sent) = mpsc::channel();
        let _ = self.lines.send(Err(waiter));
        sent
    }
}

/// Serve one client on stdin/stdout until EOF or SIGTERM. The caller releases its own resources after it returns.
pub fn serve_stdio(handler: Arc<dyn Handler>) -> Res<()> {
    let input = File::from(std::io::stdin().as_fd().try_clone_to_owned()?);
    let output = File::from(std::io::stdout().as_fd().try_clone_to_owned()?);
    // From here on children read EOF, and stray output goes to stderr instead of the client.
    let null = File::open("/dev/null")?;
    for (from, to) in [(null.as_raw_fd(), 0), (2, 1)] {
        // SAFETY: both descriptors are open, and dup2 touches no memory.
        if unsafe { libc::dup2(from, to) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    let (mut end, ended) = UnixStream::pair()?;
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::low_level::pipe::register(signal, ended.try_clone()?)?;
    }
    let server = Stdio::new(handler, output)?;
    let reader = server.clone();
    std::thread::Builder::new().spawn(move || {
        reader.read(BufReader::new(input));
        let _ = (&ended).write_all(b"E");
    })?;
    end.read_exact(&mut [0])?;
    // A client that reads nothing must not hold the shutdown.
    let _ = server.close().recv_timeout(Duration::from_secs(1));
    // SAFETY: the function takes nothing and returns nothing, as exit expects.
    unsafe { libc::atexit(finish_running) };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arr;
    use mios_runtime::support;

    /// The tools of the Python server the expected lines were captured from.
    struct Sample(&'static str);
    const TOOLS: &str = r#"[{"name":"echo","description":"é","inputSchema":{"type":"object","properties":{"x":{"type":"string"}},"required":["x"],"default":null},"annotations":{"readOnlyHint":true,"zz":1},"execution":{"taskSupport":"optional"},"junk":1,"title":null},{"name":"gate","inputSchema":{"type":"object"},"outputSchema":{"type":"object","properties":{"a":{"default":null}}},"icons":[{"src":"s","q":1}]}]"#;
    fn said(text: &str, error: bool) -> Json {
        obj! { "content" => arr![obj! { "type" => "text", "text" => text }], "isError" => error }
    }
    impl Handler for Sample {
        fn list_tools(&self, _: &Ctx) -> Result<Json, RpcError> {
            Ok(obj! { "tools" => strict_json(self.0).unwrap() })
        }
        fn call_tool(&self, ctx: &Ctx, name: &str, args: Json) -> Result<Json, RpcError> {
            match name {
                "echo" => Ok(said(&args.dumps(false, true), false)
                    .with(&obj! { "structuredContent" => args })),
                "err" => Err(with_data(-32050, "custom", obj! { "k" => 1 })),
                "sleep" => {
                    let seconds = args.get("s").and_then(Json::number).unwrap_or(1.0);
                    eprintln!("sleep began");
                    std::thread::sleep(Duration::from_secs_f64(seconds));
                    Ok(said("slept", false))
                }
                "blocks" => Ok(obj! {
                    "content" => args.get("c"), "structuredContent" => args.get("sc"),
                    "isError" => args.is_true("e"), "_meta" => obj! { "m" => 1 }, "x" => 2,
                }),
                "gate" => {
                    let schema = strict_json(r#"{"type":"object","properties":{"approve":{"type":"boolean","title":"Approve","description":"Run gate?"}},"required":["approve"]}"#).unwrap();
                    let asked = ctx
                        .elicit
                        .as_ref()
                        .map(|ask| ask("MiOS tool gate needs operator approval.", &schema));
                    Ok(match asked {
                        None => said("ran", false),
                        Some(Err(text)) if text.to_lowercase().contains("back") => {
                            said("ran", false)
                        }
                        Some(Err(text)) => said(&format!("elicitation failed: {text}"), true),
                        Some(Ok((action, content)))
                            if action == "accept" && content.is_true("approve") =>
                        {
                            said("ran", false)
                        }
                        Some(Ok((action, _))) if action == "decline" => {
                            said("operator declined", true)
                        }
                        Some(Ok(_)) => said("operator did not approve", true),
                    })
                }
                _ => Err(rpc_error(INTERNAL_ERROR, "Internal server error")),
            }
        }
        fn has_resources(&self) -> bool {
            true
        }
        fn list_resources(&self, _: &Ctx) -> Result<Json, RpcError> {
            Ok(
                obj! { "resources" => arr![obj! { "uri" => "mios://a", "name" => "a", "size" => 3, "zz" => 1 }] },
            )
        }
        fn read_resource(&self, _: &Ctx, uri: &str) -> Result<Json, RpcError> {
            if uri == "none" {
                return Err(rpc_error(-32602, "unknown resource"));
            }
            Ok(
                obj! { "contents" => arr![obj! { "uri" => uri, "text" => "t", "mimeType" => "text/plain" }] },
            )
        }
    }

    /// A client over a socket pair, as the reader and writer threads see it.
    struct Client {
        to: UnixStream,
        from: BufReader<UnixStream>,
        server: Arc<Stdio>,
    }
    fn client(tools: &'static str) -> Client {
        let (to, input) = UnixStream::pair().unwrap();
        let (output, from) = UnixStream::pair().unwrap();
        from.set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        let server = Stdio::new(Arc::new(Sample(tools)), output).unwrap();
        let reader = server.clone();
        std::thread::spawn(move || {
            reader.read(BufReader::new(input));
            reader.close();
        });
        Client {
            to,
            from: BufReader::new(from),
            server,
        }
    }
    impl Client {
        fn say(&mut self, line: &str) {
            self.to.write_all(format!("{line}\n").as_bytes()).unwrap();
        }
        fn hear(&mut self) -> String {
            let mut line = String::new();
            self.from.read_line(&mut line).unwrap();
            strict_json(&line).unwrap().dumps(true, false)
        }
        #[track_caller]
        fn ask(&mut self, line: &str, expected: &str) {
            self.say(line);
            assert_eq!(
                self.hear(),
                strict_json(expected).unwrap().dumps(true, false),
                "{line}"
            );
        }
        /// A request by method, with its result or error.
        #[track_caller]
        fn call(&mut self, method: &str, params: &str, expected: &str) {
            let line =
                format!(r#"{{"jsonrpc":"2.0","id":5,"method":"{method}","params":{params}}}"#);
            self.ask(&line, &format!(r#"{{"jsonrpc":"2.0","id":5,{expected}}}"#));
        }
        #[track_caller]
        fn calls(&mut self, rows: &[(&str, &str, &str)]) {
            for (method, params, expected) in rows {
                self.call(method, params, expected);
            }
        }
    }
    const HELLO: &str = r#"{"protocolVersion":"2025-06-18","capabilities":{"elicitation":{}},"clientInfo":{"name":"c","version":"1"}}"#;
    const WELCOME: &str = r#""result":{"capabilities":{"resources":{"listChanged":false,"subscribe":false},"tools":{"listChanged":false}},"protocolVersion":"2025-06-18","serverInfo":{"name":"mios-mcp-server","version":"0.1.0"}}"#;
    const BAD_PARAMS: &str =
        r#""error":{"code":-32602,"data":"","message":"Invalid request parameters"}"#;
    fn missing(method: &str) -> String {
        format!(r#""error":{{"code":-32601,"data":"{method}","message":"Method not found"}}"#)
    }

    #[test]
    fn requests_are_answered_like_the_python_server() {
        let mut c = client(TOOLS);
        c.calls(&[
            ("tools/list", "{}", r#""error":{"code":-32602,"data":"","message":"Received request before initialization was complete"}"#),
            ("ping", "null", r#""result":{}"#),
            ("initialize", r#"{"protocolVersion":"x"}"#, BAD_PARAMS),
            ("initialize", HELLO, WELCOME),
            ("tools/list", r#"{"cursor":"z"}"#, r#""result":{"tools":[{"annotations":{"readOnlyHint":true},"description":"é","execution":{"taskSupport":"optional"},"inputSchema":{"properties":{"x":{"type":"string"}},"required":["x"],"type":"object"},"name":"echo"},{"icons":[{"src":"s"}],"inputSchema":{"type":"object"},"name":"gate","outputSchema":{"properties":{"a":{"default":null}},"type":"object"}}]}"#),
            ("tools/list", r#"{"cursor":3}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"echo","arguments":[1]}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"echo","arguments":null}"#, r#""result":{"content":[{"text":"{}","type":"text"}],"isError":false,"structuredContent":{}}"#),
            ("tools/call", r#"{"name":"err"}"#, r#""error":{"code":-32050,"data":{"k":1},"message":"custom"}"#),
            ("tools/call", r#"{"name":"boom"}"#, r#""error":{"code":-32603,"message":"Internal server error"}"#),
            ("tools/call", r#"{"name":"blocks","arguments":{"c":[{"type":"text","text":"a","z":1},{"data":"d","mimeType":"m"},{"type":"resource","resource":{"uri":"u","blob":"t"}}],"sc":{"a":null}}}"#, r#""result":{"_meta":{"m":1},"content":[{"text":"a","type":"text"},{"data":"d","mimeType":"m","type":"image"},{"resource":{"blob":"t","uri":"u"},"type":"resource"}],"isError":false,"structuredContent":{"a":null}}"#),
            ("tools/call", r#"{"name":"blocks","arguments":{"c":[{"type":"zz"}]}}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"blocks","arguments":{"c":[],"sc":[1]}}"#, r#""error":{"code":-32603,"message":"Handler returned an invalid result"}"#),
            ("resources/list", "{}", r#""result":{"resources":[{"name":"a","size":3,"uri":"mios://a"}]}"#),
            ("resources/read", r#"{"uri":"none"}"#, r#""error":{"code":-32602,"message":"unknown resource"}"#),
            ("prompts/get", "{}", BAD_PARAMS),
            ("prompts/get", r#"{"name":"x"}"#, &missing("prompts/get")),
            ("server/discover", "{}", &missing("server/discover")),
            ("foo/bar", "{}", &missing("foo/bar")),
            ("tools/list", r#"{"_meta":{"progressToken":null}}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"echo","task":{"ttl":1.5}}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"echo","inputResponses":{"a":1}}"#, BAD_PARAMS),
            ("prompts/get", r#"{"name":"x","arguments":{"a":1}}"#, BAD_PARAMS),
            ("completion/complete", r#"{"ref":{},"argument":{}}"#, BAD_PARAMS),
            ("tools/call", r#"{"name":"blocks","arguments":{"c":[{"type":"text","text":"a","annotations":{"audience":["x"]}}]}}"#, BAD_PARAMS),
            ("ping", r#"{"_meta":{"progressToken":1.0}}"#, r#""result":{}"#),
            ("tools/call", r#"{"name":"blocks","task":{"ttl":"1"},"arguments":{"c":[{"type":"text","text":"a","annotations":{"priority":1,"audience":["user"]}}],"sc":{"a":NaN,"b":[-1e999],"c":"NaN"}}}"#, r#""result":{"_meta":{"m":1},"content":[{"annotations":{"audience":["user"],"priority":1.0},"text":"a","type":"text"}],"isError":false,"structuredContent":{"a":null,"b":[null],"c":"NaN"}}"#),
            ("tools/list", r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}"#, r#""error":{"code":-32600,"message":"this connection serves the handshake protocol era; requests carrying the 2026-07-28 envelope are not accepted on it"}"#),
            // An unknown version gets the newest of its era.
            ("initialize", &HELLO.replace("2025-06-18", "2099-01-01"), &WELCOME.replace("2025-06-18", "2025-11-25")),
        ]);
        // Text that only looks like a number stays text, and a carriage return ends a line.
        c.ask("{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\r{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"ping\"}", r#"{"jsonrpc":"2.0","id":1,"result":{}}"#);
        assert_eq!(c.hear(), r#"{"id": 2, "jsonrpc": "2.0", "result": {}}"#);

        // A first request with an envelope opens the modern era.
        let meta = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"elicitation":{}}}"#;
        let alone = format!("{{{meta}}}");
        let server = r#""_meta":{"io.modelcontextprotocol/serverInfo":{"name":"mios-mcp-server","version":"0.1.0"}},"resultType":"complete""#;
        let cached = format!(r#"{server},"cacheScope":"private","ttlMs":0"#);
        let declare = |given: &str| alone.replace(r#"{"elicitation":{}}"#, given);
        let free = declare(r#"{"roots":{"listChanged":"q"},"tasks":3}"#);
        client(TOOLS).calls(&[
            ("server/discover", &alone, &format!(r#""result":{{{cached},"capabilities":{{"resources":{{"listChanged":false,"subscribe":false}},"tools":{{"listChanged":false}}}},"supportedVersions":["2026-07-28"]}}"#)),
            ("tools/list", &alone, &format!(r#""result":{{{cached},"tools":[{{"annotations":{{"readOnlyHint":true}},"description":"é","inputSchema":{{"properties":{{"x":{{"type":"string"}}}},"required":["x"],"type":"object"}},"name":"echo"}},{{"icons":[{{"src":"s"}}],"inputSchema":{{"type":"object"}},"name":"gate","outputSchema":{{"properties":{{"a":{{"default":null}}}},"type":"object"}}}}]}}"#)),
            ("resources/read", &format!(r#"{{"uri":"u",{meta}}}"#), &format!(r#""result":{{{cached},"contents":[{{"mimeType":"text/plain","text":"t","uri":"u"}}]}}"#)),
            // The capability is declared, but this era lets no server ask.
            ("tools/call", &format!(r#"{{"name":"gate",{meta}}}"#), &format!(r#""result":{{{server},"content":[{{"text":"ran","type":"text"}}],"isError":false}}"#)),
            ("ping", &alone, &missing("ping")),
            ("prompts/list", &alone, &missing("prompts/list")),
            ("tools/list", "{}", r#""error":{"code":-32602,"message":"params._meta must be an object carrying the required 'io.modelcontextprotocol/protocolVersion' and 'io.modelcontextprotocol/clientCapabilities' envelope keys"}"#),
            ("tools/list", r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}"#, r#""error":{"code":-32602,"message":"params._meta is missing the required envelope key(s): io.modelcontextprotocol/clientCapabilities"}"#),
            ("tools/list", &alone.replace("2026-07-28", "2027-01-01"), r#""error":{"code":-32022,"data":{"requested":"2027-01-01","supported":["2026-07-28"]},"message":"Unsupported protocol version"}"#),
            ("tools/list", &alone.replace("{}", "3"), BAD_PARAMS),
            // This version's roots are free, and it has no tasks.
            ("prompts/list", &free, &missing("prompts/list")),
            ("prompts/list", &declare(r#"{"sampling":3}"#), BAD_PARAMS),
            ("initialize", HELLO, r#""error":{"code":-32022,"data":{"requested":"2025-06-18","supported":["2026-07-28"]},"message":"connection is serving the 2026-07-28 protocol; the initialize handshake is not accepted"}"#),
        ]);

        // Only a malformed request is answered.
        let mut c = client(TOOLS);
        let deep = format!(
            r#"{{"jsonrpc":"2.0","id":13,"method":"ping","params":{{"a":{}{}}}}}"#,
            "[".repeat(900),
            "]".repeat(900)
        );
        for silent in [
            "garbage",
            "",
            "[]",
            r#"{"jsonrpc":"2.0","method":"ping","params":[]}"#,
            r#"{"jsonrpc":"2.0","id":7,"result":3}"#,
            r#"{"jsonrpc":"2.0","id":null,"method":"notifications/x"}"#,
            r#"{"jsonrpc":"2.0","method":"zz","params":{"a":"\ud800"}}"#,
        ] {
            c.say(silent);
        }
        let invalid = r#"{"code":-32600,"message":"Invalid request"}"#;
        let parse = r#"{"code":-32700,"message":"Parse error"}"#;
        for (line, id, error) in [
            (r#"{"id":1,"method":"ping"}"#, "1", invalid),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
                "null",
                invalid,
            ),
            (
                r#"{"jsonrpc":"2.0","id":4,"method":"ping","params":[1]}"#,
                "4",
                invalid,
            ),
            (
                r#"{"jsonrpc":"2.0","id":9,"method":"ping","params":{"a":"\ud83d\ude00\ud800"}}"#,
                "9",
                parse,
            ),
            (
                r#"{"jsonrpc":"2.0","id":"\ud800","method":"ping"}"#,
                "null",
                parse,
            ),
            (&deep, "13", parse),
        ] {
            let expected = format!(r#"{{"jsonrpc":"2.0","id":{id},"error":{error}}}"#);
            c.ask(line, &expected);
        }

        let mut c = client(r#"[{"name":1}]"#);
        c.say(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#);
        c.call("tools/list", "{}", BAD_PARAMS);

        // An HTTP exchange uses the same answers.
        let sample = Sample(TOOLS);
        let request = |params: &str| {
            let line =
                format!(r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{params}}}"#);
            match decode(&line) {
                Ok(Message::Request(request)) => request,
                _ => unreachable!(),
            }
        };
        let session = Session::new(Era::Stateless, Box::new(|_| {}));
        let answer = session.answer(&sample, &request("{}"), Some(HttpInfo::default()));
        assert!(answer.unwrap().at("result.tools").is_some());
        assert!(session.close().is_empty());
        assert!(session.answer(&sample, &request("{}"), None).is_none());
        // The headers are compared before the version is judged.
        let bad = request(r#"{"_meta":{"io.modelcontextprotocol/protocolVersion":"9","io.modelcontextprotocol/clientCapabilities":3}}"#).params;
        let differs = envelope(&bad, |_| Err(rpc_error(-32020, "header")));
        assert_eq!(differs.unwrap_err().code, -32020);
        assert_eq!(
            envelope(&bad, |_| Ok(())).unwrap_err().code,
            UNSUPPORTED_VERSION
        );
        assert!(!valid_envelope(&bad));
    }

    /// The server as a program of its own: `MIOS_PROTO_CHILD=1 TESTS serve_child --ignored --nocapture`.
    #[test]
    #[ignore = "a child process of a_live_connection_asks_cancels_and_ends"]
    fn serve_child() {
        if std::env::var_os("MIOS_PROTO_CHILD").is_some() {
            serve_stdio(Arc::new(Sample(TOOLS))).unwrap();
            println!("stray");
            let inherited = support::run(&["cat"], None, None).unwrap();
            std::process::exit(if inherited.stdout.is_empty() { 0 } else { 9 });
        }
    }

    #[test]
    fn a_live_connection_asks_cancels_and_ends() {
        let mut c = client(TOOLS);
        c.call("initialize", HELLO, WELCOME);
        let gate = |id: i64| {
            format!(
                r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"gate"}}}}"#
            )
        };
        for (ask, answer, text, bad) in [
            (
                1,
                r#""id":1,"result":{"action":"accept","content":{"approve":true}}"#,
                "ran",
                false,
            ),
            (
                2,
                r#""id":"2","result":{"action":"decline"}"#,
                "operator declined",
                true,
            ),
            (
                3,
                r#""id":3,"error":{"code":-1,"message":"nope"}"#,
                "elicitation failed: nope",
                true,
            ),
            (
                4,
                r#""id":4,"result":{"action":"zz"}"#,
                "elicitation failed: the client sent an invalid ElicitResult",
                true,
            ),
        ] {
            c.ask(&gate(7), &format!(r#"{{"id":{ask},"jsonrpc":"2.0","method":"elicitation/create","params":{{"message":"MiOS tool gate needs operator approval.","mode":"form","requestedSchema":{{"properties":{{"approve":{{"description":"Run gate?","title":"Approve","type":"boolean"}}}},"required":["approve"],"type":"object"}}}}}}"#));
            c.ask(&format!(r#"{{"jsonrpc":"2.0",{answer}}}"#), &format!(r#"{{"id":7,"jsonrpc":"2.0","result":{{"content":[{{"text":"{text}","type":"text"}}],"isError":{bad}}}}}"#));
        }
        c.say(&gate(8));
        c.hear();
        // The cancelled request gets no answer; the question is withdrawn and the connection goes on.
        c.ask(
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":"8"}}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5,"reason":"caller cancelled"}}"#,
        );
        c.call("ping", "{}", r#""result":{}"#);
        c.say(&gate(9));
        c.hear();
        c.to.shutdown(std::net::Shutdown::Both).unwrap();
        assert_eq!(
            c.hear(),
            r#"{"error": {"code": -32000, "message": "Connection closed"}, "id": 9, "jsonrpc": "2.0"}"#
        );
        assert!(lock(&c.server.session.state).running.is_empty());

        // A slow call holds up nobody, and a bad catalog is refused.
        let mut c = client(r#"[{"name":"a","inputSchema":{}}]"#);
        c.call("initialize", HELLO, WELCOME);
        c.say(r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"sleep","arguments":{"s":0.5}}}"#);
        c.call(
            "tools/list",
            "{}",
            r#""error":{"code":-32603,"message":"Handler returned an invalid result"}"#,
        );
        assert!(c.hear().contains("slept"));

        // A client may write much before it reads.
        let mut c = client(TOOLS);
        for _ in 0..20_000 {
            c.say(r#"{"jsonrpc":"2.0","id":5,"method":"ping"}"#);
        }
        for _ in 0..20_000 {
            assert_eq!(c.hear(), r#"{"id": 5, "jsonrpc": "2.0", "result": {}}"#);
        }

        // A cancelled call asks nobody.
        let asked = Arc::new(Mutex::new(0));
        let count = asked.clone();
        let session = Session::new(Era::Handshake, Box::new(move |_| *lock(&count) += 1));
        assert!(session
            .elicit(&AtomicBool::new(true), "m", &obj! {})
            .is_err());
        session.close();
        assert!(session
            .elicit(&AtomicBool::new(false), "m", &obj! {})
            .is_err());
        assert_eq!(*lock(&asked), 0);

        // SIGTERM ends a server whose client holds stdin open.
        use std::process::{Command, Stdio as Pipe};
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "front::proto::tests::serve_child",
                "--exact",
                "--ignored",
                "--nocapture",
            ])
            .env("MIOS_PROTO_CHILD", "1")
            .stdin(Pipe::piped())
            .stdout(Pipe::piped())
            .stderr(Pipe::piped())
            .spawn()
            .unwrap();
        let mut to = child.stdin.take().unwrap();
        let mut from = BufReader::new(child.stdout.take().unwrap());
        let start = std::time::Instant::now();
        to.write_all(format!("{{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{HELLO}}}\n{{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/call\",\"params\":{{\"name\":\"sleep\",\"arguments\":{{\"s\":2}}}}}}\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}}\n").as_bytes()).unwrap();
        let mut line = String::new();
        while !line.contains("\"id\":3") {
            line.clear();
            assert!(from.read_line(&mut line).unwrap() > 0);
        }
        let mut begun = BufReader::new(child.stderr.take().unwrap()).lines();
        assert!(begun.any(|line| line.unwrap().contains("sleep began")));
        let killed = support::run(&["kill", &child.id().to_string()], None, None).unwrap();
        assert_eq!(killed.code, 0);
        let mut rest = String::new();
        from.read_to_string(&mut rest).unwrap();
        assert_eq!(rest, "{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{\"code\":-32000,\"message\":\"Connection closed\"}}\n");
        // The call the signal cut off still finishes its work before the process goes.
        assert_eq!(child.wait().unwrap().code(), Some(0));
        assert!(start.elapsed() > Duration::from_millis(1900));
        drop(to);
    }
}
