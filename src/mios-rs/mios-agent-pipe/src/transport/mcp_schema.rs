// AI-hint: Turns MCP tools into strict OpenAI function tools, checks MCP call arguments, and maps a caller's own namespace and custom tools to flat functions and back.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/transport/mcp_schema.py, src/mios-rs/mios-agent-pipe/src/transport/mcp_gateway.rs, src/mios-rs/mios-agent-pipe/src/routing/vision.rs
use super::grammar_check::{self, Grammar, Limits, Verdict};
use crate::{
    app::{App, Part},
    http, py,
};
use futures_util::{future::BoxFuture, Stream, StreamExt};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    pin::Pin,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
};
use tokio::task::JoinError;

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

/// The keyword of a schema that stands in for one from elsewhere.
const UNFETCHED: &str = "\u{10ffff}unfetched";

/// References outside the schema are never fetched. They get this instead, which tells when one was needed.
struct NoRetrieval(Value);

impl NoRetrieval {
    /// Has a place for each reference that names a definition or an anchor; one to any other place inside a schema from
    /// elsewhere makes the whole schema unusable.
    fn of(references: &References) -> NoRetrieval {
        let mut kept = json!({UNFETCHED: true, "$defs": {}, "definitions": {}});
        for (node, key) in references
            .from
            .iter()
            .flat_map(|node| REFERENCES.map(|key| (node, key)))
        {
            let Some((_, fragment)) = node[key].as_str().and_then(|to| to.split_once('#')) else {
                continue;
            };
            let named = fragment.strip_prefix('/').and_then(|to| to.split_once('/'));
            let (place, name) = named.unwrap_or(("$defs", fragment));
            if name.is_empty() || name.contains(['/', '%', '~']) {
                continue;
            }
            if let Some(rows) = kept.get_mut(place).and_then(Value::as_object_mut) {
                let row = rows.entry(name).or_insert_with(|| json!({UNFETCHED: true}));
                if named.is_none() {
                    row["$anchor"] = name.into();
                }
            }
        }
        NoRetrieval(kept)
    }
}

impl jsonschema::Retrieve for NoRetrieval {
    fn retrieve(
        &self,
        _: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Ok(self.0.clone())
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

/// A place that no remote schema can name.
fn place() -> String {
    format!("json-schema:///{:032x}", rand::random::<u128>())
}

/// A schema that only applies the one at `target`. The crate checks each schema it builds with a validator that grows, for
/// good, with every new way in which schemas nest; what a remote server sends must not get there.
fn pointing_to(target: &str) -> Value {
    let name = place();
    json!({"$id": name, "id": name, "allOf": [{"$ref": target}]})
}

/// Whether `value` fits `schema`; None when that cannot be decided. The schema comes from a
/// remote server and the validator recurses along its references, so endless ones are refused
/// first and the rest run on a stack sized for the longest path they allow.
#[allow(clippy::result_large_err)] // The error type is the crate's.
pub(super) fn satisfies(schema: &Value, value: &Value) -> Option<bool> {
    // A dialect nobody knows is read as the newest one.
    let known = jsonschema::Draft::default().detect(schema).ok();
    let draft = known.unwrap_or_default();
    let dialect = known.and_then(|_| schema["$schema"].as_str());
    let mut references = References::default();
    references.collect(schema, 1);
    // A part that takes the whole schema's place.
    let replaces = |part: &&Value| {
        let key = match draft {
            jsonschema::Draft::Draft4 => "id",
            _ => "$id",
        };
        matches!(part[key].as_str(), Some("" | "#")) && !std::ptr::eq(*part, schema)
    };
    if references.resources.iter().any(replaces) || references.endless(schema) {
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
        let rules = jsonschema::options().with_draft(draft);
        let rules = rules.build(&pointing_to(dialect.unwrap_or(DIALECT)));
        if !rules.ok()?.is_valid(schema) {
            return None;
        }
        let needed = Arc::new(AtomicBool::new(false));
        let missing = needed.clone();
        let mut options = jsonschema::options()
            .with_draft(draft)
            .should_validate_formats(false)
            .with_retriever(NoRetrieval::of(&references))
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
            .with_keyword(UNFETCHED, move |_, _, _| {
                let missing = missing.clone();
                Ok(Rule::new(move |_| {
                    missing.store(true, Ordering::Relaxed);
                    false
                }))
            });
        if draft == jsonschema::Draft::Draft202012 {
            // Not a keyword of this dialect.
            options = options.with_keyword("dependencies", |_, _, _| Ok(Rule::new(|_| true)));
        }
        let root = place();
        let options = options.with_resource(&*root, draft.create_resource(schema.clone()));
        let validator = options.build(&pointing_to(&root)).ok()?;
        let valid = validator.is_valid(value);
        (!needed.load(Ordering::Relaxed)).then_some(valid)
    })
}

/// Runs `work` on a thread of its own with that much stack; None also when it panics.
pub(super) fn on_stack<T: Send>(
    stack: usize,
    work: impl FnOnce() -> Option<T> + Send,
) -> Option<T> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(stack)
            .spawn_scoped(scope, work)
            .ok()?
            .join()
            .ok()?
    })
}

/// The MCP client reads no JSON that nests deeper than this, the innermost value counted.
pub(super) const NESTING: usize = 201;
/// Stack the validator needs for one level of schema nesting.
const LEVEL_STACK: usize = 8 << 10;
pub(super) const LEAST_STACK: usize = 16 << 20;
const MOST_STACK: usize = 1 << 30;

pub(super) fn depth(value: &Value) -> usize {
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

    /// The schemas that `node` applies to the same value it is itself applied to; with `inner` all that it holds.
    fn applied(&self, root: &'a Value, node: &'a Value, inner: bool) -> Vec<&'a Value> {
        let mut applied: Vec<&Value> = match node {
            Value::Array(items) if inner => items.iter().collect(),
            Value::Object(fields) if inner => fields.values().collect(),
            _ => Vec::new(),
        };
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

    /// Whether references can lead back to where they started without going into the value. Where a schema asks for what
    /// is unevaluated, the validator follows dynamic ones into the schemas of inner values as well.
    fn endless(&self, root: &'a Value) -> bool {
        let mut dynamic = self.from.clone();
        dynamic.retain(|node| self.unevaluated && node["$dynamicRef"].is_string());
        self.circles(root, &self.from, false) || self.circles(root, &dynamic, true)
    }

    fn circles(&self, root: &'a Value, starts: &[&'a Value], inner: bool) -> bool {
        // true while the schema is on the current path
        let mut seen: HashMap<*const Value, bool> = HashMap::new();
        for start in starts {
            if seen.contains_key(&std::ptr::from_ref(*start)) {
                continue;
            }
            seen.insert(*start, true);
            let mut path = vec![(*start, self.applied(root, start, inner))];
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
                        path.push((next, self.applied(root, next, inner)));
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

#[derive(Default)]
struct Catalog {
    tools: Vec<Declared>,
    by_alias: HashMap<String, usize>,
    by_identity: HashMap<(Option<String>, String), usize>,
    limits: Limits,
}

/// One request's tools under flat engine names, and the way back to the caller's names.
pub struct ClientToolProjection {
    /// The request to send to the engine: a copy with tools, tool_choice and history renamed.
    pub body: Value,
    catalog: Catalog,
}

impl ClientToolProjection {
    /// The outer Err means that the work broke down, not that the request is at fault.
    pub fn project<'a>(
        app: &'a Arc<App>,
        body: &'a Value,
    ) -> BoxFuture<'a, Result<Result<Self, ClientToolSchemaError>, JoinError>> {
        Box::pin(async move {
            let (owner, whole) = (app.clone(), body.clone());
            // May be slow for a large request.
            let made = tokio::task::spawn_blocking(move || Self::unchecked(&owner, whole)).await?;
            let (projection, grammars) = match made {
                Ok(made) => made,
                Err(why) => return Ok(Err(why)),
            };
            let limits = projection.catalog.limits;
            let why = match grammar_check::check(grammars, limits).await {
                Verdict::Ok => {
                    let owner = app.clone();
                    let logged = move || {
                        projection.log_inventory(&owner);
                        Ok(projection)
                    };
                    return tokio::task::spawn_blocking(logged).await;
                }
                Verdict::Grammar => {
                    "custom grammar is invalid, unsupported or exceeds parser limits"
                }
                Verdict::Input => "history custom input does not satisfy its declared format",
            };
            Ok(refuse(why))
        })
    }

    fn log_inventory(&self, app: &App) {
        let auto = "auto".into();
        let choice = self.body.get("tool_choice").unwrap_or(&auto);
        let logged = app.part::<LoggedInventories>();
        if let Some(record) = logged.record(&self.catalog.tools, choice) {
            crate::info!("Client tool projection inventory: {record}");
        }
    }

    /// The projection, and the request's grammars with the history's inputs, still to be checked.
    fn unchecked(
        app: &App,
        mut body: Value,
    ) -> Result<(Self, Vec<Grammar>), ClientToolSchemaError> {
        let mut catalog = Catalog {
            limits: Limits::of(app),
            ..Default::default()
        };
        let mut bytes_left = catalog.limits.bytes;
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
                flat.push(catalog.declare(tool, None, &mut bytes_left, || {
                    format!("tools[{index}].type")
                })?);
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
                    &mut bytes_left,
                    || format!("tools[{index}].tools[{at}].type"),
                )?);
            }
        }
        body["tools"] = flat.into();
        if let Some(choice) = body.get_mut("tool_choice") {
            *choice = catalog.choice(choice)?;
        }
        let mut inputs = HashMap::new();
        match body.get_mut("messages") {
            Some(Value::Array(messages)) => {
                for message in messages {
                    catalog.rename_history(message, &mut inputs)?;
                }
            }
            Some(other) if py::truthy(other) => return refuse("messages must contain objects"),
            _ => {}
        }
        let grammars = catalog.tools.iter().filter_map(|tool| {
            Some(Grammar {
                inputs: inputs.remove(&tool.alias).unwrap_or_default(),
                ..tool.grammar.clone()?
            })
        });
        let grammars = grammars.collect();
        Ok((Self { body, catalog }, grammars))
    }

    /// A whole chat completion with the caller's tool names.
    pub fn restore_completion<'a>(
        &'a self,
        response: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ClientToolResponseError>> {
        Box::pin(self.restore_all(response))
    }

    async fn restore_all(&self, response: &Value) -> Result<Value, ClientToolResponseError> {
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
            let mut restored = Vec::with_capacity(calls.len());
            for call in calls {
                restored.push(self.catalog.restore_call(call).await?);
            }
            if restored.iter().any(|call| call["type"] == "custom")
                && choice["finish_reason"] != "tool_calls"
            {
                return bad_reply("engine did not acknowledge completion of its custom tool call");
            }
            choice["message"]["tool_calls"] = restored.into();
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
        bytes_left: &mut u64,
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
            grammar = custom_grammar(format, bytes_left)?;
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

    /// Puts the engine's names on the tool calls of an earlier message. `inputs` collects by alias what grammars
    /// must still accept.
    fn rename_history(
        &self,
        message: &mut Value,
        inputs: &mut HashMap<String, Vec<String>>,
    ) -> Result<(), ClientToolSchemaError> {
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
            let Some(input) = payload.get("input").and_then(Value::as_str) else {
                return refuse("history custom input does not satisfy its declared format");
            };
            if tool.grammar.is_some() {
                let held = inputs.entry(tool.alias.clone()).or_default();
                held.push(input.to_string());
            }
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
    async fn restore_call(&self, call: &Value) -> Result<Value, ClientToolResponseError> {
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
            let input = self.custom_input(tool, &function["arguments"]).await?;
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

    /// What the engine wrote for a custom tool, if the tool's format allows it.
    async fn custom_input(
        &self,
        tool: &Declared,
        arguments: &Value,
    ) -> Result<String, ClientToolResponseError> {
        let wrong = || bad_reply("engine custom input does not satisfy its declared format");
        let parsed = arguments
            .as_str()
            // A JSON array would also deserialize into the struct.
            .filter(|text| text.trim_start().starts_with('{'))
            .and_then(|text| serde_json::from_str::<CustomArguments>(text).ok());
        let Some(CustomArguments { input }) = parsed else {
            return wrong();
        };
        if let Some(grammar) = &tool.grammar {
            let grammar = Grammar {
                inputs: vec![input.clone()],
                ..grammar.clone()
            };
            if grammar_check::check(vec![grammar], self.limits).await != Verdict::Ok {
                return wrong();
            }
        }
        Ok(input)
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

/// The grammar a custom tool's format declares, not yet compiled; None for plain text.
fn custom_grammar(
    format: &Value,
    bytes_left: &mut u64,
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
    let Some(left) = bytes_left.checked_sub(definition.len() as u64) else {
        return refuse("custom grammars exceed the size limit");
    };
    *bytes_left = left;
    Ok(Some(Grammar {
        syntax: syntax.into(),
        definition: definition.into(),
        inputs: Vec::new(),
    }))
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
    async fn restore_chunk(&mut self, mut chunk: Value) -> Result<Value, ClientToolStreamError> {
        match chunk.get_mut("choices") {
            Some(Value::Array(choices)) => {
                for choice in choices {
                    self.restore_choice(choice).await?;
                }
            }
            Some(other) if py::truthy(other) => return malformed(),
            _ => {}
        }
        Ok(chunk)
    }

    async fn restore_choice(&mut self, choice: &mut Value) -> Result<(), ClientToolStreamError> {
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
            ready.extend(self.add(at, call).await?);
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
                ready.push(self.catalog.restore_call(&call).await?);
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
    async fn add(
        &mut self,
        choice: Index,
        call: &Value,
    ) -> Result<Option<Value>, ClientToolStreamError> {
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
        Ok(Some(self.catalog.restore_call(&call).await?))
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
        let mut chunk = self.calls.restore_chunk(chunk).await?;
        chunk["model"] = self.model.as_str().into();
        Ok(Some(format!("data: {}\n\n", py::dumps(&chunk))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIND: &str = "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a";
    const EDIT: &str = "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0";
    const BAD_INPUT: &str = "engine custom input does not satisfy its declared format";
    const BAD_HISTORY: &str = "history custom input does not satisfy its declared format";
    const BAD_GRAMMAR: &str = "custom grammar is invalid, unsupported or exceeds parser limits";
    const TOO_LARGE: &str = "custom grammars exceed the size limit";
    const LINES: &str = "start: line+ X\nline: /[é雪]+/ \"\\n\"\nX: \"x\"i";

    #[test]
    fn mcp_tools_and_their_arguments() {
        let empty = json!({"type": "object", "properties": {}, "required": [], "additionalProperties": false});
        let named = json!({"type": "object", "properties": {"name": {"type": ["string", "null"]}},
            "required": ["name"], "additionalProperties": false});
        let (mut deep, mut strict) = (json!({"type": "string"}), json!({"type": "string"}));
        for level in 0..15 {
            let (next, flag) = (format!("level_{level}"), format!("optional_flag_{level}"));
            deep = json!({"type": "object", "properties": {&next: deep, &flag: {"type": "boolean"}}, "required": [&next]});
            strict = json!({"type": "object", "properties": {&next: strict, &flag: {"type": ["boolean", "null"]}},
                "required": [&next, &flag], "additionalProperties": false});
        }
        for (case, schema, expected) in [
            ("15 levels", deep.clone(), strict.clone()),
            ("empty", json!({}), empty.clone()),
            ("null", json!(null), empty.clone()),
            ("list", json!([]), empty.clone()),
            ("text", json!("nope"), empty.clone()),
            ("number", json!(7), empty.clone()),
            (
                "malformed properties and required",
                json!({"type": "object", "properties": "nope", "required": "nope"}),
                empty.clone(),
            ),
            (
                "optional, typeless and broken properties, nested in an array",
                json!({"properties": {
                    "a": {"type": "string", "enum": ["x"]},
                    "b": {"description": "no type"},
                    "c": "garbage",
                    "d": {"type": "array", "items": {"properties": {"e": {"type": ["integer", "null"]}}}},
                }, "required": ["a"]}),
                json!({"properties": {
                    "a": {"type": "string", "enum": ["x"]},
                    "b": {"description": "no type", "type": ["object", "null"], "properties": {},
                        "required": [], "additionalProperties": false},
                    "c": {"type": ["string", "null"]},
                    "d": {"type": ["array", "null"], "items": {"type": "object",
                        "properties": {"e": {"type": ["integer", "null"]}},
                        "required": ["e"], "additionalProperties": false}},
                }, "required": ["a", "b", "c", "d"], "type": "object", "additionalProperties": false}),
            ),
            (
                "null is added once, to types and to enums",
                json!({"properties": {
                    "a": {"type": "string", "enum": ["x"]},
                    "b": {"type": ["string", "null"], "enum": ["x", null]},
                    "c": {"type": ["string", "integer"]}}}),
                json!({"properties": {
                    "a": {"type": ["string", "null"], "enum": ["x", null]},
                    "b": {"type": ["string", "null"], "enum": ["x", null]},
                    "c": {"type": ["string", "integer", "null"]}},
                    "required": ["a", "b", "c"], "type": "object", "additionalProperties": false}),
            ),
            (
                "required nullable object and array",
                json!({"properties": {
                    "obj": {"type": ["object", "null"], "properties": {"name": {"type": "string"}}},
                    "arr": {"type": ["array", "null"],
                        "items": {"type": "object", "properties": {"name": {"type": "string"}}}}},
                    "required": ["obj", "arr"]}),
                json!({"properties": {
                    "obj": {"type": ["object", "null"], "properties": named["properties"],
                        "required": ["name"], "additionalProperties": false},
                    "arr": {"type": ["array", "null"], "items": named}},
                    "required": ["obj", "arr"], "type": "object", "additionalProperties": false}),
            ),
            (
                "array at the root",
                json!({"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}}}}),
                json!({"type": "array", "items": named}),
            ),
            (
                "array without an item schema",
                json!({"type": "array", "items": "nope"}),
                json!({"type": "array", "items": "nope"}),
            ),
        ] {
            assert_eq!(make_schema_strict(&schema), expected, "{case}");
        }

        let tool = |name: &str, description: &str, parameters: &Value, server: Option<&str>| {
            let mut tool = json!({"type": "function", "function": {"name": name,
                "description": description, "strict": true, "parameters": parameters}});
            if let Some(server) = server {
                tool["x-mios-mcp-server"] = json!(server);
            }
            tool
        };
        let declared = json!({"properties": {"name": {"type": "string"}}});
        let by_name = |name: &str| json!({ "name": name });
        let cached = json!({"_mios_openai_projection": ["k", "{\"cached\":true}"]});
        let info = json!({"description": "d", "server_id": "fs", "inputSchema": declared});
        for (case, got, expected) in [
            (
                "described",
                convert_mcp_to_openai_schema(
                    &json!({"name": "read", "description": "d", "inputSchema": declared}),
                    "",
                ),
                tool("read", "d", &named, None),
            ),
            (
                "15 levels",
                convert_mcp_to_openai_schema(
                    &json!({"name": "deep_nested_tool", "description": "d", "inputSchema": deep}),
                    "test_srv",
                ),
                tool(
                    "mcp.test_srv.deep_nested_tool",
                    "d",
                    &strict,
                    Some("test_srv"),
                ),
            ),
            (
                "named after its server",
                convert_mcp_to_openai_schema(&by_name(" read "), "fs"),
                tool("mcp.fs.read", "MCP tool mcp.fs.read", &empty, Some("fs")),
            ),
            (
                "already named after it",
                convert_mcp_to_openai_schema(&by_name("mcp.fs.read"), "fs"),
                tool("mcp.fs.read", "MCP tool mcp.fs.read", &empty, Some("fs")),
            ),
            (
                "named after another",
                convert_mcp_to_openai_schema(&by_name("mcp.other.read"), "fs"),
                tool(
                    "mcp.other.read",
                    "MCP tool mcp.other.read",
                    &empty,
                    Some("fs"),
                ),
            ),
            (
                "no server",
                convert_mcp_to_openai_schema(&by_name("read"), ""),
                tool("read", "MCP tool read", &empty, None),
            ),
            (
                "its own server_id annotates and does not rename",
                convert_mcp_to_openai_schema(&json!({"name": "read", "server_id": "fs"}), ""),
                tool("read", "MCP tool read", &empty, Some("fs")),
            ),
            (
                "registry entry",
                mcp_tool_to_openai_tool("read", &info),
                tool("mcp.fs.read", "d", &named, Some("fs")),
            ),
            (
                "registry entry without a description",
                mcp_tool_to_openai_tool("k", &json!({"server_id": "fs"})),
                tool("mcp.fs.k", "MCP tool mcp.fs.k", &empty, Some("fs")),
            ),
            (
                "stored projection",
                mcp_tool_to_openai_tool("k", &cached),
                json!({"cached": true}),
            ),
            (
                "stored projection of another key",
                mcp_tool_to_openai_tool("other", &cached),
                tool("other", "MCP tool other", &empty, None),
            ),
        ] {
            assert_eq!(got, expected, "{case}");
        }

        const VIOLATED: Option<&str> = Some("MCP arguments violate the admitted input schema");
        const UNDECIDED: Option<&str> = Some("MCP input contract could not be validated");
        const NO_OBJECTS: Option<&str> = Some("MCP input schema and arguments must be objects");
        let schema = json!({"type": "object", "required": ["need"], "additionalProperties": false,
            "properties": {"need": {"type": "string"}, "plain": {"type": "integer"},
                "open": {"type": ["integer", "null"]}}});
        let given = json!({"need": "x", "plain": null, "open": null});
        assert_eq!(
            canonical_mcp_arguments(&schema, &given, true),
            Ok(json!({"need": "x", "open": null})),
            "nulls a model wrote for absent arguments"
        );
        let mut chain = json!({"properties": {"x": {"$ref": "#/$defs/0"}}, "$defs": {"2000": {"type": "integer"}}});
        for at in 0..2000 {
            chain["$defs"][at.to_string()] = json!({"$ref": format!("#/$defs/{}", at + 1)});
        }
        let tree =
            json!({"properties": {"v": {"type": "integer"}, "kids": {"items": {"$ref": "#"}}}});
        let kids = |v: Value| json!({"kids": [{"v": 1, "kids": [{"v": v}]}]});
        let one = || json!({"x": 1});
        let nested = |levels: usize, keys: &[&str]| {
            let wrap = |inner, at: usize| json!({ keys[at % keys.len()]: inner });
            (0..levels).rev().fold(json!({"type": "integer"}), wrap)
        };
        let x =
            |rule: Value, given: Value| (json!({"properties": {"x": rule}}), json!({"x": given}));
        for ((schema, given), refusal) in [
            ((schema, given.clone()), VIOLATED),
            ((json!(null), given.clone()), NO_OBJECTS),
            ((json!({}), json!([])), NO_OBJECTS),
            (
                (
                    json!({"$schema": "http://json-schema.org/draft-07/schema#"}),
                    given.clone(),
                ),
                Some("Unsupported MCP input schema dialect"),
            ),
            ((json!({"type": "wat"}), given.clone()), UNDECIDED),
            (
                (json!({"$ref": "http://127.0.0.1:9/schema"}), given),
                UNDECIDED,
            ),
            // References that lead back to themselves would run the validator for ever.
            ((json!({"$ref": "#"}), one()), UNDECIDED),
            ((json!({"allOf": [{"$ref": "#"}]}), one()), UNDECIDED),
            (
                (
                    json!({"unevaluatedProperties": false, "anyOf": [{"$ref": "#/any%4Ff/0"}]}),
                    one(),
                ),
                UNDECIDED,
            ),
            (
                (json!({"$anchor": "a", "not": {"$ref": "#a"}}), one()),
                UNDECIDED,
            ),
            (
                (json!({"$id": "http://h/s", "if": {"$ref": "s"}}), one()),
                UNDECIDED,
            ),
            (
                (
                    json!({"$defs": {"a": {"$ref": "#/$defs/b"}, "b": {"$ref": "#/$defs/a"}},
                        "properties": {"x": {"$ref": "#/$defs/a"}}}),
                    one(),
                ),
                UNDECIDED,
            ),
            ((chain, one()), None),
            (
                (
                    json!({"properties": {"x": {"$dynamicRef": "#", "unevaluatedProperties": false}}}),
                    one(),
                ),
                UNDECIDED,
            ),
            // A part may not pass for the whole.
            (
                (
                    json!({"required": ["y"], "$defs": {"a": {"$id": ""}}}),
                    one(),
                ),
                UNDECIDED,
            ),
            (
                (
                    json!({"required": ["y"], "$defs": {"a": {"$id": "json-schema:///"}}}),
                    one(),
                ),
                VIOLATED,
            ),
            ((json!({"default": {"id": ""}}), one()), None),
            (x(nested(190, &["items"]), json!(1)), None),
            (x(nested(190, &["not", "items"]), json!(1)), VIOLATED),
            ((tree.clone(), kids(json!(1))), None),
            ((tree, kids(json!("x"))), VIOLATED),
            // Numbers and patterns are judged as the Python judges them.
            (x(json!({"multipleOf": 0.1}), json!(-1)), None),
            (x(json!({"multipleOf": 0.5}), json!(2.5)), None),
            (x(json!({"multipleOf": 0.5}), json!(-0.7)), VIOLATED),
            (
                x(json!({"multipleOf": 2}), json!(9007199254740993_i64)),
                VIOLATED,
            ),
            (x(json!({"pattern": r"^\w+$"}), json!("é雪")), None),
            (x(json!({"pattern": r"\Aab\Z"}), json!("ab")), None),
            (x(json!({"pattern": "^(?!a)"}), json!("ab")), VIOLATED),
            (x(json!({"pattern": "("}), json!("ab")), UNDECIDED),
            (
                x(json!({"dependencies": {"a": ["b"]}}), json!({"a": 1})),
                None,
            ),
        ] {
            let expected = refusal.map_or(Ok(given.clone()), |why| Err(why.to_owned()));
            let case: String = schema.to_string().chars().take(120).collect();
            assert_eq!(
                canonical_mcp_arguments(&schema, &given, false),
                expected,
                "{case}: {given}"
            );
        }

        // What checking a schema took is given back, however differently the next one nests.
        let resident = || {
            let pages = std::fs::read_to_string("/proc/self/statm").unwrap();
            pages.split(' ').nth(1).unwrap().parse::<usize>().unwrap() / 256
        };
        let before = resident();
        for shape in 0..256 {
            let keys: Vec<_> = (0..8).map(|at| ["not", "items"][shape >> at & 1]).collect();
            canonical_mcp_arguments(&nested(8, &keys), &one(), false).ok();
        }
        let grown = resident().saturating_sub(before);
        assert!(grown < 200, "{grown} MB");
    }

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

    /// The same function in two namespaces, and words that no log may hold.
    fn twins() -> Value {
        let space = |name: &str| {
            json!({"type": "namespace", "name": name, "description": format!("{name} tools"), "tools": [
                {"type": "function", "name": "search", "description": "PRIVATE_DESCRIPTION", "strict": false,
                 "parameters": {"type": "object", "required": ["q"],
                    "properties": {"q": {"type": "string"}, "PRIVATE_FIELD": {"type": "string"}}}}]})
        };
        json!({"tools": [space("alpha"), space("beta")], "headers": {"Authorization": "PRIVATE_HEADER"},
            "messages": [{"role": "user", "content": "PRIVATE_PROMPT"}]})
    }

    /// A function and a custom tool of one name.
    fn mixed() -> Value {
        json!({"tools": [
            {"type": "namespace", "name": "alpha", "tools": [{"type": "function", "name": "transform",
                "parameters": {"type": "object", "properties": {}}}]},
            {"type": "namespace", "name": "beta", "tools": [
                {"type": "custom", "name": "transform", "description": "Transform caller text"}]}],
        "tool_choice": {"type": "custom", "name": "transform", "namespace": "beta"},
        "messages": [
            {"role": "assistant", "tool_calls": [{"id": "previous", "type": "custom", "namespace": "beta",
                "custom": {"name": "transform", "input": "line one\n雪 \"quoted\" \\ text"}}]},
            {"role": "tool", "tool_call_id": "previous", "content": "caller result"}]})
    }

    fn functions(names: &[String]) -> Value {
        let tools = names.iter().map(|name| {
            json!({"type": "function", "name": name, "description": "Declared caller operation",
                "parameters": {"type": "object", "properties": {}}})
        });
        tools.collect()
    }

    /// `body` with `value` at `path`, whose last step may be new.
    fn with(mut body: Value, path: &str, value: Value) -> Value {
        if let Some(old) = body.pointer_mut(path) {
            *old = value;
        } else {
            let (parent, key) = path.rsplit_once('/').unwrap();
            body.pointer_mut(parent).unwrap()[key] = value;
        }
        body
    }

    fn with_format(format: Value) -> Value {
        let body = with(request(), "/tools/1/custom/format", format);
        with(body, "/messages", json!([]))
    }

    fn regexes(definitions: &[&str]) -> Value {
        let tools = definitions.iter().enumerate().map(|(n, definition)| {
            json!({"type": "custom", "name": format!("t{n}"),
                "format": {"type": "grammar", "syntax": "regex", "definition": definition}})
        });
        json!({ "tools": tools.collect::<Vec<_>>() })
    }

    async fn project(
        toml: &str,
        body: &Value,
    ) -> Result<ClientToolProjection, ClientToolSchemaError> {
        let app = App::for_test(toml, &[]);
        ClientToolProjection::project(&app, body).await.unwrap()
    }

    /// What must hold for every accepted request: names the engine can take, and the way back to the caller's.
    /// `picked` are the tools its tool_choice means.
    async fn check_projection(case: &str, body: &Value, picked: &[usize]) {
        let app = App::for_test("", &[]);
        let projection = ClientToolProjection::project(&app, body)
            .await
            .unwrap()
            .unwrap();
        let mut declared = Vec::new();
        for tool in body["tools"].as_array().unwrap() {
            match tool["tools"].as_array() {
                Some(children) => {
                    declared.extend(children.iter().map(|child| (tool["name"].clone(), child)))
                }
                None => declared.push((Value::Null, tool)),
            }
        }
        let sent = projection.body["tools"].as_array().unwrap();
        assert_eq!(sent.len(), declared.len(), "{case}");
        let mut aliases = Vec::new();
        for ((namespace, tool), sent) in declared.iter().zip(sent) {
            let kind = tool["type"].as_str().unwrap();
            let tool = tool.get(kind).unwrap_or(tool);
            let (name, function) = (tool["name"].as_str().unwrap(), &sent["function"]);
            assert_eq!(sent["type"], "function", "{case}: {name}");
            let alias = function["name"].as_str().unwrap();
            let leaf: String = name.rsplit("__").next().unwrap().chars().take(21).collect();
            let hash = alias.strip_prefix(&format!("mios_tool_{}_", leaf.replace('.', "_")));
            let hash = hash.unwrap_or_else(|| panic!("{case}: {name} became {alias}"));
            assert!(
                hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
                "{case}: {alias}"
            );
            assert!(
                alias.len() <= 64 && !aliases.contains(&alias),
                "{case}: {alias}"
            );
            aliases.push(alias);

            let identity = function["description"]
                .as_str()
                .unwrap()
                .lines()
                .next()
                .unwrap();
            let identity = identity.strip_prefix("Caller tool ").unwrap();
            let identity: Value = serde_json::from_str(identity).unwrap();
            assert_eq!(
                identity,
                json!({"namespace": namespace, "name": name}),
                "{case}"
            );
            let arguments = r#"{"input": "雪 \"q\" \\\n"}"#;
            let mut own = if kind == "custom" {
                assert_eq!(
                    (&function["strict"], &function["parameters"]["required"]),
                    (&json!(true), &json!(["input"])),
                    "{case}: {name}"
                );
                json!({"id": "own", "type": "custom", "custom": {"name": name, "input": "雪 \"q\" \\\n"}})
            } else {
                for key in ["parameters", "strict"] {
                    let default = json!({"type": "object", "properties": {}});
                    let default = (key == "parameters").then_some(&default);
                    assert_eq!(
                        function.get(key),
                        tool.get(key).or(default),
                        "{case}: {name}"
                    );
                }
                json!({"id": "own", "type": "function", "function": {"name": name, "arguments": arguments}})
            };
            if !namespace.is_null() {
                own["namespace"] = namespace.clone();
            }
            let call = json!({"id": "own", "type": "function", "function": {"name": alias, "arguments": arguments}});
            assert_eq!(
                projection.catalog.restore_call(&call).await,
                Ok(own),
                "{case}: {name}"
            );
        }

        let choice = picked
            .iter()
            .map(|at| json!({"type": "function", "function": {"name": aliases[*at]}}));
        let choice: Vec<Value> = choice.collect();
        let expected = body.get("tool_choice").map(|own| match own["type"].as_str() {
            Some("allowed_tools") => {
                json!({"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": choice}})
            }
            _ => choice[0].clone(),
        });
        assert_eq!(
            projection.body.get("tool_choice"),
            expected.as_ref(),
            "{case}"
        );
        let messages = |body: &Value| body["messages"].as_array().cloned().unwrap_or_default();
        let mut sent = messages(&projection.body);
        for message in &mut sent {
            for call in message["tool_calls"].as_array().into_iter().flatten() {
                assert_eq!(
                    (&call["type"], call.get("namespace")),
                    (&json!("function"), None),
                    "{case}"
                );
            }
            if message.get("tool_calls").is_some() {
                let reply =
                    json!({"choices": [{"finish_reason": "tool_calls", "message": message}]});
                let restored = projection.restore_completion(&reply).await.unwrap();
                *message = restored["choices"][0]["message"].clone();
            }
        }
        assert_eq!(sent, messages(body), "{case}");

        // The names are the same the next time, and the catalog is logged once: without a choice, as "auto".
        let again = ClientToolProjection::project(&app, body)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.body, projection.body, "{case}");
        let logged = app.part::<LoggedInventories>();
        let choice = expected.unwrap_or(json!("auto"));
        assert_eq!(
            logged.record(&projection.catalog.tools, &choice),
            None,
            "{case}"
        );
        assert_eq!(logged.0.lock().unwrap().len(), 1, "{case}");
        let record = LoggedInventories::default()
            .record(&projection.catalog.tools, &choice)
            .unwrap();
        assert!(!record.contains("PRIVATE_"), "{case}: {record}");
        let record: Value = serde_json::from_str(&record).unwrap();
        for (tool, alias) in record["identity_map"]
            .as_array()
            .unwrap()
            .iter()
            .zip(&aliases)
        {
            assert_eq!(
                (&tool["engine_alias"], &tool["engine_offered"]),
                (&json!(alias), &json!(true)),
                "{case}"
            );
        }
    }

    #[tokio::test]
    async fn a_callers_tools_go_out_flat_and_come_back() {
        if std::env::var_os(LOG_ONLY).is_some() {
            let app = App::for_test("", &[]);
            for _ in 0..2 {
                let made = ClientToolProjection::project(&app, &twins()).await;
                made.unwrap().unwrap();
            }
            return;
        }
        // Alone, for it counts this thread's children.
        check_children().await;
        tokio::join!(check_requests(), check_replies(), check_log());
    }

    /// One child checks all grammars of a request and all inputs of its history.
    async fn check_children() {
        let mut asked = regexes(&["x[0-9]+"; 3]);
        let calls = (0..30).map(|n| {
            json!({"type": "custom", "custom": {"name": format!("t{}", n % 3), "input": format!("x{n}")}})
        });
        asked["messages"] = json!([{"role": "assistant", "tool_calls": calls.collect::<Vec<_>>()}]);
        let mut wrong = asked.clone();
        wrong["messages"][0]["tool_calls"][17]["custom"]["input"] = "y".into();
        let unmatched = "history custom input does not satisfy its declared format";
        for (case, body, children, expected) in [
            ("three grammars", asked, 1, None),
            ("a wrong input", wrong, 1, Some(unmatched)),
            (
                "no grammar",
                json!({"tools": [{"type": "custom", "name": "t"}]}),
                0,
                None,
            ),
        ] {
            let before = grammar_check::STARTED.get();
            let refused = project("", &body).await.err();
            assert_eq!(
                refused.map(|why| why.message).as_deref(),
                expected,
                "{case}"
            );
            assert_eq!(grammar_check::STARTED.get() - before, children, "{case}");
        }
    }

    /// Set for the process whose log `check_log` reads.
    const LOG_ONLY: &str = "MIOS_TEST_PROJECTION_LOG";

    /// The log goes to standard output, so a second process of this test projects one catalog twice.
    async fn check_log() {
        let done = tokio::process::Command::new("/proc/self/exe")
            .args(["--exact", "--nocapture"])
            .arg("transport::mcp_schema::tests::a_callers_tools_go_out_flat_and_come_back")
            .env(LOG_ONLY, "1")
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(done.status.success(), "{done:?}");
        let text = String::from_utf8(done.stdout).unwrap();
        let logged = text
            .lines()
            .filter_map(|line| line.split_once(" INFO Client tool projection inventory: "));
        let logged: Vec<&str> = logged.map(|(_, record)| record).collect();
        let tools = project("", &twins()).await.unwrap().catalog.tools;
        let record = LoggedInventories::default().record(&tools, &json!("auto"));
        assert_eq!(logged, [record.unwrap()], "logged once");
        assert!(!text.contains("PRIVATE_"), "{text}");
    }

    async fn check_requests() {
        let projection = project("", &request()).await.unwrap();
        assert_eq!(
            py::dumps_utf8(&projection.body),
            r#"{"tools": [{"type": "function", "function": {"strict": false, "parameters": {"type": "object", "properties": {"q": {"type": "string"}}, "required": ["q"]}, "name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a", "description": "Caller tool {\"namespace\": \"alpha\", \"name\": \"find.it\"}\nalpha: ctx\nfind.it"}}, {"type": "function", "function": {"name": "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0", "description": "Caller tool {\"namespace\": null, \"name\": \"mcp__x__edit\"}\nEdit é\nThe input must satisfy this custom format: {\"type\": \"text\"}", "strict": true, "parameters": {"type": "object", "properties": {"input": {"type": "string"}}, "required": ["input"], "additionalProperties": false}}}], "tool_choice": {"type": "allowed_tools", "allowed_tools": {"mode": "required", "tools": [{"type": "function", "function": {"name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a"}}]}}, "messages": [{"role": "assistant", "tool_calls": [{"id": "c", "type": "function", "function": {"name": "mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0", "arguments": "{\"input\": \"雪 \\\"q\\\"\\n\"}"}}, {"id": "d", "type": "function", "function": {"name": "mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a", "arguments": "{}"}}]}]}"#
        );
        assert_eq!(
            LoggedInventories::default()
                .record(&projection.catalog.tools, &projection.body["tool_choice"])
                .unwrap(),
            r#"{"fingerprint":"8cd5ef7bef5f8ef391f9041fb7493bb73240bd58feea115041db3c2b11461cf7","declared_count":2,"engine_offered_count":2,"tool_choice":{"type":"allowed_tools","allowed_tools":{"mode":"required","tools":[{"type":"function","function":{"name":"mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a"}}]}},"identity_map":[{"namespace":"alpha","namespace_truncated":false,"name":"find.it","engine_alias":"mios_tool_find_it_1ea5ddc0d2a817beda5dd336faa5746a","engine_offered":true},{"namespace":null,"namespace_truncated":false,"name":"mcp__x__edit","engine_alias":"mios_tool_edit_5da5d0e226bce811a374f0c153a2b3b0","engine_offered":true}],"truncated":false}"#
        );

        let space = |name: &str, tools: Value| json!({"tools": [{"type": "namespace", "name": name, "tools": tools}]});
        let long = |end: &str| "x".repeat(127) + end;
        let own = ["register_session", "lookup.item", "lookup_item"].map(String::from);
        let own = functions(&[&own[..], &[long("a"), long("b")]].concat());
        let qualified = functions(
            &[
                "mcp__mios_control__mios_agent_register",
                "mcp__mios_control__mios_agent_receive",
                "mcp__mios_control__mios_agent_list",
                "mcp__other_control__mios_agent_list",
            ]
            .map(String::from),
        );
        let many: Vec<_> = (0..257).map(|n| format!("verb_{n}")).collect();
        let many = space(&"n".repeat(200), functions(&many));
        let history = json!([
            {"role": "user", "content": "find it"},
            {"role": "assistant", "tool_calls": [{"id": "call_a", "type": "function", "namespace": "alpha",
                "function": {"name": "search", "arguments": "{\"q\":\"a\"}"}}]},
            {"role": "tool", "tool_call_id": "call_a", "content": "result"}]);
        let beta = json!({"type": "function", "function": {"name": "search", "namespace": "beta"}});
        let allowed = json!({"type": "allowed_tools", "allowed_tools": {"mode": "required",
            "tools": [{"type": "function", "function": {"name": "beta.search"}}]}});
        let flat = json!({"tools": [{"type": "custom", "custom": {"name": "transform", "format": {"type": "text"}}}],
            "tool_choice": {"type": "allowed_tools", "mode": "required",
                "tools": [{"type": "custom", "name": "transform"}]}, "messages": []});
        for (case, body, picked) in [
            ("namespace and custom", request(), vec![0]),
            ("one name in two namespaces", twins(), vec![]),
            (
                "chosen by namespace, with history",
                with(with(twins(), "/tool_choice", beta), "/messages", history),
                vec![1],
            ),
            (
                "chosen by qualified name",
                with(twins(), "/tool_choice", allowed),
                vec![1],
            ),
            (
                "names of any shape",
                space("remote \"quoted\"", own),
                vec![],
            ),
            ("qualified names", json!({"tools": qualified}), vec![]),
            (
                "qualified names in a namespace",
                space("controller", qualified),
                vec![],
            ),
            ("a function and a custom tool of one name", mixed(), vec![1]),
            ("a flat custom tool", flat, vec![0]),
            ("many tools in a long namespace", many.clone(), vec![]),
        ] {
            check_projection(case, &body, &picked).await;
        }
        let many = project("", &many).await.unwrap().catalog.tools;
        let record = LoggedInventories::default()
            .record(&many, &json!("auto"))
            .unwrap();
        let record: Value = serde_json::from_str(&record).unwrap();
        let logged = record["identity_map"].as_array().unwrap();
        assert_eq!(
            json!([
                record["declared_count"],
                record["truncated"],
                logged.len(),
                logged[0]["namespace"],
                logged[0]["namespace_truncated"]
            ]),
            json!([257, true, 256, "n".repeat(128), true]),
            "the log is bounded"
        );

        // All grammars and earlier inputs of a request go to one check; plain text needs none, not even a child, which
        // could not start in so little memory.
        let text = with(mixed(), "/tools/1/tools/0/format", json!({"type": "text"}));
        let refused = project("[agent_pipe]\nclient_grammar_memory_mb = 1", &text).await;
        assert_eq!(refused.err(), None, "plain text starts no child");
        let calls = (0..30).map(|n| {
            json!({"type": "custom", "custom": {"name": format!("t{}", n % 3), "input": format!("x{n}")}})
        });
        let messages = json!([{"role": "assistant", "tool_calls": calls.collect::<Vec<_>>()}]);
        let thirty = with(regexes(&["x[0-9]+"; 3]), "/messages", messages);
        let app = App::for_test("", &[]);
        for (case, body, expected) in [
            ("three grammars", &thirty, vec![10; 3]),
            ("plain text", &mixed(), vec![]),
        ] {
            let (_, grammars) = ClientToolProjection::unchecked(&app, body.clone()).unwrap();
            let inputs: Vec<_> = grammars
                .iter()
                .map(|grammar| grammar.inputs.len())
                .collect();
            assert_eq!(inputs, expected, "{case}");
        }
        let lines = json!({"type": "grammar", "grammar": {"syntax": "lark", "definition": LINES}});
        let lines = with(mixed(), "/tools/1/tools/0/format", lines);
        let input = "/messages/0/tool_calls/0/custom/input";
        let fitting = with(lines.clone(), input, json!("é\nx"));
        for (case, body) in [("thirty inputs", &thirty), ("lark lines", &fitting)] {
            let refused = project("", body).await.err();
            assert_eq!(refused, None, "{case} that fit");
        }

        let tool = |tool: Value| json!({ "tools": [tool] });
        let mut refused = Vec::new();
        // Neither the message nor the place quotes more of the request than a well-formed type.
        for (body, param, shown) in [
            (
                tool(json!({"type": "web_search", "name": "private", "secret": "private"})),
                "tools[0].type",
                "web_search",
            ),
            (
                space(
                    "private",
                    json!([{"type": "code_interpreter", "secret": "private"}]),
                ),
                "tools[0].tools[0].type",
                "code_interpreter",
            ),
            (
                tool(json!({"type": "private\nAuthorization: private", "name": "private"})),
                "tools[0].type",
                "<invalid>",
            ),
        ] {
            let message = format!(
                "unsupported caller tool type '{shown}'; this engine accepts function/custom tools"
            );
            refused.push((shown.to_owned(), body, param, message));
        }
        let mut refuse = |body: &Value, path: &str, value: Value, message: &str| {
            let case = format!("{path}: {value}");
            let body = with(body.clone(), path, value);
            refused.push((case, body, "tools", message.to_owned()));
        };
        let named = tool(json!({"type": "function", "name": ""}));
        let long = "x".repeat(129);
        for name in [
            "line\nbreak",
            "semi;colon",
            "space name",
            &long,
            "nonascii-é",
        ] {
            let message = "tool names must be valid OpenAI identifiers";
            refuse(&named, "/tools/0/name", json!(name), message);
            refuse(&twins(), "/tools/0/tools/0/name", json!(name), message);
        }
        for (parameters, message) in [
            (
                json!("bad"),
                "function parameters must be a JSON Schema object",
            ),
            (json!({"type": "wat"}), "invalid JSON Schema type"),
            (
                json!({"properties": []}),
                "JSON Schema properties must be an object",
            ),
            (
                json!({"required": ["zz"]}),
                "JSON Schema required must name declared properties",
            ),
        ] {
            refuse(&twins(), "/tools/0/tools/0/parameters", parameters, message);
        }
        let message = "this engine cannot preserve deferred, asynchronous or programmatic tools";
        refuse(
            &twins(),
            "/tools/0/tools/0/defer_loading",
            json!(true),
            message,
        );
        let custom = mixed()["tools"][1]["tools"][0].clone();
        let twice = json!([custom, {"type": "function", "name": "transform", "parameters": {}}]);
        refuse(
            &mixed(),
            "/tools/1/tools",
            twice,
            "duplicate tool in the same namespace",
        );

        let no_space = "tool must identify its declared namespace";
        let unknown = "unknown namespace or tool";
        let other_kind = "tool_choice type does not match its declaration";
        for (body, kind, name, space, message) in [
            (twins(), "function", "search", None, no_space),
            (twins(), "function", "search", Some("missing"), unknown),
            (
                twins(),
                "namespace",
                "alpha",
                None,
                "tool_choice must target a function or custom tool",
            ),
            (mixed(), "custom", "transform", None, no_space),
            (mixed(), "custom", "transform", Some("alpha"), other_kind),
            (mixed(), "function", "transform", Some("beta"), other_kind),
            (request(), "function", "mcp__x__edit", None, other_kind),
        ] {
            let mut choice = json!({"type": kind, "name": name});
            if let Some(space) = space {
                choice["namespace"] = json!(space);
            }
            refuse(&body, "/tool_choice", choice, message);
        }
        refuse(
            &request(),
            "/messages/0/tool_calls/1/namespace",
            json!("beta"),
            unknown,
        );

        let format = "unsupported custom input format";
        let syntax = "custom grammar requires a supported syntax and nonempty definition";
        for (value, message) in [
            (json!("bad"), "custom format must be an object"),
            (json!({}), format),
            (json!({"type": "text", "definition": "ignored"}), format),
            (
                json!({"type": "grammar", "syntax": "unknown", "definition": "start: x"}),
                syntax,
            ),
            (
                json!({"type": "grammar", "syntax": "regex", "definition": "x", "ignored": true}),
                syntax,
            ),
            (
                json!({"type": "grammar", "syntax": "regex", "definition": "["}),
                BAD_GRAMMAR,
            ),
            (
                json!({"type": "grammar", "syntax": "regex", "definition": "(?=x)x"}),
                BAD_GRAMMAR,
            ),
            (
                json!({"type": "grammar", "syntax": "lark", "definition": "start: missing"}),
                BAD_GRAMMAR,
            ),
        ] {
            refuse(&mixed(), "/tools/1/tools/0/format", value, message);
        }
        refuse(&lines, input, json!("line one"), BAD_HISTORY);
        refuse(
            &thirty,
            "/messages/0/tool_calls/17/custom/input",
            json!("y"),
            BAD_HISTORY,
        );
        for (case, body, param, message) in refused {
            let param = param.to_owned();
            let answer = project("", &body).await.err();
            assert_eq!(
                answer,
                Some(ClientToolSchemaError { message, param }),
                "{case}"
            );
        }
        // Two tools with the same engine name cannot come from a request, short of a hash collision.
        let mut catalog = Catalog::default();
        catalog.by_alias.insert(engine_alias(None, "b"), 0);
        let taken = catalog.declare(
            &json!({"type": "function", "name": "b"}),
            None,
            &mut 0,
            String::new,
        );
        assert_eq!(
            taken.unwrap_err().message,
            "tool projection identity collision"
        );

        let words: Vec<_> = (0..1800_u64)
            .map(|n| format!("{:08x}", (n * 2654435761) & 0xffff_ffff))
            .collect();
        let (nine, eight, half) = ("a".repeat(9000), "b".repeat(8000), "a".repeat(8192));
        let bytes = "client_grammar_max_bytes = 6";
        let mut limits = vec![
            ("wide", "", vec!["a?".repeat(150_000)], Some(TOO_LARGE)),
            (
                "too large together",
                "",
                vec![nine.clone(), nine],
                Some(TOO_LARGE),
            ),
            ("large together", "", vec![eight.clone(), eight], None),
            ("costly", "", vec![r"\w*".repeat(5000)], Some(BAD_GRAMMAR)),
            ("word list", "", vec![words.join("|")], None),
            (
                "six bytes",
                bytes,
                ["é", "雪", "a"].map(String::from).to_vec(),
                None,
            ),
            (
                "seven bytes",
                bytes,
                ["é", "雪", "ab"].map(String::from).to_vec(),
                Some(TOO_LARGE),
            ),
            (
                "little fuel",
                "client_grammar_lexer_fuel = 5000",
                vec![r"\w{1,2000}".into()],
                Some(BAD_GRAMMAR),
            ),
            (
                "little memory",
                "client_grammar_memory_mb = 1",
                vec!["a".into()],
                Some(BAD_GRAMMAR),
            ),
        ];
        // One time limit for all grammars of a request.
        let second = "client_grammar_cpu_seconds = 1";
        for (case, count, expected) in [
            ("one small grammar", 1, None),
            ("16384 small grammars", 16384, Some(BAD_GRAMMAR)),
        ] {
            limits.push((case, second, vec!["a".into(); count], expected));
        }
        // Only a positive whole number is a limit.
        for unset in [
            "client_grammar_max_bytes = 0",
            "client_grammar_max_bytes = -1",
            "client_grammar_max_bytes = true",
            "client_grammar_max_bytes = \"6\"",
            "client_grammar_max_bytes = 6.0",
        ] {
            limits.push(("default size", unset, vec![half.clone(); 2], None));
            limits.push((
                "above it",
                unset,
                vec![half.clone(), half.clone(), "a".into()],
                Some(TOO_LARGE),
            ));
        }
        for (case, setting, definitions, expected) in limits {
            let definitions: Vec<_> = definitions.iter().map(String::as_str).collect();
            let refused = project(&format!("[agent_pipe]\n{setting}"), &regexes(&definitions))
                .await
                .err();
            assert_eq!(
                refused.map(|why| why.message).as_deref(),
                expected,
                "{case}: {setting}"
            );
        }
    }

    type Lines = Vec<Result<String, http::Error>>;

    fn events(chunks: &[Value]) -> Lines {
        let lines = |chunk| [Ok(format!("data: {chunk}")), Ok(String::new())];
        chunks.iter().flat_map(lines).collect()
    }

    fn delta(calls: Value, finish: Value) -> Value {
        json!({"choices": [{"index": 0, "delta": {"tool_calls": calls}, "finish_reason": finish}]})
    }

    /// The tool calls of each frame the caller gets, "none" for a frame without any.
    async fn streamed(
        case: &str,
        body: &Value,
        lines: Lines,
    ) -> Vec<Result<Value, ClientToolStreamError>> {
        let projection = project("", body).await.unwrap();
        let frames =
            projection.restore_sse(Box::pin(futures_util::stream::iter(lines)), "mé".into());
        let calls = frames.map(|frame| {
            frame.map(|text| {
                assert!(text.is_ascii(), "{case}: {text}");
                let data = text
                    .strip_prefix("data: ")
                    .and_then(|data| data.strip_suffix("\n\n"));
                let Ok(frame) = serde_json::from_str::<Value>(data.unwrap()) else {
                    return data.into();
                };
                assert_eq!(frame["model"], "mé", "{case}");
                let calls = frame["choices"][0]["delta"].get("tool_calls");
                calls.cloned().unwrap_or("none".into())
            })
        });
        calls.collect().await
    }

    async fn check_replies() {
        const NO_OUTPUT: &str = "engine returned no assistant output";
        const NO_END: &str = "engine did not acknowledge completion of its custom tool call";
        const UNKNOWN: &str = "engine returned an undeclared function";
        let regex = json!({"type": "grammar", "syntax": "regex", "definition": "hello[0-9]+"});
        let nested = |syntax: &str, definition: &str| json!({"type": "grammar", "grammar": {"syntax": syntax, "definition": definition}});
        let lark =
            json!({"type": "grammar", "syntax": "lark", "definition": "start: \"hello\" /[0-9]+/"});
        let hello: &[(&str, bool)] = &[
            ("hello17", true),
            ("hello", false),
            ("hello17!", false),
            ("nope", false),
        ];
        for (case, format, inputs) in [
            ("lark", lark, hello),
            ("regex", regex, hello),
            ("nested regex", nested("regex", "hello[0-9]+"), hello),
            (
                "lark lines",
                nested("lark", LINES),
                &[("雪\nx", true), ("雪\n", false)],
            ),
        ] {
            let projection = project("", &with_format(format)).await.unwrap();
            for (input, fits) in inputs {
                let arguments = json!({ "input": input }).to_string();
                let calls = json!([{"function": {"name": EDIT, "arguments": arguments}}]);
                let reply = json!({"choices": [{"finish_reason": "tool_calls", "message": {"tool_calls": calls}}]});
                let restored = projection.restore_completion(&reply).await;
                let restored =
                    restored.map(|reply| reply["choices"][0]["message"]["tool_calls"].clone());
                let own =
                    json!([{"type": "custom", "custom": {"name": "mcp__x__edit", "input": input}}]);
                let expected = if *fits {
                    Ok(own)
                } else {
                    Err(ClientToolResponseError(BAD_INPUT.into()))
                };
                assert_eq!(restored, expected, "{case}: {input:?}");
            }
        }

        let calls = |name: &str, arguments: &str| json!({"tool_calls": [{"id": "i", "type": "function", "function": {"name": name, "arguments": arguments}}]});
        let projection = project("", &request()).await.unwrap();
        for (case, finish, message, expected) in [
            (
                "unknown tool",
                "tool_calls",
                calls("unknown", "{}"),
                UNKNOWN,
            ),
            (
                "input twice",
                "tool_calls",
                calls(EDIT, r#"{"input":"one","input":"two"}"#),
                BAD_INPUT,
            ),
            (
                "input not text",
                "tool_calls",
                calls(EDIT, r#"{"input":3}"#),
                BAD_INPUT,
            ),
            ("no input", "tool_calls", calls(EDIT, "{}"), BAD_INPUT),
            (
                "another key",
                "tool_calls",
                calls(EDIT, r#"{"input":"v","other":true}"#),
                BAD_INPUT,
            ),
            ("a list", "tool_calls", calls(EDIT, r#"["v"]"#), BAD_INPUT),
            (
                "half a character",
                "tool_calls",
                calls(EDIT, r#"{"input":"\ud800"}"#),
                BAD_INPUT,
            ),
            (
                "cut off",
                "tool_calls",
                calls(EDIT, r#"{"input":"#),
                BAD_INPUT,
            ),
            (
                "stopped by length",
                "length",
                calls(EDIT, r#"{"input":"v"}"#),
                NO_END,
            ),
            ("blank", "stop", json!({"content": " "}), NO_OUTPUT),
        ] {
            let reply = json!({"choices": [{"finish_reason": finish, "message": message}]});
            let refused = projection.restore_completion(&reply).await.unwrap_err();
            assert_eq!(refused.0, expected, "{case}");
        }

        let twin_names: Vec<String> = {
            let projection = project("", &twins()).await.unwrap();
            projection
                .catalog
                .tools
                .iter()
                .map(|tool| tool.alias.clone())
                .collect()
        };
        let halves = |part: fn(&str) -> &str, arguments: &str, first: bool| {
            let calls = twin_names.iter().enumerate().map(|(n, name)| {
                let mut call =
                    json!({"index": n, "function": {"name": part(name), "arguments": arguments}});
                if first {
                    call["id"] = json!(format!("call_{n}"));
                    call["type"] = json!("function");
                }
                call
            });
            delta(calls.collect(), Value::Null)
        };
        let twin_calls = ["alpha", "beta"].iter().enumerate().map(|(n, space)| {
            json!({"index": n, "id": format!("call_{n}"), "type": "function", "namespace": space,
                "function": {"name": "search", "arguments": "{}"}})
        });
        let twin_calls: Value = twin_calls.collect();
        let call = |name: &str, arguments: &str| json!([{"index": 0, "id": "e", "type": "function", "function": {"name": name, "arguments": arguments}}]);
        let more =
            |function: Value| delta(json!([{"index": 0, "function": function}]), Value::Null);
        let end = || delta(json!([]), json!("tool_calls"));
        let beta = engine_alias(Some("beta"), "transform");
        let edited = |at: usize, input: &str| json!([{"index": at, "id": "e", "type": "custom", "custom": {"name": "mcp__x__edit", "input": input}}]);
        let value = "line\n雪 \"quote\" \\ suffix";
        let wire = json!({ "input": value }).to_string();
        let cut_at = |bytes: usize| wire.split_at(bytes);
        let any_but_x =
            with_format(json!({"type": "grammar", "syntax": "regex", "definition": "[^x]+"}));
        let text = json!({"choices": [{"delta": {"content": "x"}, "finish_reason": null}]});
        let mut slow = events(std::slice::from_ref(&text));
        slow.push(Err(http::Error::ReadTimeout("slow".into())));
        let done = |mut lines: Lines| {
            lines.push(Ok("data: [DONE]".into()));
            lines
        };
        let refused = |why: &str| {
            Err(ClientToolStreamError::Response(ClientToolResponseError(
                why.into(),
            )))
        };
        let broken = |why: &str| Err(ClientToolStreamError::Upstream(why.into()));
        let (none, over) = (|| Ok(json!("none")), || Ok(json!("[DONE]")));
        for (case, body, lines, expected) in [
            (
                "a function and a custom tool in pieces",
                request(),
                done(events(&[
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
                    more(json!({"arguments": "}"})),
                    end(),
                ])),
                vec![
                    none(),
                    Ok(
                        json!([{"index": 0, "id": "f", "type": "function", "namespace": "alpha",
                        "function": {"name": "find.it", "arguments": "{"}}]),
                    ),
                    Ok(json!([{"index": 0, "function": {"arguments": "}"}}])),
                    Ok(edited(1, "雪")),
                    over(),
                ],
            ),
            (
                "one name in two namespaces, interleaved",
                twins(),
                done(events(&[
                    halves(|name| &name[..20], "", true),
                    halves(|name| &name[20..], "{}", false),
                    end(),
                ])),
                vec![none(), Ok(twin_calls), none(), over()],
            ),
            (
                "custom name and input in pieces, in a namespace",
                mixed(),
                done(events(&[
                    delta(call(&beta[..17], cut_at(5).0), Value::Null),
                    more(json!({"name": beta[17..], "arguments": &wire[5..12]})),
                    more(json!({"arguments": cut_at(12).1})),
                    end(),
                ])),
                vec![
                    none(),
                    none(),
                    none(),
                    Ok(
                        json!([{"index": 0, "id": "e", "type": "custom", "namespace": "beta",
                    "custom": {"name": "transform", "input": value}}]),
                    ),
                    over(),
                ],
            ),
            (
                "input that fits its grammar",
                any_but_x.clone(),
                done(events(&[
                    delta(call(EDIT, "{\"inp"), Value::Null),
                    delta(
                        json!([{"index": 0, "function": {"arguments": "ut\":\"雪\\n\"}"}}]),
                        json!("tool_calls"),
                    ),
                ])),
                vec![none(), Ok(edited(0, "雪\n")), over()],
            ),
            (
                "input that does not",
                any_but_x,
                done(events(&[
                    delta(call(EDIT, "{\"inp"), Value::Null),
                    delta(
                        json!([{"index": 0, "function": {"arguments": "ut\":\"ax\"}"}}]),
                        json!("tool_calls"),
                    ),
                ])),
                vec![none(), refused(BAD_INPUT)],
            ),
            (
                "unfinished input",
                request(),
                events(&[delta(call(EDIT, "{\"input\":"), Value::Null), end()]),
                vec![none(), refused(BAD_INPUT)],
            ),
            (
                "input whole, but stopped by length",
                request(),
                events(&[
                    delta(call(EDIT, "{\"input\":\"v\"}"), Value::Null),
                    delta(json!([]), json!("length")),
                ]),
                vec![
                    none(),
                    refused("engine did not complete its custom tool call"),
                ],
            ),
            (
                "unknown tool",
                request(),
                events(&[delta(
                    json!([{"index": 0, "function": {"name": "nope"}}]),
                    Value::Null,
                )]),
                vec![refused("engine streamed an undeclared function")],
            ),
            (
                "error of the engine",
                request(),
                events(&[json!({"error": {}})]),
                vec![refused("engine returned a stream error")],
            ),
            (
                "no end",
                request(),
                events(&[text]),
                vec![
                    none(),
                    refused("tool stream ended without a completion acknowledgment"),
                ],
            ),
            (
                "lost connection",
                request(),
                slow,
                vec![none(), broken("slow")],
            ),
            (
                "not JSON",
                request(),
                vec![Ok("data: {bad".into())],
                vec![broken("engine sent invalid JSON")],
            ),
        ] {
            assert_eq!(streamed(case, &body, lines).await, expected, "{case}");
        }
    }
}
