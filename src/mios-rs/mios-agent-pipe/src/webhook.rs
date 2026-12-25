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
    use axum::http::HeaderMap;

    const SECRET: &str = "test-webhook-secret-key-32chars!";
    const BODY: &[u8] = br#"{"action": "opened", "issue": {"number": 42, "title": "Test Bug"}}"#;
    // The two keys and this signature are what the Python gives.
    const SIGNATURE: &str = "ab80b081a34f6993fd9288b028cf74cd2aa906d5068682f2b684987d48848701";
    const ISSUES_KEY: &str = "83bcc06a9a10ea07c8569e02761f5d4c1b0fd3f4e2d7758c6d28224df9d05de5";
    const T_KEY: &str = "f01ca4c7fd84893f320f5a793c7d8621af3a99b969e6d0ae6e8281507f123c6f";

    fn headers(rows: &[(&'static str, &str)]) -> HeaderMap {
        rows.iter()
            .map(|(name, value)| ((*name).try_into().unwrap(), value.parse().unwrap()))
            .collect()
    }

    #[test]
    fn a_signed_delivery_is_queued_once() {
        let app = App::for_test("", &[("MIOS_WEBHOOK_SECRET", SECRET)]);
        let receiver = app.part::<WebhookReceiver>();
        let sent = headers(&[
            ("x-hub-signature-256", &format!("sha256={SIGNATURE}")),
            ("x-github-event", "issues"),
        ]);
        let mut details =
            json!({"idempotency_key": ISSUES_KEY, "source": "github", "event_type": "issues"});
        let again = Ingested::Duplicate(details.clone());
        details["status"] = "queued".into();
        assert_eq!(
            receiver.ingest_webhook(BODY, &sent, "github"),
            Ingested::Queued(details)
        );
        assert_eq!(receiver.ingest_webhook(BODY, &sent, "github"), again);
        // Empty headers do not count, and the digits may be upper case and without the prefix.
        let sent = headers(&[
            ("x-hub-signature-256", ""),
            (
                "x-signature-256",
                &format!(" {} ", SIGNATURE.to_uppercase()),
            ),
            ("x-github-event", ""),
            ("x-event-type", "t"),
        ]);
        let Ingested::Queued(details) = receiver.ingest_webhook(BODY, &sent, "github") else {
            panic!("refused");
        };
        assert_eq!(
            (&details["idempotency_key"], &details["event_type"]),
            (&json!(T_KEY), &json!("t"))
        );
    }

    #[test]
    fn a_delivery_with_a_wrong_or_no_signature_is_refused() {
        let app = App::for_test("", &[("MIOS_WEBHOOK_SECRET", SECRET)]);
        let receiver = app.part::<WebhookReceiver>();
        let right = format!("sha256={SIGNATURE}");
        let refused = |body: &[u8], sent: &HeaderMap| {
            receiver.ingest_webhook(body, sent, "github")
                == Ingested::InvalidSignature(
                    json!({"error": "HMAC-SHA256 signature verification failed"}),
                )
        };
        assert!(refused(BODY, &HeaderMap::new()));
        assert!(refused(b"{}", &headers(&[("x-hub-signature-256", &right)])));
        for wrong in [
            "sha256=deadbeef",
            "sha256=",
            &format!("SHA256={SIGNATURE}"),
            &format!("sha256=+{}", &SIGNATURE[1..]),
            &format!("{right}00"),
            &right.replace("ab80", "ab81"),
        ] {
            assert!(
                refused(BODY, &headers(&[("x-hub-signature-256", wrong)])),
                "{wrong}"
            );
        }
        // The first header that has a value decides.
        assert!(refused(
            BODY,
            &headers(&[("x-hub-signature-256", "bad"), ("x-signature-256", &right)])
        ));
        // A refused delivery must not count as seen.
        assert!(matches!(
            receiver.ingest_webhook(BODY, &headers(&[("x-signature-256", &right)]), "github"),
            Ingested::Queued(_)
        ));
    }

    #[test]
    fn without_a_secret_nothing_is_checked() {
        let receiver = App::for_test("", &[]).part::<WebhookReceiver>();
        let Ingested::Queued(details) =
            receiver.ingest_webhook(b"\xff", &headers(&[("x-signature-256", "bad")]), "x")
        else {
            panic!("refused");
        };
        assert_eq!(details["event_type"], "event");
    }
}
