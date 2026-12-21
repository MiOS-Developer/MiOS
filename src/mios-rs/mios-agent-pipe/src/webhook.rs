// AI-hint: Checks the signature of incoming webhooks and recognises repeated deliveries; the route itself is in server/ops.rs.
// AI-related: usr/lib/mios/agent-pipe/mios_webhook.py, src/mios-rs/mios-agent-pipe/src/server/ops.rs, tests/test-webhook-receiver.py
use crate::app::{App, Part};
use serde_json::Value;
use std::{collections::HashSet, sync::Mutex};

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
        todo!("port")
    }
}
