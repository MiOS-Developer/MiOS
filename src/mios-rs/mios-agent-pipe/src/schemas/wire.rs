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

    #[tokio::test]
    async fn a_load_request_is_read_or_its_faults_are_named() {
        let json = Some("application/json");
        let whole = r#"{"lora_name":"a","lora_path":"b"}"#;
        let faults = |status: u16, faults: &str| Err((status, format!(r#"{{"detail":{faults}}}"#)));
        let missing = r#"[{"type":"missing","loc":["body"],"msg":"Field required","input":null}]"#;
        let no_object = |input: &str| {
            faults(
                422,
                &format!(
                    r#"[{{"type":"model_attributes_type","loc":["body"],"msg":"Input should be a valid dictionary or object to extract fields from","input":{input}}}]"#
                ),
            )
        };
        let no_json = |at: usize, why: &str| {
            faults(
                422,
                &format!(
                    r#"[{{"type":"json_invalid","loc":["body",{at}],"msg":"JSON decode error","input":{{}},"ctx":{{"error":"{why}"}}}}]"#
                ),
            )
        };
        let undeclared = || no_object(&json!(whole).to_string());
        #[rustfmt::skip]
        let cases = [
            ("with what else it holds", json, r#"{"lora_name":"a","lora_path":"","z":1}"#.as_bytes(), Ok(("a", ""))),
            ("capitals and a charset", Some("APPLICATION/JSON; charset=utf-8"), whole.as_bytes(), Ok(("a", "b"))),
            ("a kind of JSON", Some("application/vnd.a+json"), whole.as_bytes(), Ok(("a", "b"))),
            ("no type", None, whole.as_bytes(), undeclared()),
            ("an empty type", Some(""), whole.as_bytes(), undeclared()),
            ("text", Some("text/plain"), whole.as_bytes(), undeclared()),
            ("almost JSON", Some("application/json-x"), whole.as_bytes(), undeclared()),
            ("empty", json, b"", faults(422, missing)),
            ("null", json, b"null", faults(422, missing)),
            ("a list", json, b"[]", no_object("[]")),
            ("wrong fields", json, br#"{"lora_name":1}"#, faults(422, r#"[{"type":"string_type","loc":["body","lora_name"],"msg":"Input should be a valid string","input":1},{"type":"missing","loc":["body","lora_path"],"msg":"Field required","input":{"lora_name":1}}]"#)),
            ("both wrong", json, br#"{"lora_name":5,"lora_path":null}"#, faults(422, r#"[{"type":"string_type","loc":["body","lora_name"],"msg":"Input should be a valid string","input":5},{"type":"string_type","loc":["body","lora_path"],"msg":"Input should be a valid string","input":null}]"#)),
            ("no fields", json, b"{}", faults(422, r#"[{"type":"missing","loc":["body","lora_name"],"msg":"Field required","input":{}},{"type":"missing","loc":["body","lora_path"],"msg":"Field required","input":{}}]"#)),
            ("open", json, b"{", no_json(1, "Expecting property name enclosed in double quotes")),
            ("no colon", json, "{\"\u{e9}\"\n 1}".as_bytes(), no_json(6, "Expecting ':' delimiter")),
            ("no value", json, b"{\"a\":}", no_json(5, "Expecting value")),
            ("blank", json, b"  ", no_json(2, "Expecting value")),
            ("no text", json, b"\xff", faults(400, r#""There was an error parsing the body""#)),
        ];
        for (label, kind, body, expected) in cases {
            let kind = kind.map(|kind| (header::CONTENT_TYPE, kind.parse().unwrap()));
            let got = match LoraLoadRequest::from_body(&HeaderMap::from_iter(kind), body) {
                Ok(read) => Ok((read.lora_name, read.lora_path)),
                Err(reply) => {
                    let status = reply.status().as_u16();
                    let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
                    Err((status, String::from_utf8(bytes.into()).unwrap()))
                }
            };
            let expected = expected.map(|(name, path)| (name.to_owned(), path.to_owned()));
            assert_eq!(got, expected, "{label}");
        }

        for (name, altered) in [("\\ud800", true), ("\\ufffd", false), ("\u{fffd}", false)] {
            let body = format!(r#"{{"lora_name": "{name}", "lora_path": "p"}}"#);
            let headers = [(header::CONTENT_TYPE, "application/json".parse().unwrap())];
            let read = LoraLoadRequest::from_body(&HeaderMap::from_iter(headers), body.as_bytes());
            assert_eq!(read.unwrap().is_altered(body.as_bytes()), altered, "{body}");
        }
    }
}
