// AI-hint: Tamper-evident SHA-256 hash chains over the event and session tables: stamping new rows, seeding from the database, verifying, and the verify route.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/observability/audit.py, usr/libexec/mios/mios-chain-verify
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::app::{App, Part};

/// Columns verify_chain needs from an event row.
pub const VERIFY_COLS: [&str; 8] = [
    "chain_seq",
    "prev_hash",
    "chain_hash",
    "source",
    "kind",
    "severity",
    "summary",
    "payload",
];
/// Columns verify_session_chain needs from a session row.
pub const SESSION_VERIFY_COLS: [&str; 7] = [
    "chain_seq",
    "prev_hash",
    "chain_hash",
    "id",
    "kind",
    "owui_chat_id",
    "meta",
];

/// The last link of one chain.
pub struct ChainHead {
    pub seq: i64,
    pub hash: String,
}

/// Both chain heads. None until seeded from the database; rows are not chained before that.
#[derive(Default)]
pub struct Chains {
    pub event: Mutex<Option<ChainHead>>,
    pub session: Mutex<Option<ChainHead>>,
}

impl Part for Chains {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

/// An event row with its chain columns added and the head advanced; unchanged when chaining is
/// off or unseeded, or when the row is already stamped.
pub fn stamp(app: &Arc<App>, fields: Value) -> Value {
    todo!("port")
}

/// `stamp` for a session row.
pub fn stamp_session(app: &Arc<App>, fields: Value) -> Value {
    todo!("port")
}

/// `{ok, checked, first_broken_seq}` for event rows in chain_seq order.
pub fn verify_chain(rows: &[Value]) -> Value {
    todo!("port")
}

/// `verify_chain` for session rows.
pub fn verify_session_chain(rows: &[Value]) -> Value {
    todo!("port")
}

pub fn seed_from_db<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

pub fn seed_session_from_db<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move { todo!("port") })
}

/// GET /v1/audit/chain/verify
pub fn router() -> axum::Router<Arc<App>> {
    todo!("port")
}
