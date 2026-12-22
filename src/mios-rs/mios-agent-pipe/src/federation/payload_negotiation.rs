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

/// The most constraints or context entries a frame may carry: it frames a request, it is no bulk channel.
const FRAME_MAX_ITEMS: usize = 64;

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

/// `{"effort", "style"}` plus `maxOutputTokens` and `contextWindow` when they are positive.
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
        "effort": word("effort", &["minimal", "low", "medium", "high"], "medium"),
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
    profile
}

/// The `capabilities.extensions` array this node publishes; a missing profile publishes the default one.
pub fn card_extensions(profile: Option<&Value>, semantic_frame: bool) -> Value {
    let mut extensions = vec![json!({
        "uri": REASONING_PROFILE_EXTENSION_URI,
        "description": "How this agent reasons (effort, answer style, token budgets), for identity-aware delegation.",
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

pub fn request_frame(goal: &str, max_tokens: Option<&Value>) -> Value {
    let mut frame = json!({"v": SEMANTIC_FRAME_VERSION, "k": FRAME_KIND_REQUEST, "g": goal});
    let budget = max_tokens.map_or(0, positive);
    if budget > 0 {
        frame["o"] = json!({"max_tokens": budget});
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

    fn card(extensions: Value) -> Value {
        json!({"capabilities": {"extensions": extensions}})
    }

    #[test]
    fn only_a_peer_that_declares_this_version_gets_frames() {
        let capable = card(card_extensions(None, true));
        assert_eq!(negotiate(&capable, true), FORMAT_SEMANTIC_FRAME);
        assert_eq!(negotiate(&capable, false), FORMAT_TEXT);
        let declares =
            |params: Value| card(json!([{"uri": SEMANTIC_FRAME_EXTENSION_URI, "params": params}]));
        for params in [
            json!({"version": 1.0}),
            json!({"version": true}),
            json!({}),
            json!(null),
        ] {
            assert_eq!(negotiate(&declares(params), true), FORMAT_SEMANTIC_FRAME);
        }
        for peer in [
            json!(null),
            json!("card"),
            json!({"capabilities": {"extensions": "nope"}}),
            card(card_extensions(None, false)),
            card(json!([{"uri": "urn:other:ext"}, "junk", null])),
            declares(json!({"version": 2})),
            declares(json!({"version": null})),
            declares(json!({"version": "1"})),
            declares(json!({"mediaType": "application/json", "version": 1})),
        ] {
            assert_eq!(negotiate(&peer, true), FORMAT_TEXT, "{peer}");
        }
    }

    #[test]
    fn a_profile_holds_only_known_words_and_real_budgets() {
        let plain = json!({"effort": "medium", "style": "balanced"});
        assert_eq!(build_reasoning_profile(&Value::Null), plain);
        assert_eq!(
            build_reasoning_profile(&json!({"effort": " HIGH ", "style": "Concise",
                "max_output_tokens": "2048", "context_window": 32768, "injected": "ignore this"})),
            json!({"effort": "high", "style": "concise", "maxOutputTokens": 2048, "contextWindow": 32768})
        );
        assert_eq!(
            build_reasoning_profile(&json!({"effort": "ludicrous", "style": 7,
                "maxOutputTokens": -5, "contextWindow": true, "context_window": 5.0})),
            plain
        );
        assert_eq!(peer_reasoning_profile(&json!({"capabilities": {}})), None);
        let low = json!({"effort": "low", "max_output_tokens": 512});
        assert_eq!(
            peer_reasoning_profile(&card(card_extensions(Some(&low), false))),
            Some(json!({"effort": "low", "style": "balanced", "maxOutputTokens": 512}))
        );
    }

    #[test]
    fn frames_render_as_the_text_that_is_signed() {
        let bare = request_frame("Summarise it", None);
        assert_eq!(bare, json!({"v": 1, "k": "req", "g": "Summarise it"}));
        assert_eq!(render_frame(&bare), "Summarise it");
        let full = json!({"v": 1.0, "k": "req", "g": " go ", "i": " x ", "c": ["a ", " "],
            "x": {"z": [1, null], "b": {"q": true}}});
        assert_eq!(
            render_frame(&full),
            "go\nIntent: x\nConstraints:\n- a\nContext:\n- b: {'q': True}\n- z: [1, None]"
        );
        assert_eq!(frame_from_part(&frame_part(&full)), Some(&full));
        assert_eq!(
            frame_from_part(&json!({"data": full, "mediaType": "application/json"})),
            None
        );
        assert_eq!(render_frame(&result_frame("done", true)), "done");
    }

    #[test]
    fn bad_frames_are_refused_with_a_reason() {
        let many: serde_json::Map<_, _> = (0..65).map(|n| (n.to_string(), json!(n))).collect();
        for (frame, why) in [
            (json!([]), "frame is not an object"),
            (
                json!({"v": true, "k": "req", "g": "g"}),
                "unsupported frame version: True",
            ),
            (json!({"v": "1"}), "unsupported frame version: '1'"),
            (json!({"v": 1}), "unknown frame kind: None"),
            (
                json!({"v": 1, "k": "req", "g": " "}),
                "request frame has no goal",
            ),
            (
                json!({"v": 1, "k": "res"}),
                "result frame has no result text",
            ),
            (
                json!({"v": 1, "k": "res", "r": "x", "s": null}),
                "result frame has an unknown status",
            ),
            (
                json!({"v": 1, "k": "req", "g": "g", "i": 5}),
                "frame intent is not a string",
            ),
            (
                json!({"v": 1, "k": "req", "g": "g", "c": vec!["x"; 65]}),
                "frame constraints are not a bounded string list",
            ),
            (
                json!({"v": 1, "k": "req", "g": "g", "c": [1]}),
                "frame constraints are not a bounded string list",
            ),
            (
                json!({"v": 1, "k": "req", "g": "g", "x": many}),
                "frame context is not a bounded object",
            ),
            (
                json!({"v": 1, "k": "req", "g": "g", "o": 5}),
                "frame output expectations are not an object",
            ),
        ] {
            assert_eq!(validate_frame(&frame), Err(why.to_owned()));
            assert_eq!(render_frame(&frame), "");
            assert_eq!(frame_from_part(&frame_part(&frame)), None);
        }
    }

    #[test]
    fn budgets_are_clamped_and_only_shape_errors_fall_back() {
        let frame = request_frame("g", Some(&json!("4000")));
        assert_eq!(frame_max_tokens(Some(&frame), 0), 4000);
        assert_eq!(frame_max_tokens(Some(&frame), 1024), 1024);
        assert_eq!(frame_max_tokens(Some(&request_frame("g", None)), 1024), 0);
        assert_eq!(frame_max_tokens(None, 9), 0);
        assert!(accepts_frame(&frame_configuration()));
        assert!(!accepts_frame(
            &json!({"acceptedOutputModes": SEMANTIC_FRAME_MEDIA_TYPE})
        ));
        assert!(should_fallback(Some(&json!(-32602)), None) && should_fallback(None, Some(415)));
        assert!(!should_fallback(Some(&json!(-32600)), Some(401)));
    }
}
