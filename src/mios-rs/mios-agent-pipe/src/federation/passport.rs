// AI-hint: Builds the Open Agent Passport document from the configuration and signs it when a key is set.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/passport.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py
use super::agentcard_sign::jcs_canonicalize;
use crate::{
    app::App,
    identity::principal::pem_block,
    kernel::config::{env_set, toml_section, Config},
    py, warning,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use ed25519_dalek::{pkcs8::DecodePrivateKey, Signer, SigningKey};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc};

const AGENT_PASSPORT_VERSION: &str = "0.1.0";

const UNSIGNED: &str = "UNSIGNED: provision an Ed25519 key via [agent_passport].signing_key_path (or MIOS_AGENT_PASSPORT_KEY) and publish the DNS TXT at signingKeyDns (v=ap1; kid=<keyId>; alg=ed25519; pk=<base64url-public-key>) to make this passport verifiable. The document is schema-valid as-is.";

/// Signed when a signing key is configured, otherwise marked unsigned.
pub fn build_agent_passport(app: &Arc<App>) -> Value {
    let ap = toml_section(app, "agent_passport");
    let identity = toml_section(app, "identity");
    let set = |value: &Value| py::truthy(value).then(|| py::str(value));
    let text = |key: &str, default: &str| set(&ap[key]).unwrap_or_else(|| default.to_owned());
    let list = |key: &str, default: Value| match &ap[key] {
        rows @ Value::Array(_) if py::truthy(rows) => rows.clone(),
        value if py::truthy(value) => json!([value]),
        _ => default,
    };
    let number = |key: &str, default: i64| py::int(&ap[key]).unwrap_or(default);
    let amount = |key: &str| py::float(&ap[key]).unwrap_or(0.0);
    let on = |key: &str| ap.get(key).is_none_or(py::truthy);

    let base = format!("http://localhost:{}", app.part::<Config>().port);
    let domain = env_set(app, "MIOS_PUBLIC_DOMAIN")
        .or_else(|| set(&ap["domain"]))
        .or_else(|| set(&toml_section(app, "a2a")["public_domain"]))
        .unwrap_or_else(|| "localhost".into());
    let agent = set(&toml_section(app, "ai")["agent_model"]).unwrap_or_else(|| "MiOS AI".into());
    let organization = set(&identity["org"]).unwrap_or_else(|| "MiOS".into());
    let email = set(&identity["email"]).unwrap_or_else(|| format!("admin@{domain}"));
    let currency = text("spend_currency", "USD");
    let issued = chrono::Utc::now();
    let expires = chrono::Duration::try_days(number("validity_days", 90))
        .and_then(|valid| issued.checked_add_signed(valid))
        .unwrap_or(issued);
    let utc = |time: chrono::DateTime<chrono::Utc>| time.format("%Y-%m-%dT%H:%M:%SZ").to_string();

    let mut doc = json!({
        "version": AGENT_PASSPORT_VERSION,
        "issuer": {
            "domain": domain,
            "legalName": text("legal_name", &organization),
            "displayName": text("display_name", "MiOS AI"),
            "logo": text("logo", &format!("https://{domain}/favicon.svg")),
            "signingKeyDns": text("signing_key_dns", &format!("_agent-passport.{domain}")),
            "contact": {
                "email": text("contact_email", &email),
                "url": text("contact_url", &format!("https://{domain}")),
            },
        },
        "agent": {
            "id": format!("{domain}:{agent}"),
            "displayName": agent,
            "purpose": text("purpose", "Local agentic operating-system assistant (MiOS)."),
            "model": agent,
            "endpoints": {"rest": format!("{base}/v1"), "a2a": format!("{base}/a2a")},
        },
        "authority": {
            "scope": list("scope", json!(["assist.local", "tools.invoke", "web.search"])),
            "spendCeiling": {
                "amount": amount("spend_ceiling_amount"),
                "currency": currency,
                "perEngagement": on("spend_per_engagement"),
            },
            "humanInLoop": {
                "above": {"amount": amount("hitl_above_amount"), "currency": currency},
                "escalation": text("escalation", &email),
                "slaHours": number("sla_hours", 24),
            },
            "decisionAudit": text("decision_audit", &format!("{base}/a2a/contexts/{{id}}")),
            "termsUrl": text("terms_url", &format!("https://{domain}/terms")),
        },
        "counterparties": {"openTo": text("open_to", "allowlist")},
        "compliance": {
            "dataClassification": text("data_classification", "local-only"),
            "regions": list("regions", json!(["US"])),
            "subprocessors": list("subprocessors", json!([])),
            "humanReviewLog": on("human_review_log"),
        },
        "issuedAt": utc(issued),
        "expiresAt": utc(expires),
        "signature": {"alg": "ed25519", "keyId": text("key_id", "mios-ap-1"), "value": ""},
    });
    if let Some(url) = set(&ap["revocation_list_url"]) {
        doc["revocationListUrl"] = url.into();
    }

    let key = env_set(app, "MIOS_AGENT_PASSPORT_KEY")
        .or_else(|| set(&ap["signing_key_path"]))
        .filter(|path| Path::new(path).is_file())
        .and_then(|path| {
            signing_key(&path)
                .map_err(|e| warning!("agent-passport signing failed: {e}"))
                .ok()
        });
    match key {
        Some(key) => {
            let signature = key.sign(&jcs_canonicalize(&doc));
            doc["signature"]["value"] = URL_SAFE_NO_PAD.encode(signature.to_bytes()).into();
        }
        None => doc["x-mios-unsigned"] = UNSIGNED.into(),
    }
    doc
}

/// A PEM key, or a file that ends with the 32 raw key bytes. The end of an unusable PEM file is no
/// key: it is guessable text.
fn signing_key(path: &str) -> Result<SigningKey, String> {
    let raw = std::fs::read(path).map_err(|e| e.to_string())?;
    if raw.windows(10).any(|bytes| bytes == b"-----BEGIN") {
        let pem = pem_block(&raw).ok_or("incomplete PEM block")?;
        return SigningKey::from_pkcs8_pem(&pem).map_err(|e| e.to_string());
    }
    raw.last_chunk::<32>()
        .map(SigningKey::from_bytes)
        .ok_or_else(|| "An Ed25519 private key is 32 bytes long".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::principal::{check_signature, tests::PRIVATE};

    const PORTS: &str = "[ports]\nagent_pipe = 18640\n";

    /// The Python service's document without configuration; UNSIGNED stands for that text.
    const DEFAULT: &str = r#"{"version": "0.1.0", "issuer": {"domain": "localhost", "legalName": "MiOS", "displayName": "MiOS AI", "logo": "https://localhost/favicon.svg", "signingKeyDns": "_agent-passport.localhost", "contact": {"email": "admin@localhost", "url": "https://localhost"}}, "agent": {"id": "localhost:MiOS AI", "displayName": "MiOS AI", "purpose": "Local agentic operating-system assistant (MiOS).", "model": "MiOS AI", "endpoints": {"rest": "http://localhost:18640/v1", "a2a": "http://localhost:18640/a2a"}}, "authority": {"scope": ["assist.local", "tools.invoke", "web.search"], "spendCeiling": {"amount": 0.0, "currency": "USD", "perEngagement": true}, "humanInLoop": {"above": {"amount": 0.0, "currency": "USD"}, "escalation": "admin@localhost", "slaHours": 24}, "decisionAudit": "http://localhost:18640/a2a/contexts/{id}", "termsUrl": "https://localhost/terms"}, "counterparties": {"openTo": "allowlist"}, "compliance": {"dataClassification": "local-only", "regions": ["US"], "subprocessors": [], "humanReviewLog": true}, "issuedAt": "I", "expiresAt": "E", "signature": {"alg": "ed25519", "keyId": "mios-ap-1", "value": ""}, "x-mios-unsigned": "UNSIGNED"}"#;

    /// The document without its times, which must be `days` apart.
    fn timeless(mut doc: Value, days: i64) -> Value {
        let time = |key: &str| {
            chrono::DateTime::parse_from_rfc3339(doc[key].as_str().unwrap())
                .unwrap()
                .timestamp()
        };
        assert_eq!(time("expiresAt") - time("issuedAt"), days * 86400);
        doc["issuedAt"] = "I".into();
        doc["expiresAt"] = "E".into();
        doc
    }

    #[test]
    fn the_defaults_are_the_python_document() {
        let doc = build_agent_passport(&App::for_test(PORTS, &[]));
        assert_eq!(
            py::dumps_utf8(&timeless(doc, 90)),
            DEFAULT.replace("UNSIGNED", UNSIGNED)
        );
    }

    #[test]
    fn a_configured_document_is_signed_over_its_canonical_text() {
        let dir = tempfile::tempdir().unwrap();
        let toml = format!(
            r#"{PORTS}
[agent_passport]
domain = "d.example"
scope = ["one"]
validity_days = 2
spend_ceiling_amount = 5
sla_hours = "7"
human_review_log = false
revocation_list_url = "https://r"
[identity]
org = "Örg"
email = "e@x"
[ai]
agent_model = "M"
"#
        );
        let seed: Vec<u8> = (0..32).collect();
        for (name, content) in [("pem", PRIVATE.as_bytes()), ("raw", &seed)] {
            let path = dir.path().join(name);
            std::fs::write(&path, content).unwrap();
            let env = [("MIOS_AGENT_PASSPORT_KEY", path.to_str().unwrap())];
            let mut doc = build_agent_passport(&App::for_test(&toml, &env));
            let signature = URL_SAFE_NO_PAD
                .decode(doc["signature"]["value"].as_str().unwrap())
                .unwrap();
            doc["signature"]["value"] = "".into();
            let key = SigningKey::from_bytes(seed.as_slice().try_into().unwrap());
            check_signature(&key.verifying_key(), &jcs_canonicalize(&doc), &signature).unwrap();
            assert_eq!(
                py::dumps_utf8(&timeless(doc, 2)),
                r#"{"version": "0.1.0", "issuer": {"domain": "d.example", "legalName": "Örg", "displayName": "MiOS AI", "logo": "https://d.example/favicon.svg", "signingKeyDns": "_agent-passport.d.example", "contact": {"email": "e@x", "url": "https://d.example"}}, "agent": {"id": "d.example:M", "displayName": "M", "purpose": "Local agentic operating-system assistant (MiOS).", "model": "M", "endpoints": {"rest": "http://localhost:18640/v1", "a2a": "http://localhost:18640/a2a"}}, "authority": {"scope": ["one"], "spendCeiling": {"amount": 5.0, "currency": "USD", "perEngagement": true}, "humanInLoop": {"above": {"amount": 0.0, "currency": "USD"}, "escalation": "e@x", "slaHours": 7}, "decisionAudit": "http://localhost:18640/a2a/contexts/{id}", "termsUrl": "https://d.example/terms"}, "counterparties": {"openTo": "allowlist"}, "compliance": {"dataClassification": "local-only", "regions": ["US"], "subprocessors": [], "humanReviewLog": false}, "issuedAt": "I", "expiresAt": "E", "signature": {"alg": "ed25519", "keyId": "mios-ap-1", "value": ""}, "revocationListUrl": "https://r"}"#
            );
        }
    }

    #[test]
    fn an_unusable_key_leaves_the_document_unsigned() {
        let dir = tempfile::tempdir().unwrap();
        let encrypted = PRIVATE.replace("PRIVATE", "ENCRYPTED PRIVATE");
        for (name, content) in [
            ("short", b"too short".to_vec()),
            ("encrypted", encrypted.clone().into_bytes()),
            ("not text", [b"\xe9\n", encrypted.as_bytes()].concat()),
            ("missing", Vec::new()),
        ] {
            let path = dir.path().join(name);
            if !content.is_empty() {
                std::fs::write(&path, content).unwrap();
            }
            let toml = format!("{PORTS}[agent_passport]\nsigning_key_path = {path:?}\n");
            let doc = build_agent_passport(&App::for_test(&toml, &[]));
            assert_eq!(doc["signature"]["value"], "", "{name}");
            assert_eq!(doc["x-mios-unsigned"], UNSIGNED, "{name}");
        }
    }
}
