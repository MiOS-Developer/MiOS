// AI-hint: Constants and pure helpers of the agent-to-agent protocol: message parts, tasks and JSON-RPC results and errors.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/a2a_msg.py, src/mios-rs/mios-agent-pipe/src/federation/a2a.rs, src/mios-rs/mios-agent-pipe/src/federation/a2a_rpc.rs, src/mios-rs/mios-agent-pipe/src/federation/payload_negotiation.rs
use crate::{
    federation::payload_negotiation::{
        accepts_frame, frame_from_part, frame_part, render_frame, result_frame,
        FORMAT_SEMANTIC_FRAME, FORMAT_TEXT, FRAME_KIND_REQUEST,
    },
    py,
};
use serde_json::{json, Value};

pub const TS_SUBMITTED: &str = "TASK_STATE_SUBMITTED";
pub const TS_WORKING: &str = "TASK_STATE_WORKING";
pub const TS_COMPLETED: &str = "TASK_STATE_COMPLETED";
pub const TS_FAILED: &str = "TASK_STATE_FAILED";
pub const TS_CANCELED: &str = "TASK_STATE_CANCELED";
pub const TS_REJECTED: &str = "TASK_STATE_REJECTED";
/// The states a task never leaves (a2a.py's `_A2A_TERMINAL`).
pub const A2A_TERMINAL: [&str; 4] = [TS_COMPLETED, TS_FAILED, TS_CANCELED, TS_REJECTED];
pub const ROLE_USER: &str = "ROLE_USER";
pub const ROLE_AGENT: &str = "ROLE_AGENT";
pub const A2A_TEXT_MEDIA_TYPE: &str = "text/plain";
pub const A2A_ERROR_DOMAIN: &str = "a2a-protocol.org";
pub const A2A_ERRINFO_TYPE: &str = "type.googleapis.com/google.rpc.ErrorInfo";
pub const A2A_ERR_TASK_NOT_FOUND: i64 = -32001;
pub const A2A_ERR_TASK_NOT_CANCELABLE: i64 = -32002;
pub const A2A_ERR_UNSUPPORTED_OP: i64 = -32004;
pub const A2A_REASON_TASK_NOT_FOUND: &str = "TASK_NOT_FOUND";
pub const A2A_REASON_TASK_NOT_CANCELABLE: &str = "TASK_NOT_CANCELABLE";
pub const A2A_REASON_UNSUPPORTED_OP: &str = "UNSUPPORTED_OPERATION";
pub const A2A_REASON_INVALID_ARGUMENT: &str = "INVALID_ARGUMENT";

/// `str(uuid.uuid4())`
pub(super) fn uuid4() -> String {
    let hex = py::uuid_hex();
    let cut = [
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..],
    ];
    cut.join("-")
}

/// A role as the current protocol writes it; an unknown one is the user's.
fn role_v1(role: &Value) -> String {
    let role = py::str_or_empty(role);
    let role = py::strip(&role);
    match role.to_lowercase().as_str() {
        "agent" => ROLE_AGENT,
        _ if role.starts_with("ROLE_") => role,
        _ => ROLE_USER,
    }
    .to_owned()
}

pub fn a2a_text_part(text: &str) -> Value {
    json!({"text": text, "mediaType": A2A_TEXT_MEDIA_TYPE})
}

/// The part that carries a reply: a result frame when `reply_format` is the semantic frame, else text.
pub fn a2a_reply_part(text: &str, reply_format: &str, ok: bool) -> Value {
    if reply_format == FORMAT_SEMANTIC_FRAME {
        frame_part(&result_frame(text, ok))
    } else {
        a2a_text_part(text)
    }
}

/// The current UTC time in ISO 8601, with microseconds and a `+00:00` offset.
pub fn a2a_now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Micros, false)
}

/// The text of a message's parts, joined by newlines. `frames` is `A2a::payload_semantic_frame`;
/// without it a semantic frame counts as no text.
pub fn a2a_text_from_message(msg: &Value, frames: bool) -> String {
    let parts = msg["parts"].as_array().into_iter().flatten();
    let texts: Vec<String> = parts
        .filter(|part| part.is_object())
        .filter_map(|part| {
            if let Some(frame) = frame_from_part(part).filter(|_| frames) {
                return Some(render_frame(frame));
            }
            // Older peers name the kind of a part; the current protocol only has the member.
            let kind = Some(&part["kind"])
                .filter(|kind| py::truthy(kind))
                .unwrap_or(&part["type"]);
            let text = &part["text"];
            (kind == "text" || (kind.is_null() && text.is_string())).then(|| py::str_or_empty(text))
        })
        .filter(|text| !text.is_empty())
        .collect();
    texts.join("\n")
}

/// The first request frame a message carries; always None without `frames`.
pub fn a2a_request_frame(msg: &Value, frames: bool) -> Option<&Value> {
    let parts = msg["parts"].as_array().filter(|_| frames)?;
    parts
        .iter()
        .filter_map(frame_from_part)
        .find(|frame| frame["k"] == FRAME_KIND_REQUEST)
}

/// The payload format to answer a SendMessage request in.
pub fn a2a_reply_format(params: &Value, frames: bool) -> &'static str {
    if frames && accepts_frame(&params["configuration"]) {
        FORMAT_SEMANTIC_FRAME
    } else {
        FORMAT_TEXT
    }
}

/// A new submitted task holding the message, in the message's own context or a new one.
pub fn a2a_make_task(in_msg: &Value) -> Value {
    let task_id = uuid4();
    let mut context_id = py::strip(&py::str_or_empty(&in_msg["contextId"])).to_owned();
    if context_id.is_empty() {
        context_id = uuid4();
    }
    let mut message = in_msg.as_object().cloned().unwrap_or_default();
    let role = role_v1(&in_msg["role"]);
    message.insert("role".into(), role.into());
    message.entry("messageId").or_insert_with(|| uuid4().into());
    message.insert("contextId".into(), context_id.clone().into());
    message.insert("taskId".into(), task_id.clone().into());
    json!({
        "id": task_id,
        "contextId": context_id,
        "status": {"state": TS_SUBMITTED, "timestamp": a2a_now()},
        "history": [message],
        "artifacts": [],
    })
}

pub fn a2a_rpc_ok(mid: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": mid, "result": result})
}

/// A JSON-RPC error; `reason` attaches a typed detail, which carries `metadata` when that is not empty.
pub fn a2a_rpc_err(
    mid: &Value,
    code: i64,
    message: &str,
    reason: Option<&str>,
    metadata: &[(&str, &str)],
) -> Value {
    let mut error = json!({"code": code, "message": message});
    if let Some(reason) = reason {
        let mut detail =
            json!({"@type": A2A_ERRINFO_TYPE, "reason": reason, "domain": A2A_ERROR_DOMAIN});
        if !metadata.is_empty() {
            detail["metadata"] = metadata
                .iter()
                .map(|(key, value)| (key.to_string(), Value::from(*value)))
                .collect();
        }
        error["data"] = json!([detail]);
    }
    json!({"jsonrpc": "2.0", "id": mid, "error": error})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::payload_negotiation::{frame_configuration, request_frame};

    #[test]
    fn messages_tasks_and_errors_are_those_of_the_python() {
        let go = request_frame("go", None, None);
        let mixed = json!([frame_part(&result_frame("r", true)), frame_part(&go)]);
        // The parts, whether frames are on, the text, the request frame.
        let rows = json!([
            [[{"kind": "text", "text": "a"}, {"type": "text", "text": "b"}, {"text": "c", "mediaType": "text/plain"},
                {"kind": "data", "text": "no"}, {"kind": "data", "data": {"x": 1}}, "junk", {"text": "no", "type": ""},
                {"kind": "", "text": "d"}, {"kind": "text", "text": 7}, {"text": 7}, {"text": ""}], true, "a\nb\nc\nd\n7", null],
            [[{"kind": "file", "text": "no"}], true, "", null],
            ["x", true, "", null],
            [mixed, true, "r\ngo", go],
            [mixed, false, "", null],
        ]);
        for row in rows.as_array().unwrap() {
            let (msg, frames) = (json!({"parts": row[0]}), row[1] == true);
            assert_eq!(a2a_text_from_message(&msg, frames), row[2], "{row}");
            let asked = a2a_request_frame(&msg, frames);
            assert_eq!(asked.unwrap_or(&Value::Null), &row[3], "{row}");
        }
        assert_eq!(a2a_text_from_message(&json!("x"), true), "");

        let takes = json!({"configuration": frame_configuration()});
        let failed = json!({"v": 1, "k": "res", "s": "err", "r": "x"});
        for (params, frames, format, part) in [
            (&takes, true, FORMAT_SEMANTIC_FRAME, frame_part(&failed)),
            (&takes, false, FORMAT_TEXT, a2a_text_part("x")),
            (&json!({}), true, FORMAT_TEXT, a2a_text_part("x")),
        ] {
            let got = a2a_reply_format(params, frames);
            let got = (got, a2a_reply_part("x", got, false));
            assert_eq!(got, (format, part), "{params} {frames}");
        }

        let mut task =
            a2a_make_task(&json!({"role": "Agent", "contextId": "\u{1f} c ", "messageId": "m"}));
        let id = task["id"].take();
        assert!(task["status"]["timestamp"].take().is_string());
        assert_eq!(
            task,
            json!({"id": null, "contextId": "c", "status": {"state": TS_SUBMITTED, "timestamp": null}, "artifacts": [],
                "history": [{"role": ROLE_AGENT, "contextId": "c", "messageId": "m", "taskId": id}]})
        );
        for (given, role) in [
            ("user", ROLE_USER),
            ("\u{1e}ROLE_X ", "ROLE_X"),
            ("bot", ROLE_USER),
            ("", ROLE_USER),
        ] {
            let task = a2a_make_task(&json!({"role": given, "parts": []}));
            let message = &task["history"][0];
            assert_eq!(message["role"], role, "{given}");
            for id in [&task["id"], &task["contextId"], &message["messageId"]] {
                let id = id.as_str().unwrap();
                assert_eq!(
                    (id.len(), &id[8..9], &id[14..15]),
                    (36, "-", "4"),
                    "{given}"
                );
            }
        }
        assert_eq!(a2a_make_task(&json!({}))["history"][0]["role"], ROLE_USER);

        let detail = r#","data":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"R","domain":"a2a-protocol.org""#;
        for (reason, metadata, data) in [
            (None, &[][..], String::new()),
            (Some("R"), &[], format!("{detail}}}]")),
            (
                Some("R"),
                &[("taskId", "t")],
                format!(r#"{detail},"metadata":{{"taskId":"t"}}}}]"#),
            ),
        ] {
            let got = a2a_rpc_err(&json!(3), -32001, "x", reason, metadata).to_string();
            let want = format!(
                r#"{{"jsonrpc":"2.0","id":3,"error":{{"code":-32001,"message":"x"{data}}}}}"#
            );
            assert_eq!(got, want, "{reason:?} {metadata:?}");
        }
    }
}
