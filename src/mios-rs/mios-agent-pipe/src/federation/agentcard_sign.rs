// AI-hint: Signs agent cards with a passport key over their canonical JSON, and checks such signatures.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/agentcard_sign.py, src/mios-rs/mios-agent-pipe/src/identity/principal.rs, usr/libexec/mios/mios-mcp-server
use crate::{
    app::App,
    identity::principal::{b64decode, check_signature, passport_kid, passport_load_priv},
    py,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use serde_json::{json, Value};
use std::sync::Arc;

const ALGORITHM: &str = "EdDSA";
const SIGNATURES: &str = "signatures";

/// Sorted keys, no spaces, non-ASCII text kept: what the card and the agent passport are signed over.
pub fn jcs_canonicalize(value: &Value) -> Vec<u8> {
    py::json(value).compact(true, false).into_bytes()
}

/// The card without these members.
fn without(card: &Value, members: &[&str]) -> Value {
    let mut payload = card.as_object().cloned().unwrap_or_default();
    payload.retain(|name, _| !members.contains(&name.as_str()));
    Value::Object(payload)
}

/// The RFC 7515 signing input: the protected header and the canonical card without its signatures.
fn signing_input(protected: &str, payload: &[u8]) -> String {
    format!("{protected}.{}", URL_SAFE_NO_PAD.encode(payload))
}

/// `{"protected", "signature"}` for the card's `signatures`, or None without a key.
pub fn agent_card_signature(app: &Arc<App>, card: &Value) -> Option<Value> {
    passport_load_priv(app).map(|key| sign_agent_card(card, &key, &passport_kid(app)))
}

/// `agent_card_signature` with the caller's own key, whose id is `kid`.
pub fn sign_agent_card(card: &Value, key: &SigningKey, kid: &str) -> Value {
    let header = jcs_canonicalize(&json!({"alg": ALGORITHM, "kid": kid}));
    let protected = URL_SAFE_NO_PAD.encode(header);
    let payload = jcs_canonicalize(&without(card, &[SIGNATURES]));
    let signature = key.sign(signing_input(&protected, &payload).as_bytes());
    json!({
        "protected": protected,
        "signature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
    })
}

/// (verdict, reason) for the first signature of a card as its sender wrote it, under the key on file for that sender;
/// the verdict is None for an unsigned card.
pub fn verify_sent_card(card: &py::Kept, key: Option<&VerifyingKey>) -> (Option<bool>, String) {
    let rows = card.value[SIGNATURES].as_array();
    let Some(entry) = rows.and_then(|rows| rows.first()) else {
        return (None, "unsigned".into());
    };
    // The last is our own note of where the card came from.
    let payload = without(&card.value, &[SIGNATURES, "_fetched_from"]);
    // What Python cannot write as UTF-8, it cannot check either.
    let readable = card.has_str(&payload) && !card.odd_key;
    let text = String::from_utf8_lossy(&jcs_canonicalize(&payload)).into_owned();
    let payload = readable.then(|| card.dumped(&text));
    match check_entry(&card.plain(entry.clone()), payload, key) {
        Ok(()) => (Some(true), "ok".into()),
        Err(reason) => (Some(false), reason),
    }
}

fn check_entry(
    entry: &Value,
    payload: Option<String>,
    key: Option<&VerifyingKey>,
) -> Result<(), String> {
    let field = |name: &str| {
        Some(&entry[name])
            .filter(|value| py::truthy(value))
            .map(py::str)
            .ok_or("malformed_signature")
    };
    let (protected, signature) = (field("protected")?, field("signature")?);
    let header: Value = b64url_decode(&protected)
        .ok()
        .and_then(|header| py::loads_bytes(&header).ok())
        .ok_or("bad_protected_header")?;
    if header["alg"] != ALGORITHM {
        return Err(format!("unsupported_alg:{}", py::str(&header["alg"])));
    }
    let key = key.ok_or("no_public_key")?;
    let signature = b64url_decode(&signature).map_err(|e| format!("verify_error:{e}"))?;
    let payload = payload.ok_or("verify_error:a value cannot be read exactly")?;
    let input = signing_input(&protected, payload.as_bytes());
    check_signature(key, input.as_bytes(), &signature)
}

/// `base64.urlsafe_b64decode` after its padding is put back.
fn b64url_decode(text: &str) -> Result<Vec<u8>, String> {
    let padding = "=".repeat((4 - text.len() % 4) % 4);
    b64decode(&(text.replace('-', "+").replace('_', "/") + &padding))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::principal::{passport_load_public, tests::keyed_app};

    #[test]
    fn a_card_is_signed_as_the_python_does_and_checked() {
        let unkeyed = App::for_test("", &[("MIOS_PASSPORT_ENABLE", "false")]);
        assert_eq!(agent_card_signature(&unkeyed, &json!({})), None, "no key");

        let (_dir, app) = keyed_app();
        let key = passport_load_public(&app, "agent-pipe").unwrap();
        let card =
            json!({"name": "MiOS – é", "version": 1.0, "skills": [{"id": "x"}], "signatures": [1]});
        let good = json!({
            "protected": "eyJhbGciOiJFZERTQSIsImtpZCI6ImFnZW50LXBpcGUtdjMifQ",
            "signature": "ku4UCsIO79SJ6ypmk10jgR3rVt17peH26RUNxYmIoPsjP2r9cy8dPbnStcGSWBDjPqNv29xFCPpafy-hG7i9BA",
        });
        assert_eq!(
            agent_card_signature(&app, &card).as_ref(),
            Some(&good),
            "the signature"
        );
        let header = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let rows = json!([
            ["MiOS – é", [good], true, "ok"],
            ["Other", [good], false, "invalid_signature"],
            ["MiOS – é", null, null, "unsigned"],
            ["MiOS – é", [], null, "unsigned"],
            ["MiOS – é", [3], false, "malformed_signature"],
            ["MiOS – é", [{"protected": "a", "signature": "b"}], false, "bad_protected_header"],
            ["MiOS – é", [{"protected": header(r#"{"alg":"none"}"#), "signature": "b"}], false, "unsupported_alg:none"],
            ["MiOS – é", [{"protected": header("[]"), "signature": "b"}], false, "unsupported_alg:None"],
            ["MiOS – é", [{"protected": good["protected"], "signature": "abc"}], false, "invalid_signature"],
        ]);
        for row in rows.as_array().unwrap() {
            let mut card = card.clone();
            card["name"] = row[0].clone();
            card["signatures"] = row[1].clone();
            let sent = py::Kept::whole(card.to_string().as_bytes()).unwrap();
            let (verdict, reason) = verify_sent_card(&sent, Some(&key));
            assert_eq!(json!([verdict, reason]), json!([row[2], row[3]]), "{row}");
        }

        let other_key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]).verifying_key();
        // Cards as they arrive. The signature is the Python's over {"at":[123456789012345678901,1e+16,-1.5,"é"],"name":"X"}.
        let signed = r#"{"protected":"eyJhbGciOiJFZERTQSIsImtpZCI6InYxIn0","signature":"LP9Q36je21KB2WJLYQiHVI_5IKHhFGCYwa1p2rR1ddLGS8reYYqJXsXhct__61UYqkMI0vzuyVjrqSDw1I6oAw"}"#;
        for (label, card, key, reason) in [
            (
                "signed",
                r#"{"name":"X", "at":[123456789012345678901,1e16,-1.5,"\u00e9"],"#,
                Some(&key),
                "ok",
            ),
            (
                "our own note",
                r#"{"_fetched_from":"y","name":"X","at":[123456789012345678901,1e16,-1.5,"é"],"#,
                Some(&key),
                "ok",
            ),
            (
                "another key",
                r#"{"name":"X","at":[123456789012345678901,1e16,-1.5,"é"],"#,
                Some(&other_key),
                "invalid_signature",
            ),
            (
                "no key",
                r#"{"name":"X","at":[123456789012345678901,1e16,-1.5,"é"],"#,
                None,
                "no_public_key",
            ),
            (
                "another number",
                r#"{"name":"X","at":[123456789012345678902,1e16,-1.5,"é"],"#,
                Some(&key),
                "invalid_signature",
            ),
            (
                "a word more",
                r#"{"name":"X","at":[123456789012345678901,1e16,-1.5,"é"],"b":1,"#,
                Some(&key),
                "invalid_signature",
            ),
            (
                "half a character",
                r#"{"name":"\ud800","#,
                Some(&key),
                "verify_error:a value cannot be read exactly",
            ),
            (
                "half a character in a name",
                r#"{"\ud800":1,"#,
                Some(&key),
                "verify_error:a value cannot be read exactly",
            ),
        ] {
            let text = format!(r#"{card}"signatures":[{signed}]}}"#);
            let sent = py::Kept::whole(text.as_bytes()).unwrap();
            let (verdict, said) = verify_sent_card(&sent, key);
            assert_eq!((verdict, &*said), (Some(reason == "ok"), reason), "{label}");
        }
    }
}
