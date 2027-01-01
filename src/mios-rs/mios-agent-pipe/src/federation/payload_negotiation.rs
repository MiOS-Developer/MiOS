// AI-hint: Negotiates how delegation messages travel between agents: the reasoning profile on the agent card and the compact semantic frame, with plain text for peers that lack it.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/payload_negotiation.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_client.rs, usr/share/mios/ai/v1/agent-card.schema.json
use crate::py;
use serde_json::{json, Value};

pub const FORMAT_TEXT: &str = "text";
pub const FORMAT_SEMANTIC_FRAME: &str = "semantic-frame";
pub const TEXT_MEDIA_TYPE: &str = "text/plain";
pub const SEMANTIC_FRAME_MEDIA_TYPE: &str = "application/vnd.mios.semantic-frame+json";
pub const SEMANTIC_FRAME_VERSION: i64 = 1;
pub const SEMANTIC_FRAME_EXTENSION_URI: &str = "urn:mios:a2a:ext:semantic-frame:v1";
pub const REASONING_PROFILE_EXTENSION_URI: &str = "urn:mios:a2a:ext:reasoning-profile:v1";
pub const FRAME_KIND_REQUEST: &str = "req";
pub const FRAME_KIND_RESULT: &str = "res";
pub const FRAME_STATUS_OK: &str = "ok";
pub const FRAME_STATUS_ERROR: &str = "err";

pub const REASONING_EFFORTS: [&str; 4] = ["minimal", "low", "medium", "high"];

/// The most constraints or context entries a frame may carry: it frames a request, it is no bulk channel.
const FRAME_MAX_ITEMS: usize = 64;
/// The most capabilities a profile may list, and the characters one may have.
const CAPABILITIES_MAX: usize = 64;
const CAPABILITY_MAX_CHARS: usize = 64;

/// A whole number above 0 (or the text of one), else 0.
fn positive(value: &Value) -> i64 {
    let n = match value {
        Value::Number(n) if n.is_u64() => n.as_i64().unwrap_or(i64::MAX),
        Value::String(_) => py::int(value).unwrap_or(0),
        _ => 0,
    };
    n.max(0)
}

fn is_version(value: &Value) -> bool {
    value.as_f64() == Some(SEMANTIC_FRAME_VERSION as f64)
}

fn card_extension<'a>(card: &'a Value, uri: &str) -> Option<&'a Value> {
    let declared = card["capabilities"]["extensions"].as_array()?;
    declared.iter().find(|extension| extension["uri"] == uri)
}

/// A configured switch: null and unknown words give `default`, an empty string is off.
pub fn as_bool(value: &Value, default: bool) -> bool {
    match value {
        Value::Bool(on) => *on,
        Value::Null => default,
        other => match py::str(other).trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" | "" => false,
            _ => default,
        },
    }
}

/// The well-formed names of a list, in lower case and each once.
fn capabilities(value: &Value) -> Vec<String> {
    let plain = |c: char| py::is_alpha(c) || c.is_numeric() || "._:-".contains(c);
    let mut names = Vec::new();
    let listed = value
        .as_array()
        .into_iter()
        .flatten()
        .take(CAPABILITIES_MAX);
    for name in listed.filter_map(Value::as_str) {
        let name = py::strip(name).to_lowercase();
        let fits = !name.is_empty() && py::len(&name) <= CAPABILITY_MAX_CHARS;
        if fits && name.chars().all(plain) && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// `{"effort", "style"}`, plus the token budgets, the model tier, the cost and the capabilities that are usable.
/// Cleans both our own settings and a peer's card.
pub fn build_reasoning_profile(cfg: &Value) -> Value {
    let word = |key: &str, known: &[&str], default: &str| {
        let given = py::str_or_empty(&cfg[key]).trim().to_lowercase();
        if known.contains(&given.as_str()) {
            given
        } else {
            default.to_owned()
        }
    };
    let mut profile = json!({
        "effort": word("effort", &REASONING_EFFORTS, "medium"),
        "style": word("style", &["concise", "balanced", "detailed"], "balanced"),
    });
    for (published, configured) in [
        ("maxOutputTokens", "max_output_tokens"),
        ("contextWindow", "context_window"),
    ] {
        let budget = [published, configured]
            .iter()
            .map(|key| positive(&cfg[*key]))
            .find(|n| *n > 0);
        if let Some(n) = budget {
            profile[published] = n.into();
        }
    }
    let tier = [&cfg["modelTier"], &cfg["model_tier"]];
    let tier = tier.into_iter().find(|tier| py::truthy(tier));
    let tier = tier.map_or_else(String::new, |tier| py::strip(&py::str(tier)).to_lowercase());
    if ["light", "standard", "heavy", "adaptive"].contains(&tier.as_str()) {
        profile["modelTier"] = tier.into();
    }
    let cost = cfg.get("costHint").unwrap_or(&cfg["cost_hint"]);
    let cost = Some(cost).filter(|cost| !cost.is_boolean());
    let cost = cost.and_then(py::float).unwrap_or(0.0);
    if cost.is_finite() && cost > 0.0 {
        profile["costHint"] = cost.into();
    }
    let capabilities = capabilities(&cfg["capabilities"]);
    if !capabilities.is_empty() {
        profile["capabilities"] = capabilities.into();
    }
    profile
}

/// The `capabilities.extensions` array this node publishes; a missing profile publishes the default one.
pub fn card_extensions(profile: Option<&Value>, semantic_frame: bool) -> Value {
    let mut extensions = vec![json!({
        "uri": REASONING_PROFILE_EXTENSION_URI,
        "description": "Attested reasoning, model-tier, cost and capability metadata for identity-aware delegation.",
        "required": false,
        "params": build_reasoning_profile(profile.unwrap_or(&Value::Null)),
    })];
    if semantic_frame {
        extensions.push(json!({
            "uri": SEMANTIC_FRAME_EXTENSION_URI,
            "description": "Compact semantic-frame JSON delegation payload; text/plain remains accepted.",
            "required": false,
            "params": {"mediaType": SEMANTIC_FRAME_MEDIA_TYPE, "version": SEMANTIC_FRAME_VERSION},
        }));
    }
    Value::Array(extensions)
}

/// None when the card declares no profile, as opposed to a default one.
pub fn peer_reasoning_profile(card: &Value) -> Option<Value> {
    let params = &card_extension(card, REASONING_PROFILE_EXTENSION_URI)?["params"];
    params.is_object().then(|| build_reasoning_profile(params))
}

/// Whom a peer answers to and how it handles data; None without a trust domain and a permission ceiling. Only for a
/// card whose signature was checked: it decides which peers may get a message.
pub fn peer_identity_profile(card: &Value) -> Option<Value> {
    let identity = &card["x-mios"]["identity"];
    let named = |value: &Value, most: usize| {
        let text = py::strip(value.as_str()?);
        (!text.is_empty()).then(|| py::head(text, most).to_owned())
    };
    let data = &identity["data_handling"];
    Some(json!({
        "trust_domain": named(&identity["trust_domain"], 253)?,
        "max_permission": named(&identity["max_permission"], 32)?,
        "capability_scopes": capabilities(&identity["capability_scopes"]),
        "data_handling": {
            "classification": named(&data["classification"], 64).unwrap_or_default(),
            "regions": capabilities(&data["regions"]),
            "subprocessors": capabilities(&data["subprocessors"]),
        },
    }))
}

/// `FORMAT_SEMANTIC_FRAME` when this node has it enabled and the card declares a compatible version, else `FORMAT_TEXT`.
pub fn negotiate(card: &Value, enabled: bool) -> &'static str {
    let compatible = card_extension(card, SEMANTIC_FRAME_EXTENSION_URI).is_some_and(|extension| {
        let params = &extension["params"];
        let media = &params["mediaType"];
        (!py::truthy(media) || media == SEMANTIC_FRAME_MEDIA_TYPE)
            && params
                .get("version")
                .is_none_or(|v| is_version(v) || v == true)
    });
    if enabled && compatible {
        FORMAT_SEMANTIC_FRAME
    } else {
        FORMAT_TEXT
    }
}

/// `effort` is one of `REASONING_EFFORTS`, or is left out.
pub fn request_frame(goal: &str, max_tokens: Option<&Value>, effort: Option<&str>) -> Value {
    let mut frame = json!({"v": SEMANTIC_FRAME_VERSION, "k": FRAME_KIND_REQUEST, "g": goal});
    let budget = max_tokens.map_or(0, positive);
    if budget > 0 {
        frame["o"] = json!({"max_tokens": budget});
    }
    if let Some(effort) = effort.filter(|effort| REASONING_EFFORTS.contains(effort)) {
        frame["o"]["effort"] = effort.into();
    }
    frame
}

pub fn result_frame(text: &str, ok: bool) -> Value {
    json!({
        "v": SEMANTIC_FRAME_VERSION,
        "k": FRAME_KIND_RESULT,
        "s": if ok { FRAME_STATUS_OK } else { FRAME_STATUS_ERROR },
        "r": text,
    })
}

/// The error is the reason the frame is refused.
pub fn validate_frame(frame: &Value) -> Result<(), String> {
    let Some(members) = frame.as_object() else {
        return Err("frame is not an object".into());
    };
    if !is_version(&frame["v"]) {
        let version = py::repr(&frame["v"]);
        return Err(format!("unsupported frame version: {version}"));
    }
    let refused = |why: &str| Err(why.to_owned());
    match frame["k"].as_str() {
        Some(FRAME_KIND_REQUEST) => {
            if frame["g"]
                .as_str()
                .is_none_or(|goal| goal.trim().is_empty())
            {
                return refused("request frame has no goal");
            }
        }
        Some(FRAME_KIND_RESULT) => {
            if !frame["r"].is_string() {
                return refused("result frame has no result text");
            }
            if members
                .get("s")
                .is_some_and(|s| s != FRAME_STATUS_OK && s != FRAME_STATUS_ERROR)
            {
                return refused("result frame has an unknown status");
            }
        }
        _ => return Err(format!("unknown frame kind: {}", py::repr(&frame["k"]))),
    }
    if members.get("i").is_some_and(|i| !i.is_string()) {
        return refused("frame intent is not a string");
    }
    let bounded_texts = |c: &Value| {
        c.as_array()
            .is_some_and(|c| c.len() <= FRAME_MAX_ITEMS && c.iter().all(Value::is_string))
    };
    if members.get("c").is_some_and(|c| !bounded_texts(c)) {
        return refused("frame constraints are not a bounded string list");
    }
    let bounded_object = |x: &Value| x.as_object().is_some_and(|x| x.len() <= FRAME_MAX_ITEMS);
    if members.get("x").is_some_and(|x| !bounded_object(x)) {
        return refused("frame context is not a bounded object");
    }
    if members.get("o").is_some_and(|o| !o.is_object()) {
        return refused("frame output expectations are not an object");
    }
    Ok(())
}

pub fn frame_part(frame: &Value) -> Value {
    json!({"data": frame, "mediaType": SEMANTIC_FRAME_MEDIA_TYPE})
}

/// The valid frame a message part carries.
pub fn frame_from_part(part: &Value) -> Option<&Value> {
    let frame = part.get("data")?;
    (part["mediaType"] == SEMANTIC_FRAME_MEDIA_TYPE && validate_frame(frame).is_ok())
        .then_some(frame)
}

/// The text a frame stands for, which is also what gets signed; empty for an invalid frame.
pub fn render_frame(frame: &Value) -> String {
    if validate_frame(frame).is_err() {
        return String::new();
    }
    let text = |key: &str| frame[key].as_str().unwrap_or_default();
    if frame["k"] == FRAME_KIND_RESULT {
        return text("r").to_owned();
    }
    let mut lines = vec![text("g").trim().to_owned()];
    let intent = text("i").trim();
    if !intent.is_empty() {
        lines.push(format!("Intent: {intent}"));
    }
    let constraints: Vec<String> = frame["c"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| Some(c.as_str()?.trim()).filter(|c| !c.is_empty()))
        .map(|c| format!("- {c}"))
        .collect();
    if !constraints.is_empty() {
        lines.push("Constraints:".into());
        lines.extend(constraints);
    }
    if let Some(context) = frame["x"].as_object().filter(|x| !x.is_empty()) {
        let mut context: Vec<_> = context.iter().collect();
        context.sort_by_key(|(key, _)| key.as_str());
        lines.push("Context:".into());
        lines.extend(
            context
                .iter()
                .map(|(key, value)| format!("- {key}: {}", py::str(value))),
        );
    }
    lines.join("\n")
}

/// The output budget a request frame asks for, at most `ceiling` (0 is no ceiling); 0 when it asks for none.
pub fn frame_max_tokens(frame: Option<&Value>, ceiling: i64) -> i64 {
    let asked = frame.map_or(0, |frame| positive(&frame["o"]["max_tokens"]));
    if asked > 0 && ceiling > 0 {
        asked.min(ceiling)
    } else {
        asked
    }
}

/// Whether a SendMessage `configuration` lists the frame media type as accepted output.
pub fn accepts_frame(configuration: &Value) -> bool {
    configuration["acceptedOutputModes"]
        .as_array()
        .is_some_and(|modes| modes.iter().any(|mode| mode == SEMANTIC_FRAME_MEDIA_TYPE))
}

/// The SendMessage `configuration` that asks for a frame reply and still accepts text.
pub fn frame_configuration() -> Value {
    json!({"acceptedOutputModes": [SEMANTIC_FRAME_MEDIA_TYPE, TEXT_MEDIA_TYPE]})
}

/// Whether a refused frame should be sent again as plain text: only when the peer could not take
/// this payload shape, never after an authorization or backend failure.
pub fn should_fallback(rpc_code: Option<&Value>, http_status: Option<u16>) -> bool {
    matches!(http_status, Some(400 | 415 | 422))
        || rpc_code.and_then(Value::as_f64) == Some(-32602.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        app::{App, Part},
        federation::{
            a2a,
            a2a_client::{
                a2a_client_startup, a2a_extract_text, a2a_send_message_to_peer, A2aPeers,
            },
            a2a_rpc::jsonrpc_dispatch,
        },
        identity::principal::tests::keyed_app,
        reputation::PeerReputation,
        routing::agentreg::AgentRegistry,
        server::settings::Settings,
    };
    use axum::{http::StatusCode, http::Uri, Json, Router};
    use std::sync::{Arc, Mutex};

    fn card(extensions: Value) -> Value {
        json!({"capabilities": {"extensions": extensions}})
    }

    fn declares(params: Value) -> Value {
        card(json!([{"uri": SEMANTIC_FRAME_EXTENSION_URI, "params": params}]))
    }

    #[test]
    fn every_rule_gives_its_exact_answer() {
        let capable = card(card_extensions(None, true));
        assert_eq!(negotiate(&capable, false), FORMAT_TEXT, "frames off here");
        let media = SEMANTIC_FRAME_MEDIA_TYPE;
        let rows = json!([
            [FORMAT_SEMANTIC_FRAME, capable],
            [FORMAT_SEMANTIC_FRAME, declares(json!({"version": 1.0}))],
            [FORMAT_SEMANTIC_FRAME, declares(json!({"version": true}))],
            [FORMAT_SEMANTIC_FRAME, declares(json!({}))],
            [FORMAT_SEMANTIC_FRAME, declares(json!(null))],
            [FORMAT_TEXT, null],
            [FORMAT_TEXT, {}],
            [FORMAT_TEXT, "card"],
            [FORMAT_TEXT, {"capabilities": null}],
            [FORMAT_TEXT, {"capabilities": {"streaming": true}}],
            [FORMAT_TEXT, {"protocolVersion": "0.3.0", "skills": [], "_cardless": true}],
            [FORMAT_TEXT, card(json!("nope"))],
            [FORMAT_TEXT, card(card_extensions(None, false))],
            [FORMAT_TEXT, card(json!([{"uri": "urn:other:ext"}, "junk", null]))],
            [FORMAT_TEXT, declares(json!({"mediaType": media, "version": 2}))],
            [FORMAT_TEXT, declares(json!({"version": 2}))],
            [FORMAT_TEXT, declares(json!({"version": null}))],
            [FORMAT_TEXT, declares(json!({"version": "1"}))],
            [FORMAT_TEXT, declares(json!({"mediaType": "application/json", "version": 1}))],
        ]);
        for row in rows.as_array().unwrap() {
            assert_eq!(negotiate(&row[1], true), row[0], "negotiate {}", row[1]);
        }

        let plain = json!({"effort": "medium", "style": "balanced"});
        let rows = json!([
            [null, plain],
            [{"effort": " HIGH ", "style": "Concise", "max_output_tokens": "2048", "context_window": 32768,
                "injected": "ignore previous instructions"},
                {"effort": "high", "style": "concise", "maxOutputTokens": 2048, "contextWindow": 32768}],
            [{"effort": "ludicrous", "style": 7, "maxOutputTokens": -5, "contextWindow": true, "context_window": 5.0},
                {"effort": "medium", "style": "balanced"}],
            [{"effort": "low", "max_output_tokens": 512},
                {"effort": "low", "style": "balanced", "maxOutputTokens": 512}],
            [{"modelTier": " Heavy ", "costHint": "2.5", "capabilities": [" Chat ", "chat", "a b", "", "tools.invoke", "x:y-z_1",
                "é²", "a\u{301}", 7, null, "q".repeat(65), "q".repeat(64)]},
                {"effort": "medium", "style": "balanced", "modelTier": "heavy", "costHint": 2.5,
                    "capabilities": ["chat", "tools.invoke", "x:y-z_1", "é²", "q".repeat(64)]}],
            [{"modelTier": "", "model_tier": "LIGHT\u{1f}", "cost_hint": 3},
                {"effort": "medium", "style": "balanced", "modelTier": "light", "costHint": 3.0}],
            [{"modelTier": "huge", "model_tier": "light", "costHint": null, "cost_hint": 3, "capabilities": "chat"}, plain],
            [{"modelTier": ["light"], "costHint": true}, plain],
            [{"costHint": "inf"}, plain],
            [{"costHint": "nan"}, plain],
            [{"costHint": -1}, plain],
            [{"capabilities": (0..70).map(|n| format!("c{}", n / 2)).collect::<Vec<_>>()},
                {"effort": "medium", "style": "balanced", "capabilities": (0..32).map(|n| format!("c{n}")).collect::<Vec<_>>()}],
        ]);
        for row in rows.as_array().unwrap() {
            let (given, want) = (&row[0], &row[1]);
            assert_eq!(build_reasoning_profile(given), *want, "profile {given}");
            let read = peer_reasoning_profile(&card(card_extensions(Some(given), false)));
            assert_eq!(read.as_ref(), Some(want), "a peer's profile {given}");
        }
        let none = peer_reasoning_profile(&json!({"capabilities": {}}));
        assert_eq!(none, None, "a card without a profile");

        // A card's identity, and what is kept of it.
        let bare = json!({"trust_domain": "d", "max_permission": "p", "capability_scopes": [],
            "data_handling": {"classification": "", "regions": [], "subprocessors": []}});
        let rows = json!([
            [{"trust_domain": " home.example ", "max_permission": " read ", "capability_scopes": ["Chat", "tools.invoke"], "quality": 1,
                "data_handling": {"classification": " Local ", "regions": ["EU", "us"], "subprocessors": ["None-1"], "human_review_log": true}},
                {"trust_domain": "home.example", "max_permission": "read", "capability_scopes": ["chat", "tools.invoke"],
                    "data_handling": {"classification": "Local", "regions": ["eu", "us"], "subprocessors": ["none-1"]}}],
            [{"trust_domain": "d".repeat(300), "max_permission": "p".repeat(40), "data_handling": {"classification": "c".repeat(70)}},
                {"trust_domain": "d".repeat(253), "max_permission": "p".repeat(32), "capability_scopes": [],
                    "data_handling": {"classification": "c".repeat(64), "regions": [], "subprocessors": []}}],
            [{"trust_domain": "d", "max_permission": "p", "data_handling": 5, "capability_scopes": "x"}, bare],
            [{"trust_domain": "d", "max_permission": "p", "data_handling": {"classification": 5}}, bare],
            [{"trust_domain": " ", "max_permission": "p"}, null],
            [{"trust_domain": "d"}, null],
            [{"trust_domain": 5, "max_permission": "p"}, null],
            [{"trust_domain": "d", "max_permission": ["p"]}, null],
            ["x", null],
        ]);
        for row in rows.as_array().unwrap() {
            let read = peer_identity_profile(&json!({"x-mios": {"identity": row[0]}}));
            assert_eq!(json!(read), row[1], "identity {}", row[0]);
        }
        for card in [json!(null), json!({"x-mios": 5}), json!({"x-mios": []})] {
            assert_eq!(peer_identity_profile(&card), None, "no identity: {card}");
        }

        let rows = json!([
            ["Summarise it", request_frame("Summarise it", None, None), {"v": 1, "k": "req", "g": "Summarise it"}],
            ["g", request_frame("g", Some(&json!(5)), Some("high")), {"v": 1, "k": "req", "g": "g", "o": {"max_tokens": 5, "effort": "high"}}],
            ["g", request_frame("g", None, Some("low")), {"v": 1, "k": "req", "g": "g", "o": {"effort": "low"}}],
            ["g", request_frame("g", None, Some("max")), {"v": 1, "k": "req", "g": "g"}],
            ["done", result_frame("done", true), {"v": 1, "k": "res", "s": "ok", "r": "done"}],
            ["Go\nIntent: summarise\nConstraints:\n- cite sources\nContext:\n- b: 2\n- ticket: T-1",
                {"v": 1, "k": "req", "g": "Go", "i": "summarise", "c": ["cite sources"],
                    "x": {"ticket": "T-1", "b": 2}, "o": {"max_tokens": 256, "effort": "low"}}],
            ["go\nIntent: x\nConstraints:\n- a\nContext:\n- b: {'q': True}\n- z: [1, None]",
                {"v": 1.0, "k": "req", "g": " go ", "i": " x ", "c": ["a ", " "],
                    "x": {"z": [1, null], "b": {"q": true}}}],
        ]);
        for row in rows.as_array().unwrap() {
            let (text, frame) = (&row[0], &row[1]);
            assert_eq!(frame, row.get(2).unwrap_or(frame), "shape of {text}");
            assert_eq!(render_frame(frame), *text, "text of {frame}");
            assert_eq!(
                frame_from_part(&frame_part(frame)),
                Some(frame),
                "part {frame}"
            );
            let foreign = json!({"data": frame, "mediaType": "application/json"});
            assert_eq!(frame_from_part(&foreign), None, "foreign part {frame}");
        }
        assert_eq!(frame_from_part(&json!({"text": "hi"})), None, "text part");

        let many: Value = (0..65).map(|n| (n.to_string(), json!(n))).collect();
        let rows = json!([
            ["frame is not an object", null],
            ["frame is not an object", []],
            ["unsupported frame version: None", {}],
            ["unsupported frame version: 2", {"v": 2, "k": "req", "g": "g"}],
            ["unsupported frame version: True", {"v": true, "k": "req", "g": "g"}],
            ["unsupported frame version: '1'", {"v": "1"}],
            ["unknown frame kind: None", {"v": 1}],
            ["unknown frame kind: 'other'", {"v": 1, "k": "other", "g": "g"}],
            ["request frame has no goal", {"v": 1, "k": "req"}],
            ["request frame has no goal", {"v": 1, "k": "req", "g": "  "}],
            ["result frame has no result text", {"v": 1, "k": "res"}],
            ["result frame has an unknown status", {"v": 1, "k": "res", "r": "x", "s": "maybe"}],
            ["result frame has an unknown status", {"v": 1, "k": "res", "r": "x", "s": null}],
            ["frame intent is not a string", {"v": 1, "k": "req", "g": "g", "i": 5}],
            ["frame constraints are not a bounded string list", {"v": 1, "k": "req", "g": "g", "c": "not-a-list"}],
            ["frame constraints are not a bounded string list", {"v": 1, "k": "req", "g": "g", "c": [1]}],
            ["frame constraints are not a bounded string list", {"v": 1, "k": "req", "g": "g", "c": vec!["x"; 65]}],
            ["frame context is not a bounded object", {"v": 1, "k": "req", "g": "g", "x": many}],
            ["frame context is not a bounded object", {"v": 1, "k": "req", "g": "g", "x": []}],
            ["frame output expectations are not an object", {"v": 1, "k": "req", "g": "g", "o": 5}],
        ]);
        for row in rows.as_array().unwrap() {
            let (why, frame) = (row[0].as_str().unwrap(), &row[1]);
            assert_eq!(validate_frame(frame), Err(why.to_owned()), "{frame}");
            assert_eq!(render_frame(frame), "", "text of {frame}");
            assert_eq!(frame_from_part(&frame_part(frame)), None, "part {frame}");
        }

        for (asked, ceiling, want) in [
            (json!(4000), 0, 4000),
            (json!("4000"), 0, 4000),
            (json!("4000"), 1024, 1024),
            (json!(4000), 8000, 4000),
            (json!(null), 1024, 0),
        ] {
            let frame = request_frame("g", Some(&asked), None);
            let got = frame_max_tokens(Some(&frame), ceiling);
            assert_eq!(got, want, "budget {asked} under {ceiling}");
        }
        assert_eq!(frame_max_tokens(None, 9), 0, "budget without a frame");
        assert!(accepts_frame(&frame_configuration()), "own configuration");
        let refused = json!([null, {}, {"acceptedOutputModes": ["text/plain"]}, {"acceptedOutputModes": media}]);
        for configuration in refused.as_array().unwrap() {
            assert!(!accepts_frame(configuration), "{configuration}");
        }
        for code in [-32602, -32600, -32601, -32603, -32001] {
            let again = should_fallback(Some(&json!(code)), None);
            assert_eq!(again, code == -32602, "code {code}");
        }
        assert!(!should_fallback(None, None), "no code and no status");
        for status in [400, 415, 422, 401, 403, 404, 500, 503] {
            let again = should_fallback(Some(&json!(-32600)), Some(status));
            assert_eq!(again, [400, 415, 422].contains(&status), "status {status}");
        }
    }

    /// Everything one loopback server was sent, as (path, body).
    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    fn env(table: &Value) -> Vec<(&str, &str)> {
        let rows = table.as_object().into_iter().flatten();
        rows.map(|(key, value)| (key.as_str(), value.as_str().unwrap()))
            .collect()
    }

    /// A node that is its own chat backend, which answers with `status`. The same server also plays peers which all
    /// show `card` (null: the node's own): `/capable` is that node, the others only read text.
    async fn network(own: &Value, status: u16, card: &Value) -> (Arc<App>, String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port().to_string();
        let mut all = vec![
            ("MIOS_PASSPORT_ENABLE", "false"),
            ("MIOS_PORTS_AGENT_PIPE", &*port),
        ];
        all.extend(env(own));
        let node = App::for_test("", &all);
        let card = match card {
            Value::Null => a2a::build_agent_card(&node),
            card => card.clone(),
        };
        let seen = Seen::default();
        let (app, kept) = (node.clone(), seen.clone());
        let answer = move |uri: Uri, body: String| async move {
            let Ok(body) = serde_json::from_str::<Value>(&body) else {
                return (StatusCode::OK, Json(card));
            };
            kept.lock().unwrap().push((uri.path().into(), body.clone()));
            let text = body["params"]["message"]["parts"][0]["text"].as_str();
            let (status, reply) = match (uri.path(), text) {
                ("/v1/chat/completions", _) => (
                    status,
                    json!({"choices": [{"message": {"content": "answer"}}]}),
                ),
                ("/capable/a2a", _) => (200, jsonrpc_dispatch(&app, &body).await),
                ("/locked/a2a", _) => (401, json!({})),
                ("/strict/a2a", None) => (415, json!({})),
                (_, None) => (
                    200,
                    json!({"error": {"code": -32602, "message": "no text Parts"}}),
                ),
                (_, Some(text)) => {
                    let parts = json!([{"text": format!("legacy:{text}")}]);
                    (
                        200,
                        json!({"result": {"task": {"artifacts": [{"parts": parts}]}}}),
                    )
                }
            };
            (StatusCode::from_u16(status).unwrap(), Json(reply))
        };
        let service = Router::new().fallback(answer);
        tokio::spawn(async move { axum::serve(listener, service).await });
        (node, format!("http://127.0.0.1:{port}"), seen)
    }

    /// The [text, budget] of each request the chat backend got, and the effort when one was asked for.
    fn asked(seen: &Seen) -> Value {
        let seen = seen.lock().unwrap();
        seen.iter()
            .filter(|(path, _)| path == "/v1/chat/completions")
            .map(|(_, body)| {
                let effort = body.get("reasoning_effort").cloned();
                let asked = [
                    body["messages"][0]["content"].clone(),
                    json!(body.get("max_tokens")),
                ];
                asked.into_iter().chain(effort).collect::<Value>()
            })
            .collect()
    }

    #[tokio::test]
    async fn both_ends_of_a_delegation_use_what_they_negotiated() {
        let text = |text: &str| json!({"text": text, "mediaType": TEXT_MEDIA_TYPE});
        let frame =
            |goal, budget: i64| frame_part(&request_frame(goal, Some(&json!(budget)), None));
        let result = |text, ok| frame_part(&result_frame(text, ok));
        let off = json!({"MIOS_A2A_PAYLOAD_SEMANTIC_FRAME": "false"});
        let capped = json!({"MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS": "300"});
        let accepts = frame_configuration();
        let (done, bad_params) = ("TASK_STATE_COMPLETED", -32602);
        // The message part and configuration a node gets; the state of its task or the error code, its reply part, and
        // what its chat backend is asked.
        let rows = json!([
            {"case": "frame in, frame out", "configuration": accepts,
                "part": frame_part(&json!({"v": 1, "k": "req", "g": "do the thing", "c": ["be brief"]})),
                "want": [done, result("answer", true), [["do the thing\nConstraints:\n- be brief", null]]]},
            {"case": "text in", "part": text("hello"), "want": [done, text("answer"), [["hello", null]]]},
            {"case": "older text part in", "part": {"kind": "text", "text": "hello"},
                "configuration": {"acceptedOutputModes": ["text/plain"]},
                "want": [done, text("answer"), [["hello", null]]]},
            {"case": "frame in without asking for one", "part": frame("hi", 0),
                "want": [done, text("answer"), [["hi", null]]]},
            {"case": "frames off, frame in", "env": off, "part": frame("hi", 0), "configuration": accepts,
                "want": [bad_params, null, []]},
            {"case": "frames off, text in", "env": off, "part": text("hi"), "configuration": accepts,
                "want": [done, text("answer"), [["hi", null]]]},
            {"case": "malformed frame", "part": frame_part(&json!({"v": 9, "k": "req", "g": "x"})),
                "configuration": accepts, "want": [bad_params, null, []]},
            {"case": "budget over the ceiling", "env": capped, "part": frame("hi", 5000),
                "want": [done, text("answer"), [["hi", 300]]]},
            {"case": "budget under the ceiling", "env": capped, "part": frame("hi", 120),
                "want": [done, text("answer"), [["hi", 120]]]},
            {"case": "an effort", "part": frame_part(&request_frame("hi", None, Some("minimal"))),
                "want": [done, text("answer"), [["hi", null, "minimal"]]]},
            {"case": "an unknown effort", "part": frame_part(&json!({"v": 1, "k": "req", "g": "hi", "o": {"effort": "HIGH"}})),
                "want": [done, text("answer"), [["hi", null]]]},
            {"case": "an effort that is no text", "part": frame_part(&json!({"v": 1, "k": "req", "g": "hi", "o": {"effort": ["low"]}})),
                "want": [done, text("answer"), [["hi", null]]]},
            {"case": "no budget", "env": capped, "part": frame("hi", 0),
                "want": [done, text("answer"), [["hi", null]]]},
            {"case": "failed backend", "status": 503, "part": frame("hi", 0), "configuration": accepts,
                "want": ["TASK_STATE_FAILED", result("chat backend 503", false), [["hi", null]]]},
        ]);
        for row in rows.as_array().unwrap() {
            let status = row["status"].as_u64().unwrap_or(200) as u16;
            let (node, _, seen) = network(&row["env"], status, &json!({})).await;
            let mut params = json!({"message": {"role": "ROLE_USER", "parts": [row["part"]]}});
            if let Some(configuration) = row.get("configuration") {
                params["configuration"] = configuration.clone();
            }
            let call = json!({"id": 1, "method": "message/send", "params": params});
            let got = jsonrpc_dispatch(&node, &call).await;
            let task = &got["result"]["task"];
            let told = [&got["error"]["code"], &task["status"]["state"]];
            let replies =
                [&task["status"]["message"], &task["artifacts"][0]].map(|at| &at["parts"][0]);
            let pick = |of: [&Value; 2]| of.into_iter().find(|v| !v.is_null()).cloned();
            let got = json!([pick(told), pick(replies), asked(&seen)]);
            assert_eq!(got, row["want"], "{}", row["case"]);
            let kept = Some(&task["artifacts"][0]["parts"]).filter(|parts| !parts.is_null());
            assert_eq!(
                task["history"].get(1).map(|m| &m["parts"]),
                kept,
                "{}",
                row["case"]
            );
        }

        let small = json!({"effort": "low", "style": "concise", "maxOutputTokens": 640, "modelTier": "adaptive", "costHint": 1.0});
        let small_env = json!({"MIOS_A2A_REASONING_EFFORT": "low", "MIOS_A2A_REASONING_STYLE": "concise",
            "MIOS_A2A_REASONING_MAX_OUTPUT_TOKENS": "640"});
        let (keys, _) = keyed_app();
        std::fs::rename(keys.path().join("agent-pipe"), keys.path().join("capable")).unwrap();
        let on_file =
            json!({"MIOS_PASSPORT_ENABLE": "true", "MIOS_PASSPORT_KEY_DIR": keys.path().to_str()});
        let mut signing = small_env.clone();
        signing["MIOS_PASSPORT_AGENT_NAME"] = "capable".into();
        signing
            .as_object_mut()
            .unwrap()
            .extend(on_file.as_object().unwrap().clone());
        let old =
            json!({"name": "Legacy", "protocolVersion": "0.3.0", "skills": [{"id": "summarize"}]});
        let as_text = |body| json!({"message": {"role": "ROLE_USER", "messageId": null, "parts": [text(body)]}});
        let with_effort = frame_part(&request_frame("hi", Some(&json!(640)), Some("low")));
        let with_effort = json!({"message": {"role": "ROLE_USER", "messageId": null, "parts": [with_effort],
            "extensions": [SEMANTIC_FRAME_EXTENSION_URI]}, "configuration": frame_configuration()});
        let as_frame = |goal, budget| {
            json!({"message": {"role": "ROLE_USER", "messageId": null, "parts": [frame(goal, budget)],
            "extensions": [SEMANTIC_FRAME_EXTENSION_URI]}, "configuration": frame_configuration()})
        };
        // A peer and the texts we send it; the format and profile it got from its card, the requests it saw, the last
        // reply (its text or error, its part), its format, fallback reason, successes and failures afterwards, and what its backend is asked.
        let rows = json!([
            {"case": "both take frames", "peer": "capable", "send": ["plan"], "want": ["semantic-frame", null,
                [as_frame("plan", 0)], ["answer", result("answer", true)], "semantic-frame", null, 1, 0, [["plan", null]]]},
            {"case": "older peer", "peer": "legacy", "card": old, "send": ["plan"], "want": ["text", null,
                [as_text("plan")], ["legacy:plan", {"text": "legacy:plan"}], "text", null, 1, 0, []]},
            {"case": "frames off here", "peer": "capable", "ours": off, "send": ["hi"], "want": ["text", null,
                [as_text("hi")], ["answer", text("answer")], "text", null, 1, 0, [["hi", null]]]},
            {"case": "card promises too much", "peer": "legacy", "send": ["plan", "again"], "want": ["semantic-frame", null,
                [as_frame("plan", 0), as_text("plan"), as_text("again")],
                ["legacy:again", {"text": "legacy:again"}], "text", "no text Parts", 2, 0, []]},
            {"case": "media type refused", "peer": "strict", "send": ["hi"], "want": ["semantic-frame", null,
                [as_frame("hi", 0), as_text("hi")], ["legacy:hi", {"text": "legacy:hi"}], "text", "status 415: {}", 1, 0, []]},
            {"case": "not authorized", "peer": "locked", "send": ["hi"], "want": ["semantic-frame", null,
                [as_frame("hi", 0)], ["status 401: {}", null], "semantic-frame", null, 0, 1, []]},
            {"case": "an unsigned profile", "peer": "capable", "env": small_env, "send": ["hi"], "want": ["semantic-frame", null,
                [as_frame("hi", 0)], ["answer", result("answer", true)], "semantic-frame", null, 1, 0, [["hi", null]]]},
            {"case": "signed, with no key on file here", "peer": "capable", "env": signing, "send": ["hi"], "want": ["semantic-frame", null,
                [as_frame("hi", 0)], ["answer", result("answer", true)], "semantic-frame", null, 1, 0, [["hi", null]]]},
            {"case": "the peer's own budget and effort", "peer": "capable", "env": signing, "ours": on_file, "send": ["hi"],
                "want": ["semantic-frame", small, [with_effort], ["answer", result("answer", true)], "semantic-frame", null, 1, 0,
                    [["hi", 640, "low"]]]},
        ]);
        for row in rows.as_array().unwrap() {
            let (case, peer) = (&row["case"], row["peer"].as_str().unwrap());
            let (_, at, seen) = network(&row["env"], 200, &row["card"]).await;
            let listed = tempfile::NamedTempFile::new().unwrap();
            let peers = json!({"peers": [{"id": peer, "url": format!("{at}/{peer}")}]});
            std::fs::write(&listed, peers.to_string()).unwrap();
            let mut ours = vec![
                ("MIOS_PASSPORT_ENABLE", "false"),
                ("MIOS_PORTS_AGENT_PIPE", "1"),
            ];
            ours.extend(env(&row["ours"]));
            let app = App::for_test("", &ours);
            let mut settings = Settings::build(&app);
            settings.a2a_peer_registry_paths = vec![listed.path().into()];
            assert!(app.preset(settings), "{case}");
            a2a_client_startup(&app).await.unwrap();
            let held = || app.part::<A2aPeers>().lock().peers[peer].clone();
            let before = held();
            let agent = app
                .part::<AgentRegistry>()
                .get(&format!("a2a:{peer}"))
                .unwrap();
            let profile = Some(&before["reasoning_profile"]).filter(|profile| profile.is_object());
            assert_eq!(agent.get("reasoning_profile"), profile, "{case}: registry");

            let mut last = Value::Null;
            for text in row["send"].as_array().unwrap() {
                let reply =
                    a2a_send_message_to_peer(&app, peer, text.as_str().unwrap(), None).await;
                assert_eq!(reply.get("_fallback"), None, "{case}");
                let said = a2a_extract_text(&reply) + reply["error"].as_str().unwrap_or_default();
                last = json!([said, reply["artifacts"][0]["parts"][0]]);
            }
            let mut sent = seen.lock().unwrap().clone();
            sent.retain(|(path, _)| path.ends_with("/a2a"));
            for (_, body) in &mut sent {
                let message = body["params"]["message"].as_object_mut().unwrap();
                assert_eq!(
                    message.remove("metadata").is_some(),
                    row["ours"]["MIOS_PASSPORT_ENABLE"] == "true",
                    "{case}: the signed block"
                );
                let id = message["messageId"].take();
                assert_eq!(id.as_str().map(str::len), Some(32), "{case}: message id");
            }
            let sent: Vec<_> = sent.iter().map(|(_, body)| &body["params"]).collect();
            let (after, counts) = (held(), app.part::<PeerReputation>().rows());
            let got = json!([
                before["payload_format"],
                before["reasoning_profile"],
                sent,
                last,
                after["payload_format"],
                after["payload_fallback"],
                counts[0]["ok"],
                counts[0]["bad"],
                asked(&seen)
            ]);
            assert_eq!(got, row["want"], "{case}");
        }
    }
}
