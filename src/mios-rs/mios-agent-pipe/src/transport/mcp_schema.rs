// AI-hint: Turns MCP tools into strict OpenAI function tools, checks MCP call arguments, and maps a caller's own namespace and custom tools to flat functions and back.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_schema.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use crate::{
    app::{App, Part},
    http,
    kernel::config::toml_section,
    py,
};
use futures_util::{Stream, StreamExt};
use llguidance::{
    api::TopLevelGrammar,
    toktrie::{ApproximateTokEnv, InferenceCapabilities, TokEnv, TokRxInfo, TokTrie},
    Matcher, ParserFactory,
};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    pin::Pin,
    sync::{Arc, Mutex, PoisonError},
};

/// A strict OpenAI parameter schema: an object at the root, every property required, and the
/// ones that were optional nullable instead.
fn make_schema_strict(schema: &Value) -> Value {
    let Some(source) = schema.as_object().filter(|rows| !rows.is_empty()) else {
        return json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false});
    };
    let mut strict = source.clone();
    let kind = &schema["type"];
    let is = |name: &str| match kind {
        Value::Array(kinds) => kinds.iter().any(|k| k == name),
        kind => kind == name,
    };
    if is("object") || source.contains_key("properties") || kind.is_null() {
        if !is("object") {
            strict.insert("type".into(), "object".into());
        }
        let declared = schema["required"].as_array().cloned().unwrap_or_default();
        let mut required = declared.clone();
        let mut properties = schema["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        for (name, property) in &mut properties {
            let optional = !declared.iter().any(|k| k == name);
            if optional {
                required.push(name.as_str().into());
            }
            if !property.is_object() {
                *property = json!({"type": ["string", "null"]});
                continue;
            }
            *property = make_schema_strict(property);
            if optional {
                make_nullable(property);
            }
        }
        strict.insert("properties".into(), properties.into());
        strict.insert("required".into(), required.into());
        strict.insert("additionalProperties".into(), false.into());
    }
    if is("array") && schema["items"].is_object() {
        strict.insert("items".into(), make_schema_strict(&schema["items"]));
    }
    strict.into()
}

fn make_nullable(property: &mut Value) {
    match &mut property["type"] {
        Value::String(kind) if kind == "null" => {}
        Value::Array(kinds) => {
            if !kinds.iter().any(|k| k == "null") {
                kinds.push("null".into());
            }
        }
        Value::String(kind) => property["type"] = json!([kind, "null"]),
        _ => property["type"] = json!(["object", "null"]),
    }
    // A null type alone cannot admit null when enum is present.
    if let Some(allowed) = property.get_mut("enum").and_then(Value::as_array_mut) {
        if !allowed.contains(&Value::Null) {
            allowed.push(Value::Null);
        }
    }
}

const DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";
const PLAIN_TYPES: [&str; 6] = ["array", "boolean", "integer", "number", "object", "string"];

/// References outside the schema are never fetched.
struct NoRetrieval;
impl jsonschema::Retrieve for NoRetrieval {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err("remote schemas are not resolved".into())
    }
}

/// The arguments to send, checked against the tool's own `inputSchema` (null when it has none, which is an error).
/// `from_model` drops top-level nulls that only the strict projection asked for.
/// Err is `McpWireContractError`; its text never quotes the schema or the arguments.
pub fn canonical_mcp_arguments(
    schema: &Value,
    arguments: &Value,
    from_model: bool,
) -> Result<Value, String> {
    let (Some(rows), Some(given)) = (schema.as_object(), arguments.as_object()) else {
        return Err("MCP input schema and arguments must be objects".into());
    };
    if rows
        .get("$schema")
        .is_some_and(|dialect| dialect != DIALECT)
    {
        return Err("Unsupported MCP input schema dialect".into());
    }
    let mut wire = given.clone();
    if from_model {
        let required = schema["required"].as_array();
        wire.retain(|key, value| {
            let plain = |kind: &Value| kind.as_str().is_some_and(|k| PLAIN_TYPES.contains(&k));
            let null_is_absence = match &schema["properties"][key.as_str()]["type"] {
                Value::Array(kinds) => !kinds.is_empty() && kinds.iter().all(plain),
                kind => plain(kind),
            };
            !(value.is_null()
                && null_is_absence
                && !required.is_some_and(|names| names.iter().any(|name| name == key)))
        });
    }
    let wire = Value::Object(wire);
    match satisfies(schema, &wire) {
        Some(true) => Ok(wire),
        Some(false) => Err("MCP arguments violate the admitted input schema".into()),
        None => Err("MCP input contract could not be validated".into()),
    }
}

/// Whether `value` fits `schema`; None when that cannot be decided. The schema comes from a
/// remote server and the validator recurses along its references, so endless ones are refused
/// first and the rest run on a stack sized for the longest path they allow.
#[allow(clippy::result_large_err)] // The error type is the crate's.
fn satisfies(schema: &Value, value: &Value) -> Option<bool> {
    let mut references = References::default();
    references.collect(schema, 1);
    if references.endless(schema) {
        return None;
    }
    let passes = if references.unevaluated {
        references.levels
    } else {
        0
    };
    let stack = (references.levels + NESTING)
        .saturating_mul(depth(value).max(passes) + 2)
        .saturating_mul(LEVEL_STACK)
        .saturating_add(LEAST_STACK);
    if stack > MOST_STACK {
        return None;
    }
    on_stack(stack, || {
        let validator = jsonschema::options()
            .with_draft(jsonschema::Draft::Draft202012)
            .should_validate_formats(false)
            .with_retriever(NoRetrieval)
            .with_keyword("pattern", |_, pattern, _| {
                // Unlike the crate's own engine, \d and \w also match non-ASCII text.
                let source = pattern.as_str().unwrap_or_default().replace(r"\Z", r"\z");
                let regex =
                    fancy_regex::Regex::new(&source).map_err(|_| unusable("invalid pattern"))?;
                Ok(Rule::new(move |value| {
                    value
                        .as_str()
                        .is_none_or(|text| regex.is_match(text).unwrap_or(false))
                }))
            })
            .with_keyword("multipleOf", |_, divisor, _| {
                let divisor = divisor.clone();
                Ok(Rule::new(move |value| is_multiple(value, &divisor)))
            })
            // Not a keyword of this dialect.
            .with_keyword("dependencies", |_, _, _| Ok(Rule::new(|_| true)))
            .build(schema)
            .ok()?;
        Some(validator.is_valid(value))
    })
}

/// Runs `work` on a thread of its own with that much stack; None also when it panics.
fn on_stack<T: Send>(stack: usize, work: impl FnOnce() -> Option<T> + Send) -> Option<T> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(scope, work)
            .ok()?
            .join()
            .ok()?
    })
}

/// JSON text cannot nest deeper than this.
const NESTING: usize = 128;
/// Stack the validator needs for one level of schema nesting.
const LEVEL_STACK: usize = 8 << 10;
const LEAST_STACK: usize = 16 << 20;
const MOST_STACK: usize = 1 << 30;

fn depth(value: &Value) -> usize {
    1 + match value {
        Value::Array(items) => items.iter().map(depth).max().unwrap_or(0),
        Value::Object(fields) => fields.values().map(depth).max().unwrap_or(0),
        _ => 0,
    }
}

fn is_multiple(value: &Value, divisor: &Value) -> bool {
    let whole = |n: &Value| {
        n.as_i64()
            .map(i128::from)
            .or_else(|| n.as_u64().map(i128::from))
    };
    if let (Some(value), Some(divisor)) = (whole(value), whole(divisor)) {
        return divisor != 0 && value % divisor == 0;
    }
    match (value.as_f64(), divisor.as_f64()) {
        (Some(value), Some(divisor)) => {
            let quotient = value / divisor;
            if divisor.fract() == 0.0 || quotient.is_infinite() {
                value % divisor == 0.0
            } else {
                quotient.fract() == 0.0
            }
        }
        _ => true,
    }
}

struct Rule<F>(F);

impl<F: Fn(&Value) -> bool + Send + Sync + 'static> Rule<F> {
    #[allow(clippy::new_ret_no_self)]
    fn new(holds: F) -> Box<dyn jsonschema::Keyword> {
        Box::new(Rule(holds))
    }
}

impl<F: Fn(&Value) -> bool + Send + Sync> jsonschema::Keyword for Rule<F> {
    fn validate<'i>(
        &self,
        value: &'i Value,
        _: &jsonschema::paths::LazyLocation,
    ) -> Result<(), jsonschema::ValidationError<'i>> {
        if (self.0)(value) {
            Ok(())
        } else {
            Err(unusable("keyword not satisfied"))
        }
    }
    fn is_valid(&self, value: &Value) -> bool {
        (self.0)(value)
    }
}

fn unusable(why: &str) -> jsonschema::ValidationError<'static> {
    let nowhere = jsonschema::paths::Location::new();
    jsonschema::ValidationError::custom(nowhere.clone(), nowhere, &Value::Null, why)
}

/// Where a schema's references can lead. A reference that several places could answer is taken to
/// lead to all of them.
#[derive(Default)]
struct References<'a> {
    from: Vec<&'a Value>,
    resources: Vec<&'a Value>,
    anchors: HashMap<&'a str, Vec<&'a Value>>,
    /// The nesting depths of all references added up.
    levels: usize,
    unevaluated: bool,
}

const REFERENCES: [&str; 3] = ["$ref", "$dynamicRef", "$recursiveRef"];

impl<'a> References<'a> {
    fn collect(&mut self, node: &'a Value, depth: usize) {
        match node {
            Value::Array(items) => items.iter().for_each(|item| self.collect(item, depth + 1)),
            Value::Object(fields) => {
                if REFERENCES.iter().any(|key| node[*key].is_string()) {
                    self.from.push(node);
                    self.levels += depth;
                }
                for key in ["$id", "id"] {
                    if let Some(id) = node[key].as_str() {
                        self.resources.push(node);
                        if let Some(name) = id.strip_prefix('#') {
                            self.anchors.entry(name).or_default().push(node);
                        }
                    }
                }
                for key in ["$anchor", "$dynamicAnchor"] {
                    if let Some(name) = node[key].as_str() {
                        self.anchors.entry(name).or_default().push(node);
                    }
                }
                for (key, child) in fields {
                    self.unevaluated |= key.starts_with("unevaluated");
                    self.collect(child, depth + 1);
                }
            }
            _ => {}
        }
    }

    /// The schemas that `node` applies to the same value it is itself applied to.
    fn applied(&self, root: &'a Value, node: &'a Value) -> Vec<&'a Value> {
        let mut applied = Vec::new();
        for (key, child) in node.as_object().into_iter().flatten() {
            match (key.as_str(), child) {
                ("not" | "if" | "then" | "else", child) => applied.push(child),
                ("allOf" | "anyOf" | "oneOf", Value::Array(branches)) => applied.extend(branches),
                ("dependentSchemas" | "dependencies", Value::Object(branches)) => {
                    applied.extend(branches.values())
                }
                (key, Value::String(target)) if REFERENCES.contains(&key) => {
                    let fragment = target.rsplit_once('#').map_or("", |(_, fragment)| fragment);
                    let resources = std::iter::once(root).chain(self.resources.iter().copied());
                    if fragment.is_empty() || fragment.starts_with('/') {
                        applied
                            .extend(resources.filter_map(|resource| pointed(resource, fragment)));
                    } else if let Some(named) = self.anchors.get(fragment) {
                        applied.extend(named);
                    }
                }
                _ => {}
            }
        }
        applied
    }

    /// Whether references can lead back to where they started without going into the value.
    fn endless(&self, root: &'a Value) -> bool {
        // true while the schema is on the current path
        let mut seen: HashMap<*const Value, bool> = HashMap::new();
        for start in &self.from {
            if seen.contains_key(&std::ptr::from_ref(*start)) {
                continue;
            }
            seen.insert(*start, true);
            let mut path = vec![(*start, self.applied(root, start))];
            while let Some((node, left)) = path.last_mut() {
                let Some(next) = left.pop() else {
                    seen.insert(*node, false);
                    path.pop();
                    continue;
                };
                match seen.get(&std::ptr::from_ref(next)) {
                    Some(true) => return true,
                    Some(false) => {}
                    None => {
                        seen.insert(next, true);
                        path.push((next, self.applied(root, next)));
                    }
                }
            }
        }
        false
    }
}

/// A percent-encoded JSON pointer.
fn pointed<'a>(root: &'a Value, fragment: &str) -> Option<&'a Value> {
    let mut decoded = Vec::with_capacity(fragment.len());
    let mut rest = fragment.as_bytes();
    while let Some((byte, more)) = rest.split_first() {
        let escaped = (*byte == b'%')
            .then(|| std::str::from_utf8(more.get(..2)?).ok())
            .flatten()
            .filter(|hex| hex.bytes().all(|digit| digit.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        decoded.push(escaped.unwrap_or(*byte));
        rest = if escaped.is_some() { &more[2..] } else { more };
    }
    let pointer = String::from_utf8(decoded).ok()?;
    pointer.split('/').skip(1).try_fold(root, |node, step| {
        match node {
            // Leading zeros and signs count, as they do for the validator.
            Value::Array(items) => items.get(step.parse::<usize>().ok()?),
            _ => node.get(step.replace("~1", "/").replace("~0", "~")),
        }
    })
}

/// A strict OpenAI function tool from an MCP tool's `name`, `description` and `inputSchema`.
/// An empty `server_id` means none.
pub fn convert_mcp_to_openai_schema(mcp_tool: &Value, server_id: &str) -> Value {
    let raw = py::str_or_empty(&mcp_tool["name"]);
    let raw = raw.trim();
    let name = if server_id.is_empty() || raw.starts_with("mcp.") {
        raw.to_string()
    } else {
        format!("mcp.{server_id}.{raw}")
    };
    let description = Some(&mcp_tool["description"])
        .filter(|text| py::truthy(text))
        .cloned()
        .unwrap_or_else(|| format!("MCP tool {name}").into());
    let mut tool = json!({"type": "function", "function": {
        "name": name,
        "description": description,
        "strict": true,
        "parameters": make_schema_strict(&mcp_tool["inputSchema"]),
    }});
    if !server_id.is_empty() {
        tool["x-mios-mcp-server"] = server_id.into();
    } else if py::truthy(&mcp_tool["server_id"]) {
        tool["x-mios-mcp-server"] = mcp_tool["server_id"].clone();
    }
    tool
}

/// The OpenAI tool for a registry entry; uses its `_mios_openai_projection` (`[key, JSON text]`) when that is for `key`.
pub fn mcp_tool_to_openai_tool(key: &str, info: &Value) -> Value {
    let cached = &info["_mios_openai_projection"];
    if cached[0] == key {
        if let Some(tool) = cached[1]
            .as_str()
            .and_then(|t| serde_json::from_str(t).ok())
        {
            return tool;
        }
    }
    convert_mcp_to_openai_schema(
        &json!({"name": key, "description": info["description"], "inputSchema": info["inputSchema"]}),
        &py::str_or_empty(&info["server_id"]),
    )
}

/// A caller-owned tool cannot be represented without changing its contract.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientToolSchemaError {
    pub message: String,
    /// The request field at fault, "tools" unless a more exact one is known.
    pub param: String,
}

impl fmt::Display for ClientToolSchemaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for ClientToolSchemaError {}

fn refuse<T>(message: impl Into<String>) -> Result<T, ClientToolSchemaError> {
    Err(ClientToolSchemaError {
        message: message.into(),
        param: "tools".into(),
    })
}

/// The engine's reply does not fit the tools the caller declared.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientToolResponseError(pub String);

impl fmt::Display for ClientToolResponseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ClientToolResponseError {}

/// Why a restored stream broke off.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientToolStreamError {
    Response(ClientToolResponseError),
    /// The connection failed or the engine sent something that is not JSON.
    Upstream(String),
}

impl From<ClientToolResponseError> for ClientToolStreamError {
    fn from(why: ClientToolResponseError) -> Self {
        Self::Response(why)
    }
}

fn bad_reply<T, E: From<ClientToolResponseError>>(why: &str) -> Result<T, E> {
    Err(ClientToolResponseError(why.into()).into())
}

type Lines = Pin<Box<dyn Stream<Item = Result<String, http::Error>> + Send>>;

/// SSE frames, each ending in a blank line. Nothing follows an Err.
pub type ClientToolStream =
    Pin<Box<dyn Stream<Item = Result<String, ClientToolStreamError>> + Send>>;

/// Fingerprints of the last catalogs logged, so each is logged once.
#[derive(Default)]
struct LoggedInventories(Mutex<VecDeque<String>>);

impl Part for LoggedInventories {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

const LOGGED_INVENTORIES: usize = 16;
const LOGGED_TOOLS: usize = 256;

impl LoggedInventories {
    /// The log record for a catalog not seen lately: tool identities only, never request data.
    fn record(&self, tools: &[Declared], choice: &Value) -> Option<String> {
        let aliases: Vec<&str> = tools.iter().map(|tool| tool.alias.as_str()).collect();
        let mut offered = aliases.clone();
        offered.sort_unstable();
        let signature = sha256_hex(&py::dumps(&json!([aliases, offered, choice])));
        {
            let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if seen.contains(&signature) {
                return None;
            }
            if seen.len() == LOGGED_INVENTORIES {
                seen.pop_front();
            }
            seen.push_back(signature.clone());
        }
        let rows: Vec<Value> = tools
            .iter()
            .take(LOGGED_TOOLS)
            .map(|tool| {
                let space = tool.namespace.as_deref();
                json!({
                    "namespace": space.map(|s| py::head(s, 128)),
                    "namespace_truncated": space.is_some_and(|s| py::len(s) > 128),
                    "name": tool.name, "engine_alias": tool.alias, "engine_offered": true,
                })
            })
            .collect();
        let truncated = tools.len() > rows.len();
        Some(
            py::json(&json!({
                "fingerprint": signature, "declared_count": tools.len(),
                "engine_offered_count": offered.len(), "tool_choice": choice,
                "identity_map": rows, "truncated": truncated,
            }))
            .compact(false, true),
        )
    }
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text))
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Function,
    Custom,
}

impl Kind {
    fn of(tag: &Value) -> Option<Kind> {
        match tag.as_str()? {
            "function" => Some(Kind::Function),
            "custom" => Some(Kind::Custom),
            _ => None,
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Kind::Function => "function",
            Kind::Custom => "custom",
        }
    }
}

/// One tool the caller declared and the name the engine knows it by.
struct Declared {
    alias: String,
    namespace: Option<String>,
    name: String,
    kind: Kind,
    /// What a custom tool's input must match; None when any text will do.
    grammar: Option<Grammar>,
}

impl Declared {
    fn accepts(&self, input: &str) -> bool {
        self.grammar
            .as_ref()
            .is_none_or(|grammar| grammar.accepts(input))
    }
}

#[derive(Default)]
struct Catalog {
    tools: Vec<Declared>,
    by_alias: HashMap<String, usize>,
    by_identity: HashMap<(Option<String>, String), usize>,
}

/// One request's tools under flat engine names, and the way back to the caller's names.
pub struct ClientToolProjection {
    /// The request to send to the engine: a copy with tools, tool_choice and history renamed.
    pub body: Value,
    catalog: Catalog,
}

impl ClientToolProjection {
    /// May be slow for a large request, so call it in `spawn_blocking`.
    pub fn new(app: &Arc<App>, body: &Value) -> Result<Self, ClientToolSchemaError> {
        let mut limits = GrammarLimits::of(app);
        let mut catalog = Catalog::default();
        let mut groups = HashSet::new();
        let mut flat = Vec::new();
        let Some(tools) = body["tools"].as_array().filter(|t| !t.is_empty()) else {
            return refuse("tools must be a non-empty array");
        };
        for (index, tool) in tools.iter().enumerate() {
            if !tool.is_object() {
                return refuse("each tool must be an object");
            }
            if tool["type"] != "namespace" {
                flat.push(
                    catalog.declare(tool, None, &mut limits, || format!("tools[{index}].type"))?,
                );
                continue;
            }
            let Some(namespace) = tool["name"].as_str().filter(|name| {
                !name.trim().is_empty() && !name.chars().any(|c| c < ' ') && groups.insert(*name)
            }) else {
                return refuse("namespace names must be unique non-empty strings");
            };
            let Some(children) = tool["tools"].as_array().filter(|t| !t.is_empty()) else {
                return refuse("a namespace must contain function or custom tools");
            };
            let context = Some(&tool["description"])
                .filter(|text| py::truthy(text))
                .map_or_else(|| namespace.to_string(), py::str);
            for (at, child) in children.iter().enumerate() {
                flat.push(catalog.declare(
                    child,
                    Some((namespace, &context)),
                    &mut limits,
                    || format!("tools[{index}].tools[{at}].type"),
                )?);
            }
        }
        let mut body = body.clone();
        body["tools"] = flat.into();
        if let Some(choice) = body.get_mut("tool_choice") {
            *choice = catalog.choice(choice)?;
        }
        match body.get_mut("messages") {
            Some(Value::Array(messages)) => {
                for message in messages {
                    catalog.rename_history(message)?;
                }
            }
            Some(other) if py::truthy(other) => return refuse("messages must contain objects"),
            _ => {}
        }
        let auto = "auto".into();
        let choice = body.get("tool_choice").unwrap_or(&auto);
        if let Some(record) = app
            .part::<LoggedInventories>()
            .record(&catalog.tools, choice)
        {
            crate::info!("Client tool projection inventory: {record}");
        }
        Ok(Self { body, catalog })
    }

    /// A whole chat completion with the caller's tool names. May be slow when a custom tool
    /// declares a grammar, so call it in `spawn_blocking`.
    pub fn restore_completion(&self, response: &Value) -> Result<Value, ClientToolResponseError> {
        let mut result = response.clone();
        let Some(choices) = result
            .get_mut("choices")
            .and_then(Value::as_array_mut)
            .filter(|c| !c.is_empty())
        else {
            return bad_reply("engine returned no completion");
        };
        for choice in choices {
            let message = &choice["message"];
            let text = message["content"].as_str().unwrap_or_default();
            if !message.is_object() || !py::truthy(&message["tool_calls"]) && is_blank(text) {
                return bad_reply("engine returned no assistant output");
            }
            let Some(calls) = message.get("tool_calls") else {
                continue;
            };
            let Some(calls) = calls.as_array() else {
                return bad_reply("engine returned malformed tool calls");
            };
            let calls = calls
                .iter()
                .map(|call| self.catalog.restore_call(call))
                .collect::<Result<Vec<_>, _>>()?;
            if calls.iter().any(|call| call["type"] == "custom")
                && choice["finish_reason"] != "tool_calls"
            {
                return bad_reply("engine did not acknowledge completion of its custom tool call");
            }
            choice["message"]["tool_calls"] = calls.into();
        }
        Ok(result)
    }

    /// The engine's SSE `lines` (`http::Response::lines`) with the caller's tool names and `model`.
    /// Dropping the stream closes the connection.
    pub fn restore_sse(self, lines: Lines, model: String) -> ClientToolStream {
        let events = Events {
            calls: StreamedCalls {
                catalog: self.catalog,
                ..Default::default()
            },
            lines: Some(lines),
            model,
            data: Vec::new(),
            done: false,
        };
        Box::pin(futures_util::stream::unfold(
            Some(events),
            |events| async move {
                let mut events = events?;
                match events.next().await {
                    Ok(frame) => Some((Ok(frame?), Some(events))),
                    Err(why) => Some((Err(why), None)),
                }
            },
        ))
    }
}

impl Catalog {
    /// Records one function or custom tool and returns the engine's version of it.
    /// `space` is its namespace's name and description; `at` names the field holding its type.
    fn declare(
        &mut self,
        tool: &Value,
        space: Option<(&str, &str)>,
        limits: &mut GrammarLimits,
        at: impl FnOnce() -> String,
    ) -> Result<Value, ClientToolSchemaError> {
        let Some(kind) = Kind::of(&tool["type"]) else {
            // Only a bounded protocol tag and a location are reported, never the definition.
            let label = tool["type"]
                .as_str()
                .filter(|tag| {
                    tag.len() <= 64
                        && tag.starts_with(|c: char| c.is_ascii_lowercase())
                        && tag
                            .bytes()
                            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
                })
                .unwrap_or("<invalid>");
            return Err(ClientToolSchemaError {
                message: format!(
                    "unsupported caller tool type '{label}'; this engine accepts function/custom tools"
                ),
                param: at(),
            });
        };
        let definition = tool.get(kind.tag()).unwrap_or(tool);
        let Some(fields) = definition.as_object() else {
            return refuse("tool definition must be an object");
        };
        let described = match &definition["description"] {
            Value::Null => None,
            Value::String(text) => Some(text.as_str()).filter(|t| !t.is_empty()),
            _ => return refuse("tool description must be a string"),
        };
        let Some(name) = definition["name"].as_str().filter(|name| {
            (1..=128).contains(&name.len())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        }) else {
            return refuse("tool names must be valid OpenAI identifiers");
        };
        let namespace = space.map(|(namespace, _)| namespace);
        let identity = (namespace.map(str::to_string), name.to_string());
        if self.by_identity.contains_key(&identity) {
            return refuse("duplicate tool in the same namespace");
        }
        let callers = &definition["allowed_callers"];
        if py::truthy(&definition["defer_loading"])
            || py::truthy(&definition["async"])
            || !(callers.is_null() || *callers == json!(["direct"]))
        {
            return refuse(
                "this engine cannot preserve deferred, asynchronous or programmatic tools",
            );
        }
        let alias = engine_alias(namespace, name);
        if self.by_alias.contains_key(&alias) {
            return refuse("tool projection identity collision");
        }
        let mut description = described.unwrap_or(name).to_string();
        let mut projected: Map<String, Value>;
        let mut grammar = None;
        if kind == Kind::Custom {
            let format = &definition["format"];
            grammar = custom_grammar(format, limits)?;
            if py::truthy(format) {
                description += "\nThe input must satisfy this custom format: ";
                description += &py::dumps_utf8(format);
            }
            projected = ["name", "description", "strict", "parameters"]
                .map(|key| (key.to_string(), Value::Null))
                .into_iter()
                .collect();
            projected.insert("strict".into(), true.into());
            projected.insert(
                "parameters".into(),
                json!({"type": "object", "properties": {"input": {"type": "string"}},
                    "required": ["input"], "additionalProperties": false}),
            );
        } else {
            let parameters = fields
                .get("parameters")
                .cloned()
                .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
            validate_schema(&parameters, true)?;
            projected = fields
                .iter()
                .filter(|(key, _)| matches!(key.as_str(), "description" | "parameters" | "strict"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            projected.insert("name".into(), Value::Null);
            projected.insert("parameters".into(), parameters);
        }
        if let Some((namespace, context)) = space {
            description = format!("{namespace}: {context}\n{description}");
        }
        let label = py::dumps_utf8(&json!({"namespace": namespace, "name": name}));
        projected.insert("name".into(), alias.as_str().into());
        projected.insert(
            "description".into(),
            format!("Caller tool {label}\n{description}").into(),
        );
        self.by_alias.insert(alias.clone(), self.tools.len());
        self.by_identity.insert(identity, self.tools.len());
        self.tools.push(Declared {
            alias,
            namespace: namespace.map(str::to_string),
            name: name.to_string(),
            kind,
            grammar,
        });
        Ok(json!({"type": "function", "function": projected}))
    }

    /// The tool a caller means by `name`, in `namespace` when it gives one (null counts as none).
    fn find(&self, name: &Value, namespace: &Value) -> Result<&Declared, ClientToolSchemaError> {
        let Some(name) = name.as_str().filter(|name| !name.is_empty()) else {
            return refuse("tool name is required");
        };
        let exact = |space: Option<&str>| {
            self.by_identity
                .get(&(space.map(str::to_string), name.to_string()))
                .map(|at| &self.tools[*at])
        };
        if !namespace.is_null() {
            return match namespace.as_str().and_then(|space| exact(Some(space))) {
                Some(tool) => Ok(tool),
                None => refuse("unknown namespace or tool"),
            };
        }
        if let Some(tool) = exact(None) {
            return Ok(tool);
        }
        let mut qualified = self.tools.iter().filter(|tool| {
            tool.namespace.as_ref().is_some_and(|space| {
                name.strip_prefix(space.as_str())
                    .and_then(|rest| rest.strip_prefix('.'))
                    == Some(tool.name.as_str())
            })
        });
        match (qualified.next(), qualified.next()) {
            (Some(tool), None) => Ok(tool),
            _ => refuse("tool must identify its declared namespace"),
        }
    }

    fn choice(&self, choice: &Value) -> Result<Value, ClientToolSchemaError> {
        if matches!(choice.as_str(), Some("none" | "auto" | "required")) {
            return Ok(choice.clone());
        }
        if !choice.is_object() {
            return refuse("unsupported tool_choice");
        }
        if choice["type"] == "allowed_tools" {
            let allowed = choice.get("allowed_tools").unwrap_or(choice);
            let mode = &allowed["mode"];
            if !matches!(mode.as_str(), Some("auto" | "required")) {
                return refuse("invalid allowed_tools choice");
            }
            let Some(tools) = allowed["tools"].as_array().filter(|t| !t.is_empty()) else {
                return refuse("allowed_tools must contain declared tools");
            };
            let tools = tools
                .iter()
                .map(|tool| self.choice(tool))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(
                json!({"type": "allowed_tools", "allowed_tools": {"mode": mode, "tools": tools}}),
            );
        }
        let Some(kind) = Kind::of(&choice["type"]) else {
            return refuse("tool_choice must target a function or custom tool");
        };
        let payload = choice.get(kind.tag()).unwrap_or(choice);
        if !payload.is_object() {
            return refuse("invalid tool choice");
        }
        let (inner, outer) = (payload.get("namespace"), choice.get("namespace"));
        if inner.is_some() && outer.is_some() && inner != outer {
            return refuse("tool_choice contains conflicting namespaces");
        }
        let tool = self.find(&payload["name"], inner.or(outer).unwrap_or(&Value::Null))?;
        if tool.kind != kind {
            return refuse("tool_choice type does not match its declaration");
        }
        Ok(json!({"type": "function", "function": {"name": tool.alias}}))
    }

    /// Puts the engine's names on the tool calls of an earlier message.
    fn rename_history(&self, message: &mut Value) -> Result<(), ClientToolSchemaError> {
        let Some(message) = message.as_object_mut() else {
            return refuse("messages must contain objects");
        };
        let calls = match message.get_mut("tool_calls") {
            Some(Value::Array(calls)) => calls,
            Some(other) if py::truthy(other) => {
                return refuse("history contains an invalid tool call")
            }
            _ => return Ok(()),
        };
        for call in calls {
            let kind = call.get("type").map_or(Some(Kind::Function), Kind::of);
            let (Some(kind), Some(call)) = (kind, call.as_object_mut()) else {
                return refuse("history contains an invalid tool call");
            };
            let outer = call.shift_remove("namespace");
            let Some(payload) = call.get_mut(kind.tag()).and_then(Value::as_object_mut) else {
                return refuse("history contains an invalid tool call");
            };
            let inner = payload.shift_remove("namespace");
            if inner.is_some() && outer.is_some() && inner != outer {
                return refuse("history contains conflicting namespaces");
            }
            let name = payload.get("name").unwrap_or(&Value::Null);
            let tool = self.find(name, &outer.or(inner).unwrap_or_default())?;
            if tool.kind != kind {
                return refuse("history tool type does not match its declaration");
            }
            if kind == Kind::Function {
                payload.insert("name".into(), tool.alias.as_str().into());
                continue;
            }
            let input = payload.get("input").and_then(Value::as_str);
            let Some(input) = input.filter(|input| tool.accepts(input)) else {
                return refuse("history custom input does not satisfy its declared format");
            };
            let arguments = py::dumps_utf8(&json!({"input": input}));
            call.shift_remove("custom");
            call.insert("type".into(), "function".into());
            call.insert(
                "function".into(),
                json!({"name": tool.alias, "arguments": arguments}),
            );
        }
        Ok(())
    }

    fn named(&self, alias: &str) -> Option<&Declared> {
        self.by_alias.get(alias).map(|at| &self.tools[*at])
    }

    /// The caller's version of a complete call the engine made.
    fn restore_call(&self, call: &Value) -> Result<Value, ClientToolResponseError> {
        let function = &call["function"];
        let tool = function["name"].as_str().and_then(|name| self.named(name));
        let (Some(tool), Some(fields)) = (
            tool.filter(|_| call.get("type").is_none_or(|kind| kind == "function")),
            call.as_object(),
        ) else {
            return bad_reply("engine returned an undeclared function");
        };
        let mut result = fields.clone();
        result.shift_remove("namespace");
        if tool.kind == Kind::Custom {
            let input = custom_input(tool, &function["arguments"])?;
            result.shift_remove("function");
            result.insert("type".into(), "custom".into());
            result.insert("custom".into(), json!({"name": tool.name, "input": input}));
        } else if let Some(function) = result.get_mut("function").and_then(Value::as_object_mut) {
            function.insert("name".into(), tool.name.as_str().into());
            function.shift_remove("namespace");
        }
        if let Some(namespace) = &tool.namespace {
            result.insert("namespace".into(), namespace.as_str().into());
        }
        Ok(result.into())
    }
}

/// Keeps the caller's verb recognizable to the engine, while 128 bits of the identity's hash
/// separate namespaces and truncated names.
fn engine_alias(namespace: Option<&str>, name: &str) -> String {
    let leaf = name.rsplit_once("__").map_or(name, |(_, leaf)| leaf);
    let stem: String = if leaf.is_empty() { name } else { leaf }
        .chars()
        .take(21)
        .map(|c| if c == '.' { '_' } else { c })
        .collect();
    let digest = sha256_hex(&py::dumps(&json!([namespace, name])));
    format!("mios_tool_{stem}_{}", py::head(&digest, 32))
}

/// What the custom grammars of one request may cost.
struct GrammarLimits {
    /// UTF-8 bytes their definitions may still take together.
    bytes_left: usize,
    /// Work the engine may put into one grammar's lexer: building it, then matching all inputs.
    lexer_fuel: u64,
}

impl GrammarLimits {
    fn of(app: &App) -> Self {
        let table = toml_section(app, "agent_pipe");
        // Only a positive integer counts; anything else leaves the default.
        let limit = |key: &str, default| table[key].as_u64().filter(|n| *n > 0).unwrap_or(default);
        Self {
            bytes_left: usize::try_from(limit("client_grammar_max_bytes", 16384))
                .unwrap_or(usize::MAX),
            lexer_fuel: limit("client_grammar_lexer_fuel", 20000),
        }
    }
}

/// A compiled lark or regex grammar, waiting at its start.
struct Grammar {
    matcher: Matcher,
    stack: usize,
}

impl Grammar {
    /// None when the definition is invalid or exceeds the parser's limits.
    fn new(syntax: &str, definition: &str, lexer_fuel: u64) -> Option<Self> {
        // The crate recurses along chains of definitions and through the groups of each.
        let group = |c: &char| matches!(c, '(' | '[');
        let levels: usize = definition
            .split(':')
            .map(|part| 1 + part.chars().filter(group).take(GROUP_NESTING).count())
            .sum();
        let stack = levels
            .saturating_mul(GRAMMAR_LEVEL_STACK)
            .saturating_add(LEAST_STACK);
        if stack > MOST_STACK {
            return None;
        }
        let grammar = match syntax {
            "regex" => TopLevelGrammar::from_regex(definition),
            // Text starting with a brace is the crate's own JSON form of a grammar.
            _ => TopLevelGrammar::from_lark_or_grammar_list(definition).ok()?,
        };
        let matcher = on_stack(stack, || {
            // One token per byte, so acceptance does not depend on any model's vocabulary.
            let mut tokens: Vec<Vec<u8>> = (0..=u8::MAX).map(|byte| vec![byte]).collect();
            tokens.push(b"\xff<eos>".to_vec());
            let trie = TokTrie::from(&TokRxInfo::new(257, 256), &tokens);
            let tokens: TokEnv = Arc::new(ApproximateTokEnv::new(trie));
            let mut factory =
                ParserFactory::new(&tokens, InferenceCapabilities::default(), &[]).ok()?;
            let limits = factory.quiet().limits_mut();
            limits.verbose_errors = false;
            limits.initial_lexer_fuel = lexer_fuel;
            limits.step_lexer_fuel = lexer_fuel;
            let matcher = Matcher::new(factory.create_parser(grammar));
            (!matcher.is_error()).then_some(matcher)
        })?;
        Some(Self { matcher, stack })
    }

    fn accepts(&self, input: &str) -> bool {
        on_stack(self.stack, || {
            // The copy starts over but shares the lexer, whose limits then cover all inputs together.
            let mut matcher = self.matcher.clone();
            let input: Vec<u32> = input.bytes().map(u32::from).collect();
            matcher.consume_tokens(&input).ok()?;
            matcher.is_accepting().ok()
        })
        .unwrap_or(false)
    }
}

/// The crate refuses lark groups nested deeper than this.
const GROUP_NESTING: usize = 30;
/// Stack the crate needs for one definition or group; an unoptimised build uses up to half.
const GRAMMAR_LEVEL_STACK: usize = 32 << 10;

/// The grammar a custom tool's format declares; None for plain text.
fn custom_grammar(
    format: &Value,
    limits: &mut GrammarLimits,
) -> Result<Option<Grammar>, ClientToolSchemaError> {
    let fields = match format {
        Value::Null => return Ok(None),
        Value::Object(fields) => fields,
        _ => return refuse("custom format must be an object"),
    };
    if format["type"] == "text" && fields.len() == 1 {
        return Ok(None);
    }
    if format["type"] != "grammar" {
        return refuse("unsupported custom input format");
    }
    let nested = fields.contains_key("grammar");
    if nested && fields.len() != 2 {
        return refuse("invalid custom grammar format fields");
    }
    let grammar = fields.get("grammar").unwrap_or(format);
    let syntax = grammar["syntax"].as_str().unwrap_or_default();
    let definition = grammar["definition"].as_str().unwrap_or_default();
    if grammar.as_object().map(Map::len) != Some(if nested { 2 } else { 3 })
        || !matches!(syntax, "lark" | "regex")
        || is_blank(definition)
        || definition.contains('\0')
    {
        return refuse("custom grammar requires a supported syntax and nonempty definition");
    }
    let Some(left) = limits.bytes_left.checked_sub(definition.len()) else {
        return refuse("custom grammars exceed the size limit");
    };
    limits.bytes_left = left;
    match Grammar::new(syntax, definition, limits.lexer_fuel) {
        None => refuse("custom grammar is invalid, unsupported or exceeds parser limits"),
        grammar => Ok(grammar),
    }
}

/// `not text.strip()`, which also strips the ASCII separators.
fn is_blank(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'))
}

const SCHEMA_TYPES: [&str; 7] = [
    "object", "array", "string", "number", "integer", "boolean", "null",
];

fn validate_schema(schema: &Value, root: bool) -> Result<(), ClientToolSchemaError> {
    let Some(fields) = schema.as_object() else {
        return refuse("function parameters must be a JSON Schema object");
    };
    let known = |kind: &Value| kind.as_str().is_some_and(|k| SCHEMA_TYPES.contains(&k));
    let kind = &schema["type"];
    if !match kind {
        Value::Null => true,
        Value::Array(kinds) => !kinds.is_empty() && kinds.iter().all(known),
        kind => known(kind),
    } {
        return refuse("invalid JSON Schema type");
    }
    if root && !kind.is_null() && kind != "object" {
        return refuse("function parameters must describe an object");
    }
    let none = Map::new();
    let properties = match fields.get("properties") {
        None => &none,
        Some(Value::Object(properties)) => properties,
        Some(_) => return refuse("JSON Schema properties must be an object"),
    };
    for property in properties.values() {
        validate_schema(property, false)?;
    }
    if let Some(required) = fields.get("required") {
        let mut seen = HashSet::new();
        let declared = |name: &Value| {
            name.as_str()
                .is_some_and(|name| properties.contains_key(name) && seen.insert(name.to_string()))
        };
        if !required
            .as_array()
            .is_some_and(|names| names.iter().all(declared))
        {
            return refuse("JSON Schema required must name declared properties");
        }
    }
    for keyword in ["allOf", "anyOf", "oneOf"] {
        let Some(branches) = fields.get(keyword) else {
            continue;
        };
        let Some(branches) = branches.as_array().filter(|b| !b.is_empty()) else {
            return refuse(format!("JSON Schema {keyword} must be a non-empty array"));
        };
        for branch in branches {
            validate_schema(branch, false)?;
        }
    }
    for keyword in ["items", "not"] {
        if let Some(child) = fields.get(keyword) {
            validate_schema(child, false)?;
        }
    }
    for keyword in ["$defs", "definitions"] {
        let Some(children) = fields.get(keyword) else {
            continue;
        };
        let Some(children) = children.as_object() else {
            return refuse(format!("JSON Schema {keyword} must be an object"));
        };
        for child in children.values() {
            validate_schema(child, false)?;
        }
    }
    match fields.get("additionalProperties") {
        None | Some(Value::Bool(_)) => {}
        Some(child @ Value::Object(_)) => validate_schema(child, false)?,
        Some(_) => return refuse("invalid JSON Schema additionalProperties"),
    }
    if fields.get("$ref").is_some_and(|target| !target.is_string()) {
        return refuse("JSON Schema reference must be a string");
    }
    Ok(())
}

/// The engine's arguments for a custom tool; a repeated or additional key is refused.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomArguments {
    input: String,
}

fn custom_input(tool: &Declared, arguments: &Value) -> Result<String, ClientToolResponseError> {
    let parsed = arguments
        .as_str()
        // A JSON array would also deserialize into the struct.
        .filter(|text| text.trim_start().starts_with('{'))
        .and_then(|text| serde_json::from_str::<CustomArguments>(text).ok());
    match parsed {
        Some(arguments) if tool.accepts(&arguments.input) => Ok(arguments.input),
        _ => bad_reply("engine custom input does not satisfy its declared format"),
    }
}

/// A choice's or call's `index`: 0 when absent.
type Index = Option<i64>;

#[derive(Default)]
struct StreamedCall {
    name: String,
    sent: bool,
    /// What has arrived so far, held back until the name (and a custom tool's input) is whole.
    pending: Map<String, Value>,
}

/// The tool calls of one streamed completion.
#[derive(Default)]
struct StreamedCalls {
    catalog: Catalog,
    calls: Vec<((Index, Index), StreamedCall)>,
    choices: HashSet<Index>,
    finished: HashSet<Index>,
}

fn malformed<T>() -> Result<T, ClientToolStreamError> {
    Err(ClientToolStreamError::Upstream(
        "engine sent a malformed chunk".into(),
    ))
}

fn index(of: &Map<String, Value>) -> Result<Index, ClientToolStreamError> {
    match of.get("index") {
        None => Ok(Some(0)),
        Some(Value::Null) => Ok(None),
        Some(value) => value.as_i64().map_or_else(malformed, |at| Ok(Some(at))),
    }
}

/// `value or []`
fn rows(value: Option<&Value>) -> Result<&[Value], ClientToolStreamError> {
    match value {
        Some(Value::Array(rows)) => Ok(rows),
        Some(other) if py::truthy(other) => malformed(),
        _ => Ok(&[]),
    }
}

/// `value or {}`
fn fields(value: Option<&Value>) -> Result<Map<String, Value>, ClientToolStreamError> {
    match value {
        Some(Value::Object(fields)) => Ok(fields.clone()),
        Some(other) if py::truthy(other) => malformed(),
        _ => Ok(Map::new()),
    }
}

/// `value or ""`
fn text(value: Option<&Value>) -> Result<&str, ClientToolStreamError> {
    match value {
        Some(Value::String(text)) => Ok(text),
        Some(other) if py::truthy(other) => malformed(),
        _ => Ok(""),
    }
}

impl StreamedCalls {
    /// Function deltas pass through once their name is known; custom input waits until it is whole.
    fn restore_chunk(&mut self, mut chunk: Value) -> Result<Value, ClientToolStreamError> {
        match chunk.get_mut("choices") {
            Some(Value::Array(choices)) => {
                for choice in choices {
                    self.restore_choice(choice)?;
                }
            }
            Some(other) if py::truthy(other) => return malformed(),
            _ => {}
        }
        Ok(chunk)
    }

    fn restore_choice(&mut self, choice: &mut Value) -> Result<(), ClientToolStreamError> {
        let Some(choice) = choice.as_object_mut() else {
            return malformed();
        };
        let at = index(choice)?;
        if self.finished.contains(&at) {
            return bad_reply("engine emitted tool data after completion");
        }
        self.choices.insert(at);
        let finish = choice.get("finish_reason").filter(|why| !why.is_null());
        let mut delta = fields(choice.get("delta"))?;
        let mut ready = Vec::new();
        for call in rows(delta.get("tool_calls"))? {
            ready.extend(self.add(at, call)?);
        }
        if let Some(why) = finish {
            self.finished.insert(at);
            for (key, state) in &mut self.calls {
                if key.0 != at || state.sent {
                    continue;
                }
                let Some(tool) = self.catalog.named(&state.name) else {
                    return bad_reply("engine ended before identifying a declared tool");
                };
                if tool.kind != Kind::Custom || why != "tool_calls" {
                    return bad_reply("engine did not complete its custom tool call");
                }
                let call = Value::Object(std::mem::take(&mut state.pending));
                ready.push(self.catalog.restore_call(&call)?);
                state.sent = true;
            }
        }
        if !ready.is_empty() {
            delta.insert("tool_calls".into(), ready.into());
            choice.insert("delta".into(), delta.into());
        } else if let Some(Value::Object(delta)) = choice.get_mut("delta") {
            delta.shift_remove("tool_calls");
        }
        Ok(())
    }

    /// Takes in one call fragment; gives back what can be sent on now.
    fn add(&mut self, choice: Index, call: &Value) -> Result<Option<Value>, ClientToolStreamError> {
        let Some(parts) = call.as_object() else {
            return malformed();
        };
        let key = (choice, index(parts)?);
        let at = match self.calls.iter().position(|(held, _)| *held == key) {
            Some(at) => at,
            None => {
                self.calls.push((key, StreamedCall::default()));
                self.calls.len() - 1
            }
        };
        let state = &mut self.calls[at].1;
        let function = fields(parts.get("function"))?;
        if state.sent {
            if function.get("name").is_some_and(py::truthy) {
                return bad_reply("engine changed an emitted function name");
            }
            return Ok(Some(call.clone()));
        }
        for (key, value) in parts.iter().filter(|(key, _)| *key != "function") {
            state.pending.insert(key.clone(), value.clone());
        }
        state.name += text(function.get("name"))?;
        let held = state.pending.entry("function").or_insert_with(|| json!({}));
        if let Some(more) = function.get("arguments") {
            let Some(more) = more.as_str() else {
                return bad_reply("engine streamed malformed tool arguments");
            };
            match &mut held["arguments"] {
                Value::String(arguments) => arguments.push_str(more),
                empty => *empty = more.into(),
            }
        }
        let Some(tool) = self.catalog.named(&state.name) else {
            let mut aliases = self.catalog.tools.iter().map(|tool| &tool.alias);
            if aliases.any(|alias| alias.starts_with(&state.name)) {
                return Ok(None);
            }
            return bad_reply("engine streamed an undeclared function");
        };
        held["name"] = state.name.as_str().into();
        if tool.kind == Kind::Custom {
            return Ok(None);
        }
        let call = Value::Object(std::mem::take(&mut state.pending));
        state.sent = true;
        Ok(Some(self.catalog.restore_call(&call)?))
    }

    fn validate_end(&self) -> Result<(), ClientToolStreamError> {
        if self.choices.is_empty()
            || self.choices != self.finished
            || self.calls.iter().any(|(_, call)| !call.sent)
        {
            return bad_reply("tool stream ended without a completion acknowledgment");
        }
        Ok(())
    }
}

/// The engine's event stream while it is being translated.
struct Events {
    calls: StreamedCalls,
    /// None once the engine has nothing more to say.
    lines: Option<Lines>,
    model: String,
    data: Vec<String>,
    done: bool,
}

impl Events {
    async fn next(&mut self) -> Result<Option<String>, ClientToolStreamError> {
        while let Some(lines) = &mut self.lines {
            let frame = match lines.next().await {
                Some(Ok(line)) => {
                    if let Some(data) = line.strip_prefix("data:") {
                        self.data.push(data.trim_start_matches(' ').to_string());
                        continue;
                    }
                    if !line.is_empty() {
                        continue;
                    }
                    self.frame().await?
                }
                Some(Err(why)) => return Err(ClientToolStreamError::Upstream(why.to_string())),
                None => {
                    self.lines = None;
                    self.frame().await?
                }
            };
            if self.done {
                self.lines = None;
            }
            if frame.is_some() {
                return Ok(frame);
            }
        }
        if !self.done {
            self.calls.validate_end()?;
        }
        Ok(None)
    }

    /// The event whose data lines have been collected.
    async fn frame(&mut self) -> Result<Option<String>, ClientToolStreamError> {
        let data = std::mem::take(&mut self.data).join("\n");
        if data.is_empty() {
            return Ok(None);
        }
        if data.trim() == "[DONE]" {
            self.calls.validate_end()?;
            self.done = true;
            return Ok(Some("data: [DONE]\n\n".into()));
        }
        let chunk: Value = serde_json::from_str(&data)
            .map_err(|_| ClientToolStreamError::Upstream("engine sent invalid JSON".into()))?;
        if !chunk.is_object() {
            return malformed();
        }
        if chunk.get("error").is_some() {
            return bad_reply("engine returned a stream error");
        }
        let tools = &self.calls.catalog.tools;
        let mut chunk = if tools.iter().any(|tool| tool.grammar.is_some()) {
            let mut calls = std::mem::take(&mut self.calls);
            let work = move || (calls.restore_chunk(chunk), calls);
            let (chunk, calls) = tokio::task::spawn_blocking(work)
                .await
                .map_err(|why| ClientToolStreamError::Upstream(why.to_string()))?;
            self.calls = calls;
            chunk?
        } else {
            self.calls.restore_chunk(chunk)?
        };
        chunk["model"] = self.model.as_str().into();
        Ok(Some(format!("data: {}\n\n", py::dumps(&chunk))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIND: &str = "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a";
    const EDIT: &str = "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0";

    fn request() -> Value {
        json!({"tools": [
            {"type": "namespace", "name": "alpha", "description": "ctx", "tools": [
                {"type": "function", "name": "find.it", "strict": false, "parameters":
                    {"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]}}]},
            {"type": "custom", "custom":
                {"name": "mcp__x__edit", "description": "Edit é", "format": {"type": "text"}}}],
        "tool_choice": {"type": "allowed_tools", "mode": "required",
            "tools": [{"type": "function", "name": "alpha.find.it"}]},
        "messages": [{"role": "assistant", "tool_calls": [
            {"id": "c", "type": "custom", "custom": {"name": "mcp__x__edit", "input": "雪 \"q\"\n"}},
            {"id": "d", "type": "function", "namespace": "alpha",
                "function": {"name": "find.it", "arguments": "{}"}}]}]})
    }

    fn project(body: &Value) -> Result<ClientToolProjection, ClientToolSchemaError> {
        ClientToolProjection::new(&App::for_test("", &[]), body)
    }

    fn refusal(body: &Value) -> ClientToolSchemaError {
        project(body).err().unwrap()
    }

    #[test]
    fn strict_schemas_match_the_python() {
        let strict = make_schema_strict(&json!({"properties": {
            "a": {"type": "string", "enum": ["x"]},
            "b": {"description": "no type"},
            "c": "garbage",
            "d": {"type": "array", "items": {"properties": {"e": {"type": ["integer", "null"]}}}},
        }, "required": ["a"]}));
        assert_eq!(
            strict,
            json!({"properties": {
                "a": {"type": "string", "enum": ["x"]},
                "b": {"description": "no type", "type": ["object", "null"], "properties": {},
                    "required": [], "additionalProperties": false},
                "c": {"type": ["string", "null"]},
                "d": {"type": ["array", "null"], "items": {"type": "object",
                    "properties": {"e": {"type": ["integer", "null"]}},
                    "required": ["e"], "additionalProperties": false}},
            }, "required": ["a", "b", "c", "d"], "type": "object", "additionalProperties": false})
        );
        assert_eq!(
            make_schema_strict(&json!({"properties": {"a": {"type": "string", "enum": ["x"]}}}))
                ["properties"]["a"],
            json!({"type": ["string", "null"], "enum": ["x", null]})
        );
    }

    #[test]
    fn mcp_tools_are_named_after_their_server() {
        let name = |name: &str, server: &str| {
            convert_mcp_to_openai_schema(&json!({"name": name}), server)["function"]["name"].clone()
        };
        assert_eq!(name(" read ", "fs"), "mcp.fs.read");
        assert_eq!(name("mcp.other.read", "fs"), "mcp.other.read");
        assert_eq!(name("read", ""), "read");
        let tool = mcp_tool_to_openai_tool("k", &json!({"server_id": "fs"}));
        assert_eq!(tool["x-mios-mcp-server"], "fs");
        assert_eq!(tool["function"]["description"], "MCP tool mcp.fs.k");
        let cached = json!({"_mios_openai_projection": ["k", "{\"cached\":true}"]});
        assert_eq!(
            mcp_tool_to_openai_tool("k", &cached),
            json!({"cached": true})
        );
        assert_eq!(
            mcp_tool_to_openai_tool("other", &cached)["function"]["name"],
            "other"
        );
    }

    #[test]
    fn mcp_arguments_are_checked_against_the_original_schema() {
        let schema = json!({"type": "object", "required": ["need"], "additionalProperties": false,
            "properties": {"need": {"type": "string"}, "plain": {"type": "integer"},
                "open": {"type": ["integer", "null"]}}});
        let given = json!({"need": "x", "plain": null, "open": null});
        assert_eq!(
            canonical_mcp_arguments(&schema, &given, true),
            Ok(json!({"need": "x", "open": null}))
        );
        let refused = |schema: &Value, given: &Value| {
            canonical_mcp_arguments(schema, given, false).unwrap_err()
        };
        assert_eq!(
            refused(&schema, &given),
            "MCP arguments violate the admitted input schema"
        );
        assert_eq!(
            refused(&Value::Null, &given),
            "MCP input schema and arguments must be objects"
        );
        assert_eq!(
            refused(
                &json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                &given
            ),
            "Unsupported MCP input schema dialect"
        );
        for broken in [
            json!({"type": "wat"}),
            json!({"$ref": "http://127.0.0.1:9/schema"}),
        ] {
            assert_eq!(
                refused(&broken, &given),
                "MCP input contract could not be validated"
            );
        }
    }

    #[test]
    fn a_remote_schema_cannot_run_the_validator_forever() {
        let check = |schema: Value, given: Value| canonical_mcp_arguments(&schema, &given, false);
        let refused = Err("MCP input contract could not be validated".to_string());
        for endless in [
            json!({"$ref": "#"}),
            json!({"allOf": [{"$ref": "#"}]}),
            json!({"unevaluatedProperties": false, "anyOf": [{"$ref": "#/any%4Ff/0"}]}),
            json!({"$anchor": "a", "not": {"$ref": "#a"}}),
            json!({"$id": "http://h/s", "if": {"$ref": "s"}}),
            json!({"$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/$defs/a"}},
                "properties": {"x": {"$ref": "#/$defs/a"}}}),
        ] {
            assert_eq!(check(endless, json!({"x": 1})), refused);
        }
        let mut chain = json!({"properties": {"x": {"$ref": "#/$defs/0"}}, "$defs": {"2000": {"type": "integer"}}});
        for at in 0..2000 {
            chain["$defs"][at.to_string()] = json!({"$ref": format!("#/$defs/{}", at + 1)});
        }
        assert!(check(chain, json!({"x": 1})).is_ok());
        let tree =
            json!({"properties": {"v": {"type": "integer"}, "kids": {"items": {"$ref": "#"}}}});
        let given = |v: Value| json!({"kids": [{"v": 1, "kids": [{"v": v}]}]});
        assert!(check(tree.clone(), given(json!(1))).is_ok());
        assert!(check(tree, given(json!("x"))).is_err());
    }

    #[test]
    fn numbers_and_patterns_are_judged_as_the_python_judges_them() {
        let fits = |rule: Value, given: Value| {
            canonical_mcp_arguments(
                &json!({"properties": {"x": rule}}),
                &json!({"x": given}),
                false,
            )
            .is_ok()
        };
        assert!(fits(json!({"multipleOf": 0.1}), json!(-1)));
        assert!(fits(json!({"multipleOf": 0.5}), json!(2.5)));
        assert!(!fits(json!({"multipleOf": 0.5}), json!(-0.7)));
        assert!(!fits(json!({"multipleOf": 2}), json!(9007199254740993_i64)));
        assert!(fits(json!({"pattern": r"^\w+$"}), json!("é雪")));
        assert!(fits(json!({"pattern": r"\Aab\Z"}), json!("ab")));
        assert!(!fits(json!({"pattern": "^(?!a)"}), json!("ab")));
        assert!(!fits(json!({"pattern": "("}), json!("ab")));
        assert!(fits(json!({"dependencies": {"a": ["b"]}}), json!({"a": 1})));
    }

    #[test]
    fn a_request_is_projected_as_the_python_projects_it() {
        let original = request();
        let projection = project(&original).unwrap();
        assert_eq!(
            py::dumps_utf8(&projection.body),
            r#"{"tools": [{"type": "function", "function": {"strict": false, "parameters": {"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]}, "name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a", "description": "Caller tool {\"namespace\": \"alpha\", \"name\": \"find.it\"}\nalpha: ctx\nfind.it"}}, {"type": "function", "function": {"name": "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0", "description": "Caller tool {\"namespace\": null, \"name\": \"mcp__x__edit\"}\nEdit é\nThe input must satisfy this custom format: {\"type\": \"text\"}", "strict": true, "parameters": {"type": "object", "properties": {"input": {"type": "string"}}, "required": ["input"], "additionalProperties": false}}}], "tool_choice": {"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a"}}]}}, "messages": [{"role": "assistant", "tool_calls": [{"id": "c", "type": "function", "function": {"name": "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0", "arguments": "{\"input\": \"雪 \\\"q\\\"\\n\"}"}}, {"id": "d", "type": "function", "function": {"name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a", "arguments": "{}"}}]}]}"#
        );
        let calls = &projection.body["messages"][0]["tool_calls"];
        let reply =
            json!({"choices": [{"message": {"tool_calls": calls}, "finish_reason": "tool_calls"}]});
        assert_eq!(
            projection.restore_completion(&reply).unwrap()["choices"][0]["message"]["tool_calls"],
            original["messages"][0]["tool_calls"]
        );
    }

    #[test]
    fn requests_that_would_lose_meaning_are_refused() {
        let error = refusal(&json!({"tools": [{"type": "namespace", "name": "n",
            "tools": [{"type": "code_interpreter", "secret": "private"}]}]}));
        assert_eq!(error.param, "tools[0].tools[0].type");
        assert_eq!(
            error.message,
            "unsupported caller tool type 'code_interpreter'; this engine accepts function/custom tools"
        );
        assert!(
            refusal(&json!({"tools": [{"type": "private\nheader", "name": "x"}]}))
                .message
                .contains("'<invalid>'")
        );
        let with = |path: &str, value: Value| {
            let mut body = request();
            *body.pointer_mut(path).unwrap() = value;
            refusal(&body).message
        };
        let tool = "/tools/0/tools/0";
        assert_eq!(
            with(&format!("{tool}/name"), json!("bad name")),
            "tool names must be valid OpenAI identifiers"
        );
        assert_eq!(
            with(&format!("{tool}/parameters/required"), json!(["zz"])),
            "JSON Schema required must name declared properties"
        );
        assert_eq!(
            with(
                "/tool_choice",
                json!({"type": "function", "name": "find.it"})
            ),
            "tool must identify its declared namespace"
        );
        assert_eq!(
            with(
                "/tool_choice",
                json!({"type": "function", "name": "mcp__x__edit"})
            ),
            "tool_choice type does not match its declaration"
        );
        assert_eq!(
            with("/messages/0/tool_calls/1/namespace", json!("beta")),
            "unknown namespace or tool"
        );
        let grammar =
            |syntax: &str| json!({"type": "grammar", "syntax": syntax, "definition": "["});
        assert_eq!(
            with("/tools/1/custom/format", grammar("other")),
            "custom grammar requires a supported syntax and nonempty definition"
        );
        assert_eq!(
            with("/tools/1/custom/format", grammar("regex")),
            "custom grammar is invalid, unsupported or exceeds parser limits"
        );
    }

    #[test]
    fn replies_outside_the_declared_tools_are_refused() {
        let projection = project(&request()).unwrap();
        let restore = |name: &str, arguments: &str, finish: &str| {
            projection
                .restore_completion(&json!({"choices": [{"finish_reason": finish, "message":
                    {"tool_calls": [{"id": "i", "function": {"name": name, "arguments": arguments}}]}}]}))
                .map_err(|why| why.0)
        };
        assert_eq!(
            restore("unknown", "{}", "tool_calls").unwrap_err(),
            "engine returned an undeclared function"
        );
        for wrapper in [
            r#"{"input":"one","input":"two"}"#,
            r#"{"input":3}"#,
            r#"{"input":"v","other":true}"#,
            r#"["v"]"#,
            r#"{"input":"\ud800"}"#,
            r#"{"input":"#,
        ] {
            assert_eq!(
                restore(EDIT, wrapper, "tool_calls").unwrap_err(),
                "engine custom input does not satisfy its declared format"
            );
        }
        assert_eq!(
            restore(EDIT, r#"{"input":"v"}"#, "length").unwrap_err(),
            "engine did not acknowledge completion of its custom tool call"
        );
        assert_eq!(
            projection
                .restore_completion(&json!({"choices": [{"message": {"content": " "}}]}))
                .unwrap_err()
                .0,
            "engine returned no assistant output"
        );
    }

    fn grammar_request(syntax: &str, definition: &str) -> Value {
        let mut body = request();
        body["tools"][1]["custom"]["format"] =
            json!({"type": "grammar", "grammar": {"syntax": syntax, "definition": definition}});
        body
    }

    const FUEL: u64 = 20000;
    const LINES: &str = "start: line+ X\nline: /[é雪]+/ \"\\n\"\nX: \"x\"i";

    #[test]
    fn custom_input_must_match_its_grammar() {
        let accepts = |syntax: &str, definition: &str, input: &str| {
            Grammar::new(syntax, definition, FUEL).map(|grammar| grammar.accepts(input))
        };
        for (syntax, definition, input, expected) in [
            ("lark", LINES, "é\n雪\nX", Some(true)),
            ("lark", LINES, "é\n雪\n", Some(false)),
            ("regex", r"(?:a/|é)\d{2}", "a/12", Some(true)),
            ("regex", r"(?:a/|é)\d{2}", "a/123", Some(false)),
            (
                "lark",
                r#"{"grammars":[{"lark_grammar":"start: \"a\""}]}"#,
                "a",
                Some(true),
            ),
            ("regex", "[", "", None),
            ("regex", r"(a)\1", "", None),
            ("lark", "start: missing", "", None),
            ("lark", "{", "", None),
        ] {
            assert_eq!(
                accepts(syntax, definition, input),
                expected,
                "{definition} {input}"
            );
        }

        let mut body = grammar_request("lark", LINES);
        let input = "/messages/0/tool_calls/0/custom/input";
        assert_eq!(
            refusal(&body).message,
            "history custom input does not satisfy its declared format"
        );
        *body.pointer_mut(input).unwrap() = "é\nx".into();
        let projection = project(&body).unwrap();
        let restore = |input: &str| {
            let arguments = json!({ "input": input }).to_string();
            projection
                .restore_completion(
                    &json!({"choices": [{"finish_reason": "tool_calls", "message":
                {"tool_calls": [{"function": {"name": EDIT, "arguments": arguments}}]}}]}),
                )
                .map(|reply| reply["choices"][0]["message"]["tool_calls"][0]["custom"].clone())
        };
        assert_eq!(
            restore("雪\nx").unwrap(),
            json!({"name": "mcp__x__edit", "input": "雪\nx"})
        );
        assert_eq!(
            restore("雪\n").unwrap_err().0,
            "engine custom input does not satisfy its declared format"
        );
    }

    #[test]
    fn a_hostile_grammar_cannot_take_the_process_down() {
        // Each terminal nests in the one before it; the crate follows them recursively. This one
        // exceeds the default limits, but an operator may raise them.
        let chain: String = (0..5000)
            .map(|n| format!("T{n}: \"a\" | T{}\n", n + 1))
            .collect();
        let chain = Grammar::new(
            "lark",
            &format!("start: T0\n{chain}T5000: \"b\""),
            1_000_000,
        )
        .unwrap();
        assert!(chain.accepts("b") && !chain.accepts("ab"));

        let nested = |depth| format!("start: {}\"a\"{}", "(".repeat(depth), ")".repeat(depth));
        assert!(Grammar::new("lark", &nested(20), FUEL).is_some());
        assert!(Grammar::new("lark", &nested(60), FUEL).is_none());

        let mut broken = Grammar::new("regex", "a", FUEL).unwrap();
        let mut copy = broken.matcher.clone();
        assert!(broken.accepts("a"));
        // Panics inside the crate, which leaves the shared lexer unusable.
        assert!(copy.test_trigger_lexer_error().is_err());
        assert!(!broken.accepts("a"));
        broken.matcher = copy;
        assert!(!broken.accepts("a"));
        assert_eq!(on_stack(LEAST_STACK, || -> Option<()> { panic!() }), None);
    }

    #[test]
    fn custom_grammars_are_bounded_per_request() {
        let regex = |definitions: &[&str]| {
            let tools = definitions.iter().enumerate().map(|(n, definition)| {
                json!({"type": "custom", "name": format!("t{n}"),
                    "format": {"type": "grammar", "syntax": "regex", "definition": definition}})
            });
            json!({ "tools": tools.collect::<Vec<_>>() })
        };
        let answer = |toml: &str, definitions: &[&str]| {
            ClientToolProjection::new(&App::for_test(toml, &[]), &regex(definitions))
                .err()
                .map(|why| why.message)
        };
        let too_large = Some("custom grammars exceed the size limit".to_string());
        let too_costly =
            Some("custom grammar is invalid, unsupported or exceeds parser limits".to_string());

        let bytes = "[agent_pipe]\nclient_grammar_max_bytes = 6";
        assert_eq!(answer(bytes, &["é", "雪", "a"]), None);
        assert_eq!(answer(bytes, &["é", "雪", "ab"]), too_large);
        let half = "a".repeat(8192);
        for unset in ["0", "-1", "true", "\"6\"", "6.0"] {
            let unset = format!("[agent_pipe]\nclient_grammar_max_bytes = {unset}");
            assert_eq!(answer(&unset, &[&half, &half]), None);
            assert_eq!(answer(&unset, &[&half, &half, "a"]), too_large);
        }

        let fuel = "[agent_pipe]\nclient_grammar_lexer_fuel = 5000";
        assert_eq!(answer(fuel, &[r"\w{1,2000}"]), too_costly);
        assert_eq!(answer("", &[r"\w{1,2000}"]), None);
        for hostile in [r"\w*".repeat(5461), "a?".repeat(8192)] {
            assert_eq!(answer("", &[&hostile]), too_costly);
        }

        let list: Vec<String> = (0..1800).map(|n| format!("w{:x}", n * 7919)).collect();
        let list = list.join("|");
        assert!(list.len() > 11000);
        assert_eq!(answer("", &[&list]), None);
        let list = Grammar::new("regex", &list, FUEL).unwrap();
        assert!(list.accepts("w0") && list.accepts("wd96189") && !list.accepts("wd9618"));
    }

    async fn restored(
        lines: Vec<Result<String, http::Error>>,
    ) -> Vec<Result<Value, ClientToolStreamError>> {
        restored_for(&request(), lines).await
    }

    async fn restored_for(
        body: &Value,
        lines: Vec<Result<String, http::Error>>,
    ) -> Vec<Result<Value, ClientToolStreamError>> {
        project(body)
            .unwrap()
            .restore_sse(Box::pin(futures_util::stream::iter(lines)), "mé".into())
            .map(|frame| {
                frame.map(|text| {
                    assert!(text.is_ascii());
                    let data = text
                        .strip_prefix("data: ")
                        .unwrap()
                        .strip_suffix("\n\n")
                        .unwrap();
                    serde_json::from_str(data).unwrap_or_else(|_| data.into())
                })
            })
            .collect()
            .await
    }

    fn events(chunks: &[Value]) -> Vec<Result<String, http::Error>> {
        chunks
            .iter()
            .flat_map(|chunk| [Ok(format!("data: {chunk}")), Ok(String::new())])
            .collect()
    }

    fn delta(calls: Value, finish: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": finish}]})
    }

    #[tokio::test]
    async fn a_fragmented_stream_yields_only_whole_names_and_custom_input() {
        let mut lines = events(&[
            delta(
                json!([
                    {"index": 0, "id": "f", "type": "function", "function": {"name": FIND[..20], "arguments": ""}},
                    {"index": 1, "id": "e", "type": "function", "function": {"name": EDIT, "arguments": "{\"input\":"}},
                ]),
                Value::Null,
            ),
            delta(
                json!([
                    {"index": 0, "function": {"name": FIND[20..], "arguments": "{"}},
                    {"index": 1, "function": {"arguments": "\"雪\"}"}},
                ]),
                Value::Null,
            ),
            delta(
                json!([{"index": 0, "function": {"arguments": "}"}}]),
                Value::Null,
            ),
            delta(json!([]), json!("tool_calls")),
        ]);
        lines.push(Ok("data: [DONE]".into()));
        let frames: Vec<Value> = restored(lines)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(frames.len(), 5);
        assert_eq!(frames[0]["model"], "mé");
        let calls = |at: usize| frames[at]["choices"][0]["delta"].get("tool_calls").cloned();
        assert_eq!(calls(0), None);
        assert_eq!(
            calls(1),
            Some(
                json!([{"index": 0, "id": "f", "type": "function", "namespace": "alpha",
                "function": {"name": "find.it", "arguments": "{"}}])
            )
        );
        assert_eq!(
            calls(2),
            Some(json!([{"index": 0, "function": {"arguments": "}"}}]))
        );
        assert_eq!(
            calls(3),
            Some(json!([{"index": 1, "id": "e", "type": "custom",
                "custom": {"name": "mcp__x__edit", "input": "雪"}}]))
        );
        assert_eq!(frames[4], "[DONE]");
    }

    #[tokio::test]
    async fn a_broken_stream_ends_in_one_error_of_the_right_kind() {
        let call = |name: &str| {
            delta(
                json!([{"index": 0, "function": {"name": name}}]),
                Value::Null,
            )
        };
        let refused =
            |why: &str| ClientToolStreamError::Response(ClientToolResponseError(why.into()));
        let text = json!({"choices": [{"delta": {"content": "x"}, "finish_reason": null}]});
        let mut cut = events(std::slice::from_ref(&text));
        cut.push(Err(http::Error::ReadTimeout("slow".into())));
        for (lines, before, error) in [
            (
                events(&[call("nope")]),
                0,
                refused("engine streamed an undeclared function"),
            ),
            (
                events(&[json!({"error": {}})]),
                0,
                refused("engine returned a stream error"),
            ),
            (
                events(&[text]),
                1,
                refused("tool stream ended without a completion acknowledgment"),
            ),
            (cut, 1, ClientToolStreamError::Upstream("slow".into())),
            (
                vec![Ok("data: {bad".into())],
                0,
                ClientToolStreamError::Upstream("engine sent invalid JSON".into()),
            ),
        ] {
            let frames = restored(lines).await;
            assert_eq!(frames.len(), before + 1);
            assert_eq!(frames[before], Err(error));
        }
    }

    #[tokio::test]
    async fn streamed_custom_input_is_checked_against_its_grammar() {
        let mut body = grammar_request("regex", "[^x]+");
        body["messages"] = json!([]);
        for (input, accepted) in [("雪\n", true), ("ax", false)] {
            let arguments = json!({ "input": input }).to_string();
            let (first, rest) = arguments.split_at(5);
            let call = json!([{"index": 0, "function": {"name": EDIT, "arguments": first}}]);
            let end = json!([{"index": 0, "function": {"arguments": rest}}]);
            let mut lines = events(&[delta(call, Value::Null), delta(end, json!("tool_calls"))]);
            lines.push(Ok("data: [DONE]".into()));
            let frames = restored_for(&body, lines).await;
            assert!(frames[0].is_ok());
            if accepted {
                assert_eq!(frames.len(), 3);
                assert_eq!(
                    frames[1].as_ref().unwrap()["choices"][0]["delta"]["tool_calls"][0]["custom"],
                    json!({"name": "mcp__x__edit", "input": input})
                );
            } else {
                let why = "engine custom input does not satisfy its declared format";
                assert_eq!(
                    frames[1..],
                    [Err(ClientToolStreamError::Response(
                        ClientToolResponseError(why.into())
                    ))]
                );
            }
        }
    }

    #[test]
    fn a_catalog_is_logged_once_and_within_bounds() {
        let logged = LoggedInventories::default();
        let projection = project(&request()).unwrap();
        let choice = &projection.body["tool_choice"];
        assert_eq!(
            logged.record(&projection.catalog.tools, choice).unwrap(),
            r#"{"fingerprint":"8cd5ef7bef5f8ef391f9041fb7493bb73240bd58feea115041db3c2b11461cf7","declared_count":2,"engine_offered_count":2,"tool_choice":{"type":"allowed_tools","allowed_tools":{"mode":"required","tools":[{"type":"function","function":{"name":"mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a"}}]}},"identity_map":[{"namespace":"alpha","namespace_truncated":false,"name":"find.it","engine_alias":"mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a","engine_offered":true},{"namespace":null,"namespace_truncated":false,"name":"mcp__x__edit","engine_alias":"mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0","engine_offered":true}],"truncated":false}"#
        );
        assert_eq!(logged.record(&projection.catalog.tools, choice), None);
        let verbs: Vec<Value> = (0..257)
            .map(|n| json!({"type": "function", "name": format!("verb_{n}")}))
            .collect();
        let large = project(&json!({"tools": [
            {"type": "namespace", "name": "n".repeat(200), "tools": verbs}]}))
        .unwrap();
        let record = logged.record(&large.catalog.tools, &json!("auto")).unwrap();
        let record: Value = serde_json::from_str(&record).unwrap();
        assert_eq!(record["declared_count"], 257);
        assert_eq!(record["identity_map"].as_array().unwrap().len(), 256);
        assert_eq!(record["identity_map"][0]["namespace"], "n".repeat(128));
        assert_eq!(record["truncated"], true);
    }
}
