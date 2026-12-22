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

/// The RFC 7515 signing input: the protected header and the card without its signatures.
fn signing_input(protected: &str, card: &Value) -> String {
    let mut payload = card.as_object().cloned().unwrap_or_default();
    payload.shift_remove(SIGNATURES);
    let payload = jcs_canonicalize(&Value::Object(payload));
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
    let signature = key.sign(signing_input(&protected, card).as_bytes());
    json!({
        "protected": protected,
        "signature": URL_SAFE_NO_PAD.encode(signature.to_bytes()),
    })
}

/// (verdict, reason) for the card's first signature under a key the caller trusts; the verdict is
/// None for an unsigned card.
pub fn verify_agent_card_signature(card: &Value, key: &VerifyingKey) -> (Option<bool>, String) {
    match card[SIGNATURES].as_array().and_then(|rows| rows.first()) {
        None => (None, "unsigned".into()),
        Some(entry) => match check_entry(card, entry, key) {
            Ok(()) => (Some(true), "ok".into()),
            Err(reason) => (Some(false), reason),
        },
    }
}

fn check_entry(card: &Value, entry: &Value, key: &VerifyingKey) -> Result<(), String> {
    let field = |name: &str| {
        Some(&entry[name])
            .filter(|value| py::truthy(value))
            .map(py::str)
            .ok_or("malformed_signature")
    };
    let (protected, signature) = (field("protected")?, field("signature")?);
    let header: Value = b64url_decode(&protected)
        .ok()
        .and_then(|header| serde_json::from_slice(&header).ok())
        .ok_or("bad_protected_header")?;
    if header["alg"] != ALGORITHM {
        return Err(format!("unsupported_alg:{}", py::str(&header["alg"])));
    }
    let signature = b64url_decode(&signature).map_err(|e| format!("verify_error:{e}"))?;
    check_signature(key, signing_input(&protected, card).as_bytes(), &signature)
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
    fn the_signature_is_the_python_one_and_verifies() {
        let (_dir, app) = keyed_app();
        let key = passport_load_public(&app, "agent-pipe").unwrap();
        let mut card =
            json!({"name": "MiOS – é", "version": 1.0, "skills": [{"id": "x"}], "signatures": [1]});
        let signature = agent_card_signature(&app, &card).unwrap();
        assert_eq!(
            signature,
            json!({
                "protected": "eyJhbGciOiJFZERTQSIsImtpZCI6ImFnZW50LXBpcGUtdjMifQ",
                "signature": "ku4UCsIO79SJ6ypmk10jgR3rVt17peH26RUNxYmIoPsjP2r9cy8dPbnStcGSWBDjPqNv29xFCPpafy-hG7i9BA",
            })
        );
        card["signatures"] = json!([signature]);
        assert_eq!(
            verify_agent_card_signature(&card, &key),
            (Some(true), "ok".into())
        );
        let mut changed = card.clone();
        changed["name"] = "Other".into();
        assert_eq!(
            verify_agent_card_signature(&changed, &key),
            (Some(false), "invalid_signature".into())
        );

        let header = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let good = &signature["protected"];
        for (signatures, verdict, reason) in [
            (json!(null), None, "unsigned"),
            (json!([]), None, "unsigned"),
            (json!([3]), Some(false), "malformed_signature"),
            (
                json!([{"protected": "a", "signature": "b"}]),
                Some(false),
                "bad_protected_header",
            ),
            (
                json!([{"protected": header(r#"{"alg":"none"}"#), "signature": "b"}]),
                Some(false),
                "unsupported_alg:none",
            ),
            (
                json!([{"protected": header("[]"), "signature": "b"}]),
                Some(false),
                "unsupported_alg:None",
            ),
            (
                json!([{"protected": good, "signature": "abc"}]),
                Some(false),
                "invalid_signature",
            ),
        ] {
            card["signatures"] = signatures;
            assert_eq!(
                verify_agent_card_signature(&card, &key),
                (verdict, reason.to_owned())
            );
        }
    }

    #[test]
    fn a_service_without_a_key_does_not_sign() {
        let app = App::for_test("", &[("MIOS_PASSPORT_ENABLE", "false")]);
        assert_eq!(agent_card_signature(&app, &json!({})), None);
    }
}
