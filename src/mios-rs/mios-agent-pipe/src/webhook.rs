// AI-hint: Checks the signature of incoming webhooks and recognises repeated deliveries; the route itself is in server/ops.rs.
// AI-related: usr/lib/mios/agent-pipe/mios_webhook.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs, tests/test-webhook-receiver.py
use crate::app::{App, Part};
use hmac::{Hmac, Mac};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    sync::{Mutex, PoisonError},
};

/// server.py's `_webhook_receiver`.
pub struct WebhookReceiver {
    /// MIOS_WEBHOOK_SECRET; empty means deliveries are not checked.
    secret: String,
    processed_keys: Mutex<HashSet<String>>,
}

impl Part for WebhookReceiver {
    fn build(app: &App) -> Self {
        Self {
            secret: app
                .env()
                .get("MIOS_WEBHOOK_SECRET")
                .cloned()
                .unwrap_or_default(),
            processed_keys: Mutex::default(),
        }
    }
}

/// What became of a delivery, with Python's `details` object.
#[derive(Clone, Debug, PartialEq)]
pub enum Ingested {
    /// The route answers 401 `{"error": "invalid_signature", "details": details}`.
    InvalidSignature(Value),
    /// The route answers 200 `{"status": "duplicate", **details}`.
    Duplicate(Value),
    /// The route answers 202 `{"status": "queued", **details}`.
    Queued(Value),
}

impl WebhookReceiver {
    /// The event type comes from the headers.
    pub fn ingest_webhook(
        &self,
        raw_body: &[u8],
        headers: &axum::http::HeaderMap,
        source: &str,
    ) -> Ingested {
        // The first of these headers that is not empty. Header bytes are Latin-1.
        let header = |names: [&str; 2]| {
            names
                .iter()
                .filter_map(|name| headers.get(*name))
                .find(|value| !value.is_empty())
                .map(|value| value.as_bytes().iter().map(|b| char::from(*b)).collect())
        };
        let signature: Option<String> = header(["x-hub-signature-256", "x-signature-256"]);
        if !self.secret.is_empty()
            && !signature.is_some_and(|text| signed(&self.secret, raw_body, &text))
        {
            crate::warning!("Webhook authentication failed for source={source}");
            return Ingested::InvalidSignature(
                json!({"error": "HMAC-SHA256 signature verification failed"}),
            );
        }
        let event_type: String =
            header(["x-github-event", "x-event-type"]).unwrap_or_else(|| "event".into());
        let key = format!(
            "{:x}",
            Sha256::new()
                .chain_update(format!("{source}:{event_type}:"))
                .chain_update(raw_body)
                .finalize()
        );
        let mut details =
            json!({"idempotency_key": key, "source": source, "event_type": event_type});
        let new = self
            .processed_keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone());
        if !new {
            crate::info!("Duplicate webhook event skipped: {key} (source={source})");
            return Ingested::Duplicate(details);
        }
        details["status"] = "queued".into();
        Ingested::Queued(details)
    }
}

/// Whether `signature`, hex digits with or without `sha256=` before them, is the body's HMAC. Compared in constant time.
fn signed(secret: &str, body: &[u8], signature: &str) -> bool {
    let text = signature.trim();
    let digits: Option<Vec<u8>> = text
        .strip_prefix("sha256=")
        .unwrap_or(text)
        .chars()
        .map(|c| c.to_digit(16).map(|digit| digit as u8))
        .collect();
    let Some(digits) = digits.filter(|digits| digits.len() == 64) else {
        return false;
    };
    let claimed: Vec<u8> = digits.chunks(2).map(|two| two[0] << 4 | two[1]).collect();
    Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .is_ok_and(|mac| mac.chain_update(body).verify_slice(&claimed).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "test-webhook-secret-key-32chars!";
    const BODY: &[u8] = br#"{"action": "opened", "issue": {"number": 42, "title": "Test Bug"}}"#;
    // The signatures, of SECRET and of another secret, and the keys are what the Python gives.
    const SIGNATURE: &str = "ab80b081a34f6993fd9288b028cf74cd2aa906d5068682f2b684987d48848701";
    const FOREIGN: &str = "35e9fa1380f4194dec94cf1b2725cd78bd1edd55d7c63d562947949722143fed";
    const ISSUES: &str = "83bcc06a9a10ea07c8569e02761f5d4c1b0fd3f4e2d7758c6d28224df9d05de5";
    const PUSH: &str = "a6eaaefa5eaf37eecf84453e85de331a1888985c3def05eaa826966ba83531c1";
    const T: &str = "f01ca4c7fd84893f320f5a793c7d8621af3a99b969e6d0ae6e8281507f123c6f";
    const EVENT: &str = "d1a17b1ff0705e654e47b895fa231282c689c5359ecc55e2d29176e50a004094";
    const BYTES: &str = "f3a7b43ca54a66c9c60cb230f403c803b6d3ed6c02d4b50a9281a23d17c8255f";

    #[test]
    fn signed_deliveries_are_queued_once_and_others_refused() {
        let (hub, plain) = ("x-hub-signature-256", "x-signature-256");
        let (github, other) = ("x-github-event", "x-event-type");
        let right = &*format!("sha256={SIGNATURE}");
        let upper = &*format!(" {} ", SIGNATURE.to_uppercase());
        let (queued, again, refused) = ("queued", "duplicate", "refused");
        let wrong = [
            ("an empty signature", String::new()),
            ("too short", "sha256=deadbeef".into()),
            ("no digits", "sha256=".into()),
            ("the prefix in capitals", format!("SHA256={SIGNATURE}")),
            ("a sign", format!("sha256=+{}", &SIGNATURE[1..])),
            ("too long", format!("{right}00")),
            ("one digit off", right.replace("ab80", "ab81")),
            ("another secret", FOREIGN.into()),
        ];
        let wrong = wrong
            .iter()
            .map(|(label, signature)| (*label, BODY, vec![(hub, &**signature)], refused, "", ""));
        // In this order: a refused delivery must not count as seen.
        #[rustfmt::skip]
        let signed = [
            ("no signature", BODY, vec![], refused, "", ""),
            ("another body", b"{}", vec![(hub, right)], refused, "", ""),
            ("the first header that has a value decides", BODY, vec![(hub, "bad"), (plain, right)], refused, "", ""),
            ("the other header, no event", BODY, vec![(plain, right)], queued, "event", EVENT),
            ("an event", BODY, vec![(hub, right), (github, "issues")], queued, "issues", ISSUES),
            ("the same again", BODY, vec![(hub, right), (github, "issues")], again, "issues", ISSUES),
            ("another event, without the prefix", BODY, vec![(hub, SIGNATURE), (github, "push")], queued, "push", PUSH),
            ("empty headers, capitals and spaces", BODY, vec![(hub, ""), (plain, upper), (github, ""), (other, "t")], queued, "t", T),
        ];
        let signed = wrong.chain(signed).collect();
        #[rustfmt::skip]
        let unsigned = vec![("no secret", &b"\xff"[..], vec![(plain, "bad")], queued, "event", BYTES)];
        for (secret, source, deliveries) in [(SECRET, "github", signed), ("", "x", unsigned)] {
            let receiver =
                App::for_test("", &[("MIOS_WEBHOOK_SECRET", secret)]).part::<WebhookReceiver>();
            for (label, body, sent, status, event_type, key) in deliveries {
                let sent = sent
                    .into_iter()
                    .map(|(name, value)| (name.try_into().unwrap(), value.parse().unwrap()))
                    .collect();
                let mut details =
                    json!({"idempotency_key": key, "source": source, "event_type": event_type});
                let expected = match status {
                    "queued" => {
                        details["status"] = "queued".into();
                        Ingested::Queued(details)
                    }
                    "duplicate" => Ingested::Duplicate(details),
                    _ => Ingested::InvalidSignature(
                        json!({"error": "HMAC-SHA256 signature verification failed"}),
                    ),
                };
                let got = receiver.ingest_webhook(body, &sent, source);
                assert_eq!(got, expected, "{label}");
            }
        }
        let unset = App::for_test("", &[]).part::<WebhookReceiver>();
        assert_eq!(unset.secret, "", "no setting is no secret");
    }
}
