// AI-hint: The typed bodies of the agent directory (/v1/agents) and of the LoRA load request.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/schemas/wire.py, usr/lib/mios/agent-pipe/server.py
use axum::{
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use serde_json::{json, Value};

use crate::py;

/// `POST /v1/inference/lora/load`. The handler rejects empty strings (400).
#[derive(Clone, Debug, PartialEq)]
pub struct LoraLoadRequest {
    pub lora_name: String,
    pub lora_path: String,
}

impl LoraLoadRequest {
    /// The checked body, or the 422 reply that names the wrong fields. A body that is not declared as JSON is
    /// refused: a page of another site can send that without asking first.
    pub fn from_body(headers: &HeaderMap, body: &[u8]) -> Result<LoraLoadRequest, Response> {
        let one = |error: Value| refused(StatusCode::UNPROCESSABLE_ENTITY, json!([error]));
        let missing =
            json!({"type": "missing", "loc": ["body"], "msg": "Field required", "input": null});
        if body.is_empty() {
            return Err(one(missing));
        }
        let no_object = |input: Value| {
            one(json!({"type": "model_attributes_type", "loc": ["body"],
                "msg": "Input should be a valid dictionary or object to extract fields from", "input": input}))
        };
        if !declared_json(headers) {
            return Err(no_object(json!(String::from_utf8_lossy(body))));
        }
        let value = py::loads_bytes(body).map_err(|why| match syntax_error(&why) {
            Some((why, at)) => one(json!({"type": "json_invalid", "loc": ["body", at],
                "msg": "JSON decode error", "input": {}, "ctx": {"error": why}})),
            None => {
                let why = json!("There was an error parsing the body");
                refused(StatusCode::BAD_REQUEST, why)
            }
        })?;
        let field = |name: &str| match value.get(name) {
            Some(Value::String(text)) => Ok(text.clone()),
            Some(other) => Err(json!({"type": "string_type", "loc": ["body", name],
                "msg": "Input should be a valid string", "input": other})),
            None => Err(json!({"type": "missing", "loc": ["body", name],
                "msg": "Field required", "input": value})),
        };
        match &value {
            Value::Null => Err(one(missing)),
            Value::Object(_) => match (field("lora_name"), field("lora_path")) {
                (Ok(lora_name), Ok(lora_path)) => Ok(LoraLoadRequest {
                    lora_name,
                    lora_path,
                }),
                (name, path) => Err(refused(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    name.err().into_iter().chain(path.err()).collect(),
                )),
            },
            other => Err(no_object(other.clone())),
        }
    }

    /// Whether `body` wrote a value with a lone surrogate, which is read as U+FFFD and names another adapter.
    pub fn is_altered(&self, body: &[u8]) -> bool {
        [&self.lora_name, &self.lora_path].map(|text| text.contains('\u{fffd}')) != [false; 2]
            && serde_json::from_slice::<Value>(body).is_err()
    }
}

/// application/json or application/*+json
pub fn declared_json(headers: &HeaderMap) -> bool {
    let kind = headers.get(header::CONTENT_TYPE);
    let kind = kind.and_then(|kind| kind.to_str().ok()).unwrap_or_default();
    let kind = kind.split(';').next().unwrap_or_default();
    let kind = kind.trim().to_lowercase();
    kind.strip_prefix("application/")
        .is_some_and(|kind| !kind.contains('/') && (kind == "json" || kind.ends_with("+json")))
}

/// The reason and character position in "reason: line 1 column 2 (char 1)"; None when the text was not JSON for
/// another reason, such as its encoding.
pub fn syntax_error(why: &str) -> Option<(&str, usize)> {
    let (why, place) = why.rsplit_once(": line ")?;
    let (_, at) = place.strip_suffix(')')?.rsplit_once("(char ")?;
    Some((why, at.parse().ok()?))
}

fn refused(status: StatusCode, detail: Value) -> Response {
    (status, Json(json!({ "detail": detail }))).into_response()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentDirectoryEntry {
    pub author: String,
    pub name: String,
    pub version: String,
    pub role: String,
    pub kind: String,
    pub capabilities: Vec<String>,
    pub card: String,
    pub a2a: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AgentDirectoryResponse {
    /// Always "list".
    pub object: &'static str,
    pub provider: Value,
    pub version: String,
    pub count: usize,
    pub card: String,
    pub data: Vec<AgentDirectoryEntry>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(kind: &'static str) -> HeaderMap {
        HeaderMap::from_iter([(header::CONTENT_TYPE, kind.parse().unwrap())])
    }

    #[test]
    fn a_name_that_is_no_valid_text_is_noticed() {
        for (name, altered) in [("\\ud800", true), ("\\ufffd", false), ("\u{fffd}", false)] {
            let body = format!(r#"{{"lora_name": "{name}", "lora_path": "p"}}"#);
            let read = read_json(body.as_bytes()).unwrap();
            assert_eq!(read.is_altered(body.as_bytes()), altered, "{body}");
        }
    }

    fn read_json(body: &[u8]) -> Result<LoraLoadRequest, Response> {
        LoraLoadRequest::from_body(&declared("application/json"), body)
    }

    #[tokio::test]
    async fn a_wrong_load_request_names_its_fields() {
        let read = |body: &'static str| async move {
            let reply = read_json(body.as_bytes()).unwrap_err();
            assert_eq!(reply.status(), 422);
            let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
            String::from_utf8(bytes.into()).unwrap()
        };
        let missing =
            r#"{"detail":[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]}"#;
        assert_eq!(read("").await, missing);
        assert_eq!(read("null").await, missing);
        assert_eq!(
            read("[]").await,
            r#"{"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":[]}]}"#
        );
        assert_eq!(
            read(r#"{"lora_name":1}"#).await,
            r#"{"detail":[{"type":"string_type","loc":["body","lora_name"],"msg":"Input should be a valid string","input":1},{"type":"missing","loc":["body","lora_path"],"msg":"Field required","input":{"lora_name":1}}]}"#
        );
        for (body, at) in [
            ("{", 1),
            ("{\"\u{e9}\"\n 1}", 6),
            ("{\"a\":}", 5),
            ("  ", 2),
        ] {
            let detail: Value = serde_json::from_str(&read(body).await).unwrap();
            let error = &detail["detail"][0];
            assert_eq!(error["type"], "json_invalid");
            assert_eq!(error["loc"], json!(["body", at]), "{body}");
        }
        let broken = read_json(b"\xff").unwrap_err();
        assert_eq!(broken.status(), 400);
    }

    #[test]
    fn a_whole_load_request_is_read_with_what_else_it_holds() {
        let body = br#"{"lora_name":"a","lora_path":"","z":1}"#;
        assert_eq!(
            read_json(body).unwrap(),
            LoraLoadRequest {
                lora_name: "a".into(),
                lora_path: String::new()
            }
        );
    }

    #[tokio::test]
    async fn only_a_body_declared_as_json_is_read() {
        let body = br#"{"lora_name":"a","lora_path":"b"}"#;
        for kind in ["APPLICATION/JSON; charset=utf-8", "application/vnd.a+json"] {
            assert!(LoraLoadRequest::from_body(&declared(kind), body).is_ok());
        }
        let others = ["", "text/plain", "application/json-x"].map(declared);
        for headers in others.iter().chain([&HeaderMap::new()]) {
            let reply = LoraLoadRequest::from_body(headers, body).unwrap_err();
            assert_eq!(reply.status(), 422);
            let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
            assert_eq!(
                bytes,
                r#"{"detail":[{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":"{\"lora_name\":\"a\",\"lora_path\":\"b\"}"}]}"#
            );
        }
    }
}
