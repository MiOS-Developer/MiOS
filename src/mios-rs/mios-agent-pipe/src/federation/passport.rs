// AI-hint: Builds the Open Agent Passport document from the configuration and signs it when a key is set.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/federation/passport.py, usr/lib/mios/agent-pipe/mios_pipe/federation/a2a.py
use super::{agentcard_sign::jcs_canonicalize, payload_negotiation::build_reasoning_profile};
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

/// The text of a value that is set.
fn set(value: &Value) -> Option<String> {
    py::truthy(value).then(|| py::str(value))
}

fn public_domain(app: &App, ap: &Value) -> String {
    env_set(app, "MIOS_PUBLIC_DOMAIN")
        .or_else(|| set(&ap["domain"]))
        .or_else(|| set(&toml_section(app, "a2a")["public_domain"]))
        .unwrap_or_else(|| "localhost".into())
}

/// Whom this node answers to, what it may do and how it handles data, as the agent card and the passport say it.
/// It holds no measure of quality: peers keep their own.
pub fn build_agent_identity_profile(app: &App) -> Value {
    let ap = toml_section(app, "agent_passport");
    let a2a = toml_section(app, "a2a");
    let text = |key: &str, default: &str| set(&ap[key]).unwrap_or_else(|| default.to_owned());
    let list = |key: &str, default: &[&str]| -> Vec<String> {
        if !py::truthy(&ap[key]) {
            return default.iter().map(ToString::to_string).collect();
        }
        let listed = ap[key].as_array().into_iter().flatten();
        let named = listed.filter_map(Value::as_str).map(py::strip);
        let named = named.filter(|name| !name.is_empty()).map(String::from);
        named.take(64).collect()
    };
    json!({
        "trust_domain": set(&ap["trust_domain"]).unwrap_or_else(|| public_domain(app, &ap)),
        "max_permission": text("max_permission", "interactive"),
        "capability_scopes": list("scope", &["assist.local", "tools.invoke", "web.search"]),
        "reasoning_profile": build_reasoning_profile(&json!({
            "effort": a2a["reasoning_effort"],
            "style": a2a["reasoning_style"],
            "max_output_tokens": a2a["reasoning_max_output_tokens"],
            "context_window": a2a["reasoning_context_window"],
            "model_tier": a2a["reasoning_model_tier"],
            "cost_hint": a2a["reasoning_cost_hint"],
            "capabilities": a2a["reasoning_capabilities"],
        })),
        "data_handling": {
            "classification": text("data_classification", "local-only"),
            "regions": list("regions", &["US"]),
            "subprocessors": list("subprocessors", &[]),
            "human_review_log": ap.get("human_review_log").is_none_or(py::truthy),
        },
    })
}

/// Signed when a signing key is configured, otherwise marked unsigned.
pub fn build_agent_passport(app: &Arc<App>) -> Value {
    let ap = toml_section(app, "agent_passport");
    let identity = toml_section(app, "identity");
    let text = |key: &str, default: &str| set(&ap[key]).unwrap_or_else(|| default.to_owned());
    let number = |key: &str, default: i64| py::int(&ap[key]).unwrap_or(default);
    let amount = |key: &str| py::float(&ap[key]).unwrap_or(0.0);

    let base = format!("http://localhost:{}", app.part::<Config>().port);
    let domain = public_domain(app, &ap);
    let profile = build_agent_identity_profile(app);
    let (reasoning, data) = (&profile["reasoning_profile"], &profile["data_handling"]);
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
            "reasoningProfile": reasoning,
            "capabilities": reasoning.get("capabilities").unwrap_or(&json!([])),
        },
        "authority": {
            "scope": profile["capability_scopes"],
            "max_permission": profile["max_permission"],
            "trust_domain": profile["trust_domain"],
            "spendCeiling": {
                "amount": amount("spend_ceiling_amount"),
                "currency": currency,
                "perEngagement": ap.get("spend_per_engagement").is_none_or(py::truthy),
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
            "dataClassification": data["classification"],
            "regions": data["regions"],
            "subprocessors": data["subprocessors"],
            "humanReviewLog": data["human_review_log"],
            "dataHandling": data,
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

    /// The Python service's documents, without their times: one without configuration, one for CONFIGURED.
    const DEFAULT: &str = r#"{"version": "0.1.0", "issuer": {"domain": "localhost", "legalName": "MiOS", "displayName": "MiOS AI", "logo": "https://localhost/favicon.svg", "signingKeyDns": "_agent-passport.localhost", "contact": {"email": "admin@localhost", "url": "https://localhost"}}, "agent": {"id": "localhost:MiOS AI", "displayName": "MiOS AI", "purpose": "Local agentic operating-system assistant (MiOS).", "model": "MiOS AI", "endpoints": {"rest": "http://localhost:18640/v1", "a2a": "http://localhost:18640/a2a"}, "reasoningProfile": {"effort": "medium", "style": "balanced"}, "capabilities": []}, "authority": {"scope": ["assist.local", "tools.invoke", "web.search"], "max_permission": "interactive", "trust_domain": "localhost", "spendCeiling": {"amount": 0.0, "currency": "USD", "perEngagement": true}, "humanInLoop": {"above": {"amount": 0.0, "currency": "USD"}, "escalation": "admin@localhost", "slaHours": 24}, "decisionAudit": "http://localhost:18640/a2a/contexts/{id}", "termsUrl": "https://localhost/terms"}, "counterparties": {"openTo": "allowlist"}, "compliance": {"dataClassification": "local-only", "regions": ["US"], "subprocessors": [], "humanReviewLog": true, "dataHandling": {"classification": "local-only", "regions": ["US"], "subprocessors": [], "human_review_log": true}}, "issuedAt": "I", "expiresAt": "E", "signature": {"alg": "ed25519", "keyId": "mios-ap-1", "value": ""}, "x-mios-unsigned": "WHY"}"#;
    const SIGNED: &str = r#"{"version": "0.1.0", "issuer": {"domain": "d.example", "legalName": "Örg", "displayName": "MiOS AI", "logo": "https://d.example/favicon.svg", "signingKeyDns": "_agent-passport.d.example", "contact": {"email": "e@x", "url": "https://d.example"}}, "agent": {"id": "d.example:M", "displayName": "M", "purpose": "Local agentic operating-system assistant (MiOS).", "model": "M", "endpoints": {"rest": "http://localhost:18640/v1", "a2a": "http://localhost:18640/a2a"}, "reasoningProfile": {"effort": "high", "style": "balanced", "costHint": 2.0, "capabilities": ["chat"]}, "capabilities": ["chat"]}, "authority": {"scope": ["one"], "max_permission": "read", "trust_domain": "home", "spendCeiling": {"amount": 5.0, "currency": "USD", "perEngagement": true}, "humanInLoop": {"above": {"amount": 0.0, "currency": "USD"}, "escalation": "e@x", "slaHours": 7}, "decisionAudit": "http://localhost:18640/a2a/contexts/{id}", "termsUrl": "https://d.example/terms"}, "counterparties": {"openTo": "allowlist"}, "compliance": {"dataClassification": "local-only", "regions": [], "subprocessors": ["s1"], "humanReviewLog": false, "dataHandling": {"classification": "local-only", "regions": [], "subprocessors": ["s1"], "human_review_log": false}}, "issuedAt": "I", "expiresAt": "E", "signature": {"alg": "ed25519", "keyId": "mios-ap-1", "value": ""}, "revocationListUrl": "https://r"}"#;
    const CONFIGURED: &str = r#"domain = "d.example"
scope = [" one ", 5, ""]
regions = "EU"
subprocessors = ["s1"]
max_permission = "read"
trust_domain = "home"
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
[a2a]
reasoning_effort = "high"
reasoning_cost_hint = 2
reasoning_capabilities = ["Chat"]
"#;

    #[test]
    fn the_document_is_the_python_one_and_signed_only_with_a_usable_key() {
        let dir = tempfile::tempdir().unwrap();
        let seed: [u8; 32] = std::array::from_fn(|at| at as u8);
        let encrypted = PRIVATE.replace("PRIVATE", "ENCRYPTED PRIVATE");
        let not_text = [b"\xe9\n", encrypted.as_bytes()].concat();
        // Where the path of the key comes from, what the file holds, and how many days the document is valid.
        for (label, from, content, days) in [
            ("no key", "", None, 90),
            ("pem", "environment", Some(PRIVATE.as_bytes()), 2),
            ("raw", "environment", Some(&seed[..]), 2),
            ("pem in the table", "table", Some(PRIVATE.as_bytes()), 90),
            ("short", "table", Some(b"too short"), 90),
            ("encrypted", "table", Some(encrypted.as_bytes()), 90),
            ("not text", "table", Some(&not_text), 90),
            ("missing", "table", None, 90),
        ] {
            let path = dir.path().join(label);
            if let Some(content) = content {
                std::fs::write(&path, content).unwrap();
            }
            let env = [("MIOS_AGENT_PASSPORT_KEY", path.to_str().unwrap())];
            let (more, env, expected) = match from {
                "environment" => (CONFIGURED.into(), &env[..], SIGNED),
                "table" => (format!("signing_key_path = {path:?}\n"), &[][..], DEFAULT),
                _ => (String::new(), &[][..], DEFAULT),
            };
            let toml = format!("[ports]\nagent_pipe = 18640\n[agent_passport]\n{more}");
            let mut doc = build_agent_passport(&App::for_test(&toml, env));
            let mut expected = expected.replace("WHY", UNSIGNED);
            if label.contains("pem") || label == "raw" {
                expected = expected.replace(&format!(r#", "x-mios-unsigned": "{UNSIGNED}""#), "");
                let value = doc["signature"]["value"].take();
                let signature = URL_SAFE_NO_PAD.decode(value.as_str().unwrap()).unwrap();
                doc["signature"]["value"] = "".into();
                let key = SigningKey::from_bytes(&seed).verifying_key();
                let checked = check_signature(&key, &jcs_canonicalize(&doc), &signature);
                assert_eq!(checked, Ok(()), "{label}");
            }
            let [issued, expires] = ["issuedAt", "expiresAt"].map(|key| {
                let time = std::mem::replace(&mut doc[key], key[..1].to_uppercase().into());
                let time = chrono::DateTime::parse_from_rfc3339(time.as_str().unwrap());
                time.unwrap().timestamp()
            });
            assert_eq!(expires - issued, days * 86400, "{label}");
            assert_eq!(py::dumps_utf8(&doc), expected, "{label}");
        }
    }
}
