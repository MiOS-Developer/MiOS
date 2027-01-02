// AI-hint: The parts of the MCP result types this client uses: refuses what does not fit and leaves out what the types do not have.
// AI-related: src/mios-rs/mios-agent-pipe/src/transport/mcp_transport.rs
use super::MODERN;
use crate::py;
use serde_json::{json, Map, Value};

/// The parts of the protocol's result types that are used here. A value that does not fit is refused;
/// fields that a type does not have are left out, and so are nulls.
pub(super) enum Shape {
    Any,
    Text,
    Bool,
    Int,
    /// A number from 0 to 1.
    Share,
    Map,
    MapOf(&'static Shape),
    List(&'static Shape),
    One(&'static [&'static str]),
    /// Fields as (name, shape, required).
    Fields(&'static [(&'static str, Shape, bool)]),
    /// The first that fits.
    Either(&'static [Shape]),
}

const META: (&str, Shape, bool) = ("_meta", Shape::Map, false);
const ANNOTATIONS: (&str, Shape, bool) = (
    "annotations",
    Shape::Fields(&[
        (
            "audience",
            Shape::List(&Shape::One(&["user", "assistant"])),
            false,
        ),
        ("priority", Shape::Share, false),
        ("lastModified", Shape::Text, false),
    ]),
    false,
);
const ICONS: (&str, Shape, bool) = (
    "icons",
    Shape::List(&Shape::Fields(&[
        ("src", Shape::Text, true),
        ("mimeType", Shape::Text, false),
        ("sizes", Shape::List(&Shape::Text), false),
        ("theme", Shape::One(&["light", "dark"]), false),
    ])),
    false,
);
const CHANGES: Shape = Shape::Fields(&[
    ("listChanged", Shape::Bool, false),
    ("subscribe", Shape::Bool, false),
]);
const CAPABILITIES: (&str, Shape, bool) = (
    "capabilities",
    Shape::Fields(&[
        ("experimental", Shape::MapOf(&Shape::Map), false),
        ("logging", Shape::Map, false),
        ("prompts", CHANGES, false),
        ("resources", CHANGES, false),
        ("tools", CHANGES, false),
        ("completions", Shape::Map, false),
        ("extensions", Shape::MapOf(&Shape::Map), false),
        ("tasks", Shape::Map, false),
    ]),
    true,
);
const IMPLEMENTATION: Shape = Shape::Fields(&[
    ("name", Shape::Text, true),
    ("title", Shape::Text, false),
    ("version", Shape::Text, true),
    ("description", Shape::Text, false),
    ("websiteUrl", Shape::Text, false),
    ICONS,
]);
pub(super) static INITIALIZED: Shape = Shape::Fields(&[
    META,
    ("protocolVersion", Shape::Text, true),
    CAPABILITIES,
    ("serverInfo", IMPLEMENTATION, true),
    ("instructions", Shape::Text, false),
]);
pub(super) static DISCOVERED: Shape = Shape::Fields(&[
    META,
    ("ttlMs", Shape::Int, false),
    ("cacheScope", Shape::One(&["public", "private"]), false),
    ("supportedVersions", Shape::List(&Shape::Text), true),
    CAPABILITIES,
    ("instructions", Shape::Text, false),
    ("resultType", Shape::Text, false),
]);
pub(super) static LISTING: Shape = Shape::Fields(&[
    META,
    ("ttlMs", Shape::Int, true),
    ("cacheScope", Shape::One(&["public", "private"]), true),
    ("nextCursor", Shape::Text, false),
    (
        "tools",
        Shape::List(&Shape::Fields(&[
            ("name", Shape::Text, true),
            ("title", Shape::Text, false),
            ("description", Shape::Text, false),
            ("inputSchema", Shape::Map, true),
            (
                "execution",
                Shape::Fields(&[(
                    "taskSupport",
                    Shape::One(&["forbidden", "optional", "required"]),
                    false,
                )]),
                false,
            ),
            ("outputSchema", Shape::Map, false),
            ICONS,
            (
                "annotations",
                Shape::Fields(&[
                    ("title", Shape::Text, false),
                    ("readOnlyHint", Shape::Bool, false),
                    ("destructiveHint", Shape::Bool, false),
                    ("idempotentHint", Shape::Bool, false),
                    ("openWorldHint", Shape::Bool, false),
                ]),
                false,
            ),
            META,
        ])),
        true,
    ),
    ("resultType", Shape::Text, true),
]);
pub(super) static CALLED: Shape = Shape::Fields(&[
    META,
    ("content", Shape::List(&Shape::Either(CONTENT)), true),
    ("structuredContent", Shape::Any, false),
    ("isError", Shape::Bool, false),
    ("resultType", Shape::Text, true),
]);
const PROGRESS: (&str, Shape, bool) = (
    "_meta",
    Shape::Fields(&[(
        "progressToken",
        Shape::Either(&[Shape::Text, Shape::Int]),
        false,
    )]),
    false,
);
const TASK: (&str, Shape, bool) = ("task", Shape::Fields(&[("ttl", Shape::Int, false)]), false);
const FORM: Shape = Shape::Fields(&[
    PROGRESS,
    ("message", Shape::Text, true),
    ("mode", Shape::One(&["form"]), false),
    (
        "requestedSchema",
        Shape::Fields(&[
            ("$schema", Shape::Text, false),
            ("properties", Shape::Map, true),
            ("required", Shape::List(&Shape::Text), false),
            ("type", Shape::One(&["object"]), true),
        ]),
        true,
    ),
    TASK,
]);
static ELICITATION: Shape = Shape::Either(&[
    FORM,
    Shape::Fields(&[
        PROGRESS,
        ("elicitationId", Shape::Text, true),
        ("message", Shape::Text, true),
        ("mode", Shape::One(&["url"]), true),
        TASK,
        ("url", Shape::Text, true),
    ]),
]);
static MODERN_ELICITATION: Shape = Shape::Either(&[
    FORM,
    Shape::Fields(&[
        PROGRESS,
        ("elicitationId", Shape::Text, false),
        ("message", Shape::Text, true),
        ("mode", Shape::One(&["url"]), true),
        TASK,
        ("url", Shape::Text, true),
    ]),
]);
/// What a result that is held back has, to count by.
static HELD_BACK: Shape = Shape::Fields(&[
    META,
    (
        "inputRequests",
        Shape::MapOf(&Shape::Either(&[
            Shape::Fields(&[
                ("method", Shape::One(&["roots/list"]), true),
                ("params", Shape::Fields(&[PROGRESS]), false),
            ]),
            Shape::Fields(&[
                ("method", Shape::Text, true),
                (
                    "params",
                    Shape::Fields(&[
                        PROGRESS,
                        TASK,
                        ("mode", Shape::Text, false),
                        ("message", Shape::Text, false),
                        ("requestedSchema", Shape::Map, false),
                        ("url", Shape::Text, false),
                        ("elicitationId", Shape::Text, false),
                        ("messages", Shape::Any, false),
                        ("maxTokens", Shape::Int, false),
                    ]),
                    false,
                ),
            ]),
        ])),
        false,
    ),
    ("requestState", Shape::Text, false),
    ("resultType", Shape::Text, true),
]);
static CONTENT: &[Shape] = &[
    Shape::Fields(&[
        ("type", Shape::One(&["text"]), true),
        ("text", Shape::Text, true),
        ANNOTATIONS,
        META,
    ]),
    Shape::Fields(&[
        ("type", Shape::One(&["image", "audio"]), true),
        ("data", Shape::Text, true),
        ("mimeType", Shape::Text, true),
        ANNOTATIONS,
        META,
    ]),
    Shape::Fields(&[
        ("name", Shape::Text, true),
        ("title", Shape::Text, false),
        ("uri", Shape::Text, true),
        ("description", Shape::Text, false),
        ("mimeType", Shape::Text, false),
        ("size", Shape::Int, false),
        ICONS,
        ANNOTATIONS,
        META,
        ("type", Shape::One(&["resource_link"]), true),
    ]),
    Shape::Fields(&[
        ("type", Shape::One(&["resource"]), true),
        (
            "resource",
            Shape::Either(&[
                Shape::Fields(&[
                    ("uri", Shape::Text, true),
                    ("mimeType", Shape::Text, false),
                    META,
                    ("text", Shape::Text, true),
                ]),
                Shape::Fields(&[
                    ("uri", Shape::Text, true),
                    ("mimeType", Shape::Text, false),
                    META,
                    ("blob", Shape::Text, true),
                ]),
            ]),
            true,
        ),
        ANNOTATIONS,
        META,
    ]),
];

/// `value` as `shape` has it, or None when it does not fit.
pub(super) fn conform(shape: &Shape, value: &Value) -> Option<Value> {
    let fits = |yes: bool| yes.then(|| value.clone());
    match shape {
        Shape::Any => fits(true),
        Shape::Text => fits(value.is_string()),
        Shape::Map => fits(value.is_object()),
        Shape::One(words) => fits(words.contains(&value.as_str()?)),
        // Numbers and words are taken for booleans and integers where they are plain.
        Shape::Bool => match value {
            Value::Bool(_) => fits(true),
            Value::Number(n) => match n.as_f64()? {
                0.0 => Some(json!(false)),
                1.0 => Some(json!(true)),
                _ => None,
            },
            Value::String(word) => match word.to_ascii_lowercase().as_str() {
                "0" | "off" | "f" | "false" | "n" | "no" => Some(json!(false)),
                "1" | "on" | "t" | "true" | "y" | "yes" => Some(json!(true)),
                _ => None,
            },
            _ => None,
        },
        Shape::Int => match value {
            Value::Number(n) if n.is_i64() || n.is_u64() => fits(true),
            Value::Number(n) if n.as_f64()?.fract() != 0.0 => None,
            other => py::int(other).map(|n| json!(n)),
        },
        Shape::Share => py::float(value)
            .filter(|share| (0.0..=1.0).contains(share))
            .map(|share| json!(share)),
        Shape::MapOf(inner) => value
            .as_object()?
            .iter()
            .map(|(key, value)| Some((key.clone(), conform(inner, value)?)))
            .collect::<Option<Map<_, _>>>()
            .map(Value::Object),
        Shape::List(inner) => value
            .as_array()?
            .iter()
            .map(|value| conform(inner, value))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        Shape::Either(shapes) => shapes.iter().find_map(|shape| conform(shape, value)),
        Shape::Fields(fields) => {
            let given = value.as_object()?;
            let mut kept = Map::new();
            for (name, shape, required) in *fields {
                match given.get(*name).filter(|value| !value.is_null()) {
                    Some(value) => {
                        kept.insert((*name).to_owned(), conform(shape, value)?);
                    }
                    None if *required => return None,
                    None => {}
                }
            }
            Some(Value::Object(kept))
        }
    }
}

/// Servers' names as Python shows them: every field, null when not given.
pub(super) fn server_info(value: &Value) -> Value {
    let Some(mut info) = conform(&IMPLEMENTATION, value) else {
        return Value::Null;
    };
    let all = |value: &mut Value, names: &[&str]| {
        let filled = names
            .iter()
            .map(|name| ((*name).to_owned(), value[*name].take()));
        *value = Value::Object(filled.collect());
    };
    for icon in info["icons"].as_array_mut().into_iter().flatten() {
        all(icon, &["src", "mimeType", "sizes", "theme"]);
    }
    all(
        &mut info,
        &[
            "name",
            "title",
            "version",
            "description",
            "websiteUrl",
            "icons",
        ],
    );
    info
}

/// A negative lifetime counts as none.
pub(super) fn floor_lifetime(result: &mut Value) {
    if result["ttlMs"].as_f64().is_some_and(|ttl| ttl < 0.0) {
        result["ttlMs"] = json!(0);
    }
}

/// The server's name from a discovery that offers the modern protocol; None means use `initialize`.
pub(super) fn discovered(mut found: Value) -> Option<Value> {
    floor_lifetime(&mut found);
    let found = conform(&DISCOVERED, &found)?;
    let modern = found["supportedVersions"]
        .as_array()?
        .contains(&json!(MODERN));
    let name = &found["_meta"]["io.modelcontextprotocol/serverInfo"];
    modern.then(|| server_info(name))
}

/// An older protocol does not have these fields, whatever the server put in them.
pub(super) fn older(result: &mut Value, fields: &[(&str, Value)]) {
    for (name, value) in fields {
        result[*name] = value.clone();
    }
}

pub(super) fn shaped_listing(mut result: Value, modern: bool) -> Option<Value> {
    floor_lifetime(&mut result);
    if !modern {
        older(
            &mut result,
            &[
                ("ttlMs", json!(0)),
                ("cacheScope", json!("private")),
                ("resultType", json!("complete")),
            ],
        );
    }
    let shaped = conform(&LISTING, &result)?;
    let whole = |schema: &Value| {
        let named = |key: &str| schema.get(key).filter(|value| !value.is_null());
        named("$schema").is_none_or(Value::is_string)
            && (modern
                || named("properties").is_none_or(|rows| {
                    rows.as_object().is_some_and(|rows| {
                        rows.values()
                            .all(|row| row.is_object() || conform(&Shape::Bool, row).is_some())
                    })
                }) && named("required")
                    .is_none_or(|rows| conform(&Shape::List(&Shape::Text), rows).is_some()))
    };
    let valid = shaped["tools"].as_array()?.iter().all(|tool| {
        let input = &tool["inputSchema"];
        input["type"] == "object"
            && whole(input)
            && tool
                .get("outputSchema")
                .is_none_or(|output| whole(output) && (modern || output["type"] == "object"))
    });
    valid.then_some(shaped)
}

pub(super) fn shaped_call(result: &Value, modern: bool) -> Option<Value> {
    let mut result = result.clone();
    if !modern {
        older(&mut result, &[("resultType", json!("complete"))]);
        if !matches!(result["structuredContent"], Value::Null | Value::Object(_)) {
            return None;
        }
    }
    if modern {
        // Content without a type is taken by what it holds.
        for block in result["content"].as_array_mut().into_iter().flatten() {
            let kind = [
                ("text", "text"),
                ("data", "image"),
                ("uri", "resource_link"),
                ("resource", "resource"),
            ]
            .iter()
            .find(|(field, _)| block.get(field).is_some());
            if let (Some((_, kind)), Some(block)) = (kind, block.as_object_mut()) {
                block.entry("type").or_insert_with(|| json!(kind));
            }
        }
    }
    match result.get("isError") {
        None => result["isError"] = json!(false),
        Some(Value::Null) => return None,
        Some(_) => {}
    }
    conform(&CALLED, &result)
}

/// Whether `params` is a request for a person's input, by a form or at an address.
pub(super) fn elicitation(params: &Value, modern: bool) -> bool {
    let shape = if modern {
        &MODERN_ELICITATION
    } else {
        &ELICITATION
    };
    // These two may be missing, but not null.
    let null = ["/mode", "/_meta/progressToken"]
        .iter()
        .any(|at| params.pointer(at) == Some(&Value::Null));
    !null && conform(shape, params).is_some()
}

/// How many of the fields that `shape` knows are in `value`, at every depth.
fn known_fields(shape: &Shape, value: &Value) -> usize {
    match (shape, value) {
        (Shape::Fields(fields), Value::Object(given)) => fields
            .iter()
            .filter_map(|(name, shape, _)| Some(1 + known_fields(shape, given.get(*name)?)))
            .sum(),
        (Shape::MapOf(inner), Value::Object(rows)) => {
            rows.values().map(|row| known_fields(inner, row)).sum()
        }
        (Shape::List(inner), Value::Array(rows)) => {
            rows.iter().map(|row| known_fields(inner, row)).sum()
        }
        (Shape::Either(shapes), _) => shapes
            .iter()
            .find(|shape| conform(shape, value).is_some())
            .map_or(0, |shape| known_fields(shape, value)),
        _ => 0,
    }
}

/// Whether the server holds its result back. One that carries content as well is whichever of the two it says more of.
pub(super) fn held_back(result: &Value) -> bool {
    if result["resultType"] != "input_required" {
        return false;
    }
    let (asked, state) = (&result["inputRequests"], &result["requestState"]);
    let fits = |row: &Value| match row["method"].as_str() {
        Some("elicitation/create") => elicitation(&row["params"], true),
        Some("roots/list") => matches!(row["params"], Value::Null | Value::Object(_)),
        Some("sampling/createMessage") => row["params"].is_object(),
        _ => false,
    };
    let valid = match asked {
        Value::Null => true,
        Value::Object(rows) => rows.values().all(fits),
        _ => false,
    } && matches!(state, Value::Null | Value::String(_));
    let Some(shaped) = shaped_call(result, true) else {
        return true;
    };
    // Counted with the types that its content was given, which were not said.
    let mut whole = result.clone();
    let mut untyped = 0;
    let blocks = whole["content"].as_array_mut().into_iter().flatten();
    for (block, shaped) in blocks.zip(shaped["content"].as_array().into_iter().flatten()) {
        if block.get("type").is_none() {
            block["type"] = shaped["type"].clone();
            untyped += 1;
        }
    }
    if !valid {
        return untyped > 0;
    }
    (py::truthy(asked) || state.is_string())
        && known_fields(&HELD_BACK, result) + untyped > known_fields(&CALLED, &whole)
}

/// What a tool wants before it goes on: the names of its requests for input, and the state to hand back. None when it
/// asks for anything else.
pub(super) fn input_required(result: &Value) -> Option<(Vec<String>, Option<String>)> {
    let asked = match &result["inputRequests"] {
        Value::Null => Vec::new(),
        Value::Object(rows) => {
            let fits = |row: &Value| {
                row["method"] == "elicitation/create" && elicitation(&row["params"], true)
            };
            if !rows.values().all(fits) {
                return None;
            }
            rows.keys().cloned().collect()
        }
        _ => return None,
    };
    let state = match &result["requestState"] {
        Value::Null => None,
        Value::String(state) => Some(state.clone()),
        _ => return None,
    };
    let meta = matches!(result["_meta"], Value::Null | Value::Object(_));
    (meta && !(asked.is_empty() && state.is_none())).then_some((asked, state))
}
