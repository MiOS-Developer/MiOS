// AI-hint: Scoped native MiOS daemon/relay head supervision state machine with typed worker transitions, deduplicated receipts, bounded wake/reconcile, busy-head deferral, and quiescence.
// AI-related: tools/native/mios-agent-relay/src/main.rs, tools/native/mios-agent-relay/src/workspace_hook.rs, usr/libexec/mios/mios-workspace-guard, tests/test-workspace-supervision.py
// AI-functions: cli_main, handle_request, ack_transport_receipt
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA_VERSION: &str = "mios.workspace.supervision.v1";
const MAX_RECEIPTS: usize = 512;

/// Strict separation of transport receipt state from worker job completion
/// (grounded in upstream relay_contract.rs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptState {
    Stored,
    Delivered,
    RecipientAck,
}

impl ReceiptState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::Delivered => "delivered",
            Self::RecipientAck => "recipient_ack",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "stored" => Ok(Self::Stored),
            "delivered" => Ok(Self::Delivered),
            "recipient_ack" => Ok(Self::RecipientAck),
            other => Err(format!("invalid receipt_state: {other:?}")),
        }
    }
}

/// Distinct typed worker lifecycle states.
/// Bare shell startup (Idle) and transport ACK never imply Running or Done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    Idle,
    Running,
    AuthNeeded,
    BlockedBackend,
    Failed,
    Exited,
    Done,
}

impl WorkerState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::AuthNeeded => "auth_needed",
            Self::BlockedBackend => "blocked_backend",
            Self::Failed => "failed",
            Self::Exited => "exited",
            Self::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "idle" => Ok(Self::Idle),
            "running" => Ok(Self::Running),
            "auth_needed" => Ok(Self::AuthNeeded),
            "blocked_backend" => Ok(Self::BlockedBackend),
            "failed" => Ok(Self::Failed),
            "exited" => Ok(Self::Exited),
            "done" => Ok(Self::Done),
            other => Err(format!("invalid worker state: {other:?}")),
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Failed | Self::Exited | Self::Done)
    }

    pub fn is_actionable(self) -> bool {
        matches!(
            self,
            Self::AuthNeeded | Self::BlockedBackend | Self::Failed | Self::Exited | Self::Done
        )
    }
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn valid_pane_id(s: &str) -> bool {
    s.len() > 1 && s.starts_with('%') && s[1..].bytes().all(|b| b.is_ascii_digit())
}

fn sanitize_line(s: &str, max_len: usize) -> String {
    s.chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(max_len)
        .collect()
}

pub fn ack_transport_receipt(
    current: ReceiptState,
    authenticated_recipient: bool,
) -> Result<ReceiptState, &'static str> {
    if !authenticated_recipient {
        return Err("wrong_recipient");
    }
    match current {
        ReceiptState::Stored => Err("delivery_not_observed"),
        ReceiptState::Delivered | ReceiptState::RecipientAck => Ok(ReceiptState::RecipientAck),
    }
}

pub fn empty_state() -> Value {
    json!({
        "schema": SCHEMA_VERSION,
        "next_seq": 1,
        "heads": {},
        "jobs": {},
        "receipts": [],
    })
}

pub fn load_state(path: &Path) -> Result<Value, String> {
    if !path.exists() {
        return Ok(empty_state());
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if raw.trim().is_empty() {
        return Ok(empty_state());
    }
    let mut val: Value =
        serde_json::from_str(&raw).map_err(|e| format!("invalid supervision state: {e}"))?;
    if !val.is_object() {
        return Err("supervision state must be a JSON object".into());
    }
    if val["heads"].as_object().is_none() {
        val["heads"] = json!({});
    }
    if val["jobs"].as_object().is_none() {
        val["jobs"] = json!({});
    }
    if val["receipts"].as_array().is_none() {
        val["receipts"] = json!([]);
    }
    if val["next_seq"].as_u64().unwrap_or(0) == 0 {
        val["next_seq"] = json!(1);
    }
    val["schema"] = json!(SCHEMA_VERSION);
    Ok(val)
}

pub fn save_state_atomic(path: &Path, state: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(parent)
            .map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let payload = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    file.write_all(&payload).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn count_active_jobs(jobs: &Map<String, Value>, head_id: &str) -> usize {
    jobs.values()
        .filter(|j| {
            j["head_id"].as_str() == Some(head_id)
                && j["state"]
                    .as_str()
                    .and_then(|s| WorkerState::parse(s).ok())
                    .map(|ws| !ws.is_terminal())
                    .unwrap_or(true)
        })
        .count()
}

pub fn register_head(
    state: &mut Value,
    head_id: &str,
    head_pane: &str,
    socket: &str,
    busy: bool,
    now: u64,
) -> Result<Value, String> {
    if head_id.is_empty() || head_id.len() > 160 {
        return Err("invalid head_id".into());
    }
    if !valid_pane_id(head_pane) {
        return Err("invalid head_pane".into());
    }
    if !Path::new(socket).is_absolute() {
        return Err("socket must be an absolute path".into());
    }
    let heads = state["heads"]
        .as_object_mut()
        .ok_or("missing heads table")?;
    let rec = heads.entry(head_id.to_string()).or_insert_with(|| {
        json!({
            "head_id": head_id,
            "head_pane": head_pane,
            "socket": socket,
            "busy": busy,
            "outstanding_wake": Value::Null,
            "deferred_receipt_ids": [],
            "quiescent": true,
            "last_reconcile_ts": now,
        })
    });
    rec["head_pane"] = json!(head_pane);
    rec["socket"] = json!(socket);
    rec["busy"] = json!(busy);
    Ok(rec.clone())
}

/// Reconcile ONLY active assigned jobs belonging to a registered workspace head.
/// Enforces:
/// - Transport ACK alone never upgrades a job to Done.
/// - Bare shell / Idle never marks work completed or triggers a wake.
/// - Duplicate transitions are coalesced and never re-wake the head.
/// - At most ONE outstanding wake per registered head.
/// - Never interrupts a busy head (defers wake until head becomes idle).
/// - Quiesces cleanly when no active jobs or unacknowledged receipts remain.
pub fn reconcile(
    state: &mut Value,
    head_id: &str,
    head_busy: bool,
    observations: &[Value],
    now: u64,
) -> Result<Value, String> {
    if state["heads"].get(head_id).is_none() {
        return Err("head_id is not registered".into());
    }
    state["heads"][head_id]["busy"] = json!(head_busy);
    state["heads"][head_id]["last_reconcile_ts"] = json!(now);

    let mut new_receipts: Vec<Value> = Vec::new();
    let mut ignored_foreign_jobs: usize = 0;

    for obs in observations {
        let obs_head = obs["head_id"].as_str().unwrap_or("");
        if obs_head != head_id {
            ignored_foreign_jobs += 1;
            continue;
        }
        let job_id = obs["job_id"].as_str().unwrap_or("");
        let pane_id = obs["pane_id"].as_str().unwrap_or("");
        if job_id.is_empty() || !valid_pane_id(pane_id) {
            return Err(format!("invalid job observation for {job_id:?}"));
        }
        let harness = sanitize_line(obs["harness"].as_str().unwrap_or(""), 48);
        let worker_state = WorkerState::parse(obs["state"].as_str().unwrap_or(""))?;
        let summary = sanitize_line(obs["summary"].as_str().unwrap_or(""), 240);
        let raw_evidence = obs["evidence_digest"].as_str().unwrap_or("").trim();
        let auth_challenge = obs["auth_challenge_id"]
            .as_str()
            .map(str::trim)
            .unwrap_or("");
        let transport_ack_only = obs["transport_ack_only"].as_bool().unwrap_or(false);
        let retry_suppressed = obs["retry_suppressed"].as_bool().unwrap_or(false)
            || worker_state == WorkerState::BlockedBackend;

        // Enforce relay_contract separation: transport ACK alone cannot claim Done.
        if transport_ack_only && worker_state == WorkerState::Done {
            return Err(format!(
                "job {job_id} cannot transition to done on transport ACK alone"
            ));
        }
        // Done requires non-empty evidence digest (shell startup != completion).
        if worker_state == WorkerState::Done && raw_evidence.is_empty() {
            return Err(format!(
                "job {job_id} done transition requires non-empty evidence_digest"
            ));
        }
        // AuthNeeded requires explicit observed challenge marker (no speculative auth).
        if worker_state == WorkerState::AuthNeeded && auth_challenge.is_empty() {
            return Err(format!(
                "job {job_id} auth_needed requires explicit observed auth_challenge_id"
            ));
        }

        let effective_digest = if raw_evidence.is_empty() {
            sha256_hex(&format!(
                "{job_id}|{pane_id}|{}|{auth_challenge}",
                worker_state.as_str()
            ))
        } else {
            sanitize_line(raw_evidence, 128)
        };

        let dedup_key = sha256_hex(&format!(
            "{head_id}|{job_id}|{pane_id}|{}|{effective_digest}|{auth_challenge}",
            worker_state.as_str()
        ));

        let prev_state = state["jobs"]
            .get(job_id)
            .and_then(|j| j["state"].as_str())
            .map(str::to_owned);
        let prev_dedup = state["jobs"]
            .get(job_id)
            .and_then(|j| j["last_dedup_key"].as_str())
            .unwrap_or("");
        if prev_dedup == dedup_key && prev_state.as_deref() == Some(worker_state.as_str()) {
            continue;
        }

        let started_ts = state["jobs"]
            .get(job_id)
            .and_then(|j| j["started_ts"].as_u64())
            .unwrap_or(now);
        let lane_id = sanitize_line(
            obs["lane_id"]
                .as_str()
                .filter(|l| !l.is_empty())
                .unwrap_or(job_id),
            64,
        );
        let seq = state["next_seq"].as_u64().unwrap_or(1);
        state["next_seq"] = json!(seq + 1);
        let receipt_id = format!("rcpt-{seq:06}-{}", &dedup_key[..8]);
        let actionable = worker_state.is_actionable();

        let receipt = json!({
            "receipt_id": receipt_id,
            "seq": seq,
            "ts": now,
            "head_id": head_id,
            "job_id": sanitize_line(job_id, 128),
            "pane_id": pane_id,
            "harness": harness,
            "from_state": prev_state,
            "to_state": worker_state.as_str(),
            "summary": summary,
            "evidence_digest": effective_digest,
            "dedup_key": dedup_key,
            "receipt_state": ReceiptState::Stored.as_str(),
            "actionable": actionable,
            "acknowledged": !actionable,
        });

        state["jobs"]
            .as_object_mut()
            .ok_or("missing jobs table")?
            .insert(
                job_id.to_string(),
                json!({
                    "job_id": job_id,
                    "head_id": head_id,
                    "pane_id": pane_id,
                    "harness": harness,
                    "state": worker_state.as_str(),
                    "last_dedup_key": dedup_key,
                    "last_receipt_id": receipt_id,
                    "updated_ts": now,
                    "started_ts": started_ts,
                    "lane_id": lane_id,
                    "retry_suppressed": retry_suppressed,
                }),
            );

        let receipts_arr = state["receipts"]
            .as_array_mut()
            .ok_or("missing receipts array")?;
        receipts_arr.push(receipt.clone());
        if receipts_arr.len() > MAX_RECEIPTS {
            let overflow = receipts_arr.len() - MAX_RECEIPTS;
            receipts_arr.drain(0..overflow);
        }

        if actionable {
            let deferred = state["heads"][head_id]["deferred_receipt_ids"]
                .as_array_mut()
                .ok_or("missing deferred_receipt_ids")?;
            if !deferred.iter().any(|v| v.as_str() == Some(&receipt_id)) {
                deferred.push(json!(receipt_id));
            }
        }
        new_receipts.push(receipt);
    }

    let active_jobs = count_active_jobs(state["jobs"].as_object().ok_or("missing jobs")?, head_id);

    let has_outstanding = !state["heads"][head_id]["outstanding_wake"].is_null();
    let mut wake_issued: Value = Value::Null;
    let mut delivered_batch: Vec<String> = Vec::new();

    let wake_suppressed_reason: Value = if has_outstanding {
        let pending: Vec<Value> = state["heads"][head_id]["deferred_receipt_ids"]
            .as_array_mut()
            .map(std::mem::take)
            .unwrap_or_default();
        if let Some(ids) = state["heads"][head_id]["outstanding_wake"]["receipt_ids"].as_array_mut()
        {
            for rid in pending {
                if !ids.contains(&rid) {
                    ids.push(rid);
                }
            }
        }
        json!("outstanding_wake_active")
    } else if head_busy {
        let has_deferred = state["heads"][head_id]["deferred_receipt_ids"]
            .as_array()
            .is_some_and(|a| !a.is_empty());
        if has_deferred {
            json!("head_busy")
        } else {
            Value::Null
        }
    } else {
        let batch: Vec<String> = state["heads"][head_id]["deferred_receipt_ids"]
            .as_array_mut()
            .map(|arr| {
                arr.drain(..)
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        if !batch.is_empty() {
            let wake_hash = sha256_hex(&format!("{head_id}|{now}|{}", batch.join(",")));
            let ticket = json!({
                "wake_id": format!("wake-{}", &wake_hash[..12]),
                "head_id": head_id,
                "created_ts": now,
                "receipt_ids": batch,
                "delivered": true,
                "receipt_state": ReceiptState::Delivered.as_str(),
            });
            delivered_batch = batch;
            state["heads"][head_id]["outstanding_wake"] = ticket.clone();
            wake_issued = ticket;
        }
        Value::Null
    };

    if !delivered_batch.is_empty() {
        if let Some(receipts_arr) = state["receipts"].as_array_mut() {
            for r in receipts_arr.iter_mut() {
                if r["receipt_id"]
                    .as_str()
                    .is_some_and(|id| delivered_batch.iter().any(|b| b == id))
                {
                    r["receipt_state"] = json!(ReceiptState::Delivered.as_str());
                }
            }
        }
    }

    let deferred_count = state["heads"][head_id]["deferred_receipt_ids"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let quiescent = active_jobs == 0
        && state["heads"][head_id]["outstanding_wake"].is_null()
        && deferred_count == 0;
    state["heads"][head_id]["quiescent"] = json!(quiescent);

    Ok(json!({
        "schema": SCHEMA_VERSION,
        "head_id": head_id,
        "head_pane": state["heads"][head_id]["head_pane"],
        "head_busy": head_busy,
        "active_jobs": active_jobs,
        "ignored_foreign_jobs": ignored_foreign_jobs,
        "new_transitions": new_receipts.len(),
        "new_receipts": new_receipts,
        "wake_issued": wake_issued,
        "outstanding_wake": state["heads"][head_id]["outstanding_wake"],
        "deferred_count": deferred_count,
        "wake_suppressed_reason": wake_suppressed_reason,
        "quiescent": quiescent,
        "should_stop_polling": quiescent,
    }))
}

pub fn ack_wake(
    state: &mut Value,
    head_id: &str,
    wake_id: &str,
    authenticated_head: bool,
) -> Result<Value, String> {
    if state["heads"].get(head_id).is_none() {
        return Err("head_id is not registered".into());
    }
    let ticket = state["heads"][head_id]["outstanding_wake"].clone();
    if ticket.is_null() {
        return Err("no outstanding wake for head".into());
    }
    if ticket["wake_id"].as_str() != Some(wake_id) {
        return Err("wake_id mismatch".into());
    }
    let current = ReceiptState::parse(ticket["receipt_state"].as_str().unwrap_or(""))?;
    let next_state = ack_transport_receipt(current, authenticated_head).map_err(str::to_string)?;
    let acked_ids: Vec<String> = ticket["receipt_ids"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    if let Some(receipts_arr) = state["receipts"].as_array_mut() {
        for r in receipts_arr.iter_mut() {
            if r["receipt_id"]
                .as_str()
                .is_some_and(|id| acked_ids.iter().any(|a| a == id))
            {
                r["receipt_state"] = json!(next_state.as_str());
                r["acknowledged"] = json!(true);
            }
        }
    }
    state["heads"][head_id]["outstanding_wake"] = Value::Null;

    let active_jobs = count_active_jobs(state["jobs"].as_object().ok_or("missing jobs")?, head_id);
    let deferred_count = state["heads"][head_id]["deferred_receipt_ids"]
        .as_array()
        .map(Vec::len)
        .unwrap_or(0);
    let quiescent = active_jobs == 0 && deferred_count == 0;
    state["heads"][head_id]["quiescent"] = json!(quiescent);

    Ok(json!({
        "schema": SCHEMA_VERSION,
        "head_id": head_id,
        "wake_id": wake_id,
        "receipt_state": next_state.as_str(),
        "acknowledged_receipts": acked_ids,
        "quiescent": quiescent,
        "note": "recipient_ack confirms head receipt only; job completion remains separate"
    }))
}

/// Advisory checkpoint reconciliation grounded in 03-agents-supervision/monitor_policy.py.
/// Produces at most one deterministic advisory event_id per (workspace, task_id, worker_id,
/// revision, generation, reason); never executes a task, claims a lease, or advances state.
pub fn reconcile_checkpoint(request: &Value) -> Result<Value, String> {
    let task = &request["checkpoint"];
    let observed = &request["observation"];
    let now = request["now"].as_i64().ok_or("missing now")?;
    let max_age_s = request["max_age_s"].as_i64().ok_or("missing max_age_s")?;
    let stalled_s = request["stalled_s"].as_i64().ok_or("missing stalled_s")?;
    let delivery_s = request["delivery_s"].as_i64().ok_or("missing delivery_s")?;
    if max_age_s <= 0 || stalled_s <= 0 || delivery_s <= 0 {
        return Err("invalid monitor policy".into());
    }
    let workspace = task["workspace"]
        .as_str()
        .ok_or("missing checkpoint.workspace")?;
    let obs_workspace = observed["workspace"]
        .as_str()
        .ok_or("missing observation.workspace")?;
    if obs_workspace != workspace {
        return Err("workspace mismatch".into());
    }
    let task_id = task["task_id"]
        .as_str()
        .ok_or("missing checkpoint.task_id")?;
    let worker_id = task["worker_id"]
        .as_str()
        .ok_or("missing checkpoint.worker_id")?;
    let revision = task["revision"]
        .as_str()
        .ok_or("missing checkpoint.revision")?;
    let state = task["state"].as_str().ok_or("missing checkpoint.state")?;
    if !matches!(
        state,
        "queued" | "running" | "blocked" | "handoff" | "complete"
    ) {
        return Err("unknown checkpoint state".into());
    }
    let progress_at = task["progress_at"]
        .as_i64()
        .ok_or("missing checkpoint.progress_at")?;
    let generation = task["generation"]
        .as_i64()
        .ok_or("missing checkpoint.generation")?;
    let observed_at = observed["observed_at"]
        .as_i64()
        .ok_or("missing observation.observed_at")?;
    if progress_at < 0 || generation < 0 || now < 0 || observed_at < 0 || progress_at > now {
        return Err("invalid checkpoint clock/generation".into());
    }
    if state == "complete" {
        return Ok(json!({"schema": SCHEMA_VERSION, "notice": Value::Null}));
    }
    let source_ok = observed["source_ok"].as_bool().unwrap_or(false);
    let online = observed["online"].as_bool();
    let pending = observed["pending"].as_i64();
    let reason: Option<&'static str> = if !source_ok
        || observed_at > now
        || now - observed_at > max_age_s
        || online.is_none()
        || pending.is_none()
        || pending.is_some_and(|p| p < 0)
    {
        Some("source_unavailable")
    } else if state == "handoff" {
        Some("review_handoff")
    } else if online == Some(false) {
        Some("worker_offline")
    } else if pending.unwrap_or(0) > 0 && state == "queued" && now - progress_at >= delivery_s {
        Some("delivery_pending")
    } else if state == "running" && now - progress_at >= stalled_s {
        Some("checkpoint_stale")
    } else {
        None
    };
    let Some(reason) = reason else {
        return Ok(json!({"schema": SCHEMA_VERSION, "notice": Value::Null}));
    };
    let key = serde_json::to_string(&json!([
        workspace, task_id, worker_id, revision, generation, reason
    ]))
    .map_err(|e| e.to_string())?;
    let event_id = sha256_hex(&key);
    Ok(json!({
        "schema": SCHEMA_VERSION,
        "notice": {
            "event_id": event_id,
            "reason": reason,
            "advisory_only": true,
        }
    }))
}

pub fn handle_request(state: &mut Value, request: &Value, now: u64) -> Result<Value, String> {
    let action = request["action"]
        .as_str()
        .ok_or("missing supervision action")?;
    match action {
        "reconcile_checkpoint" => reconcile_checkpoint(request),
        "register_head" => {
            let head_id = request["head_id"].as_str().ok_or("missing head_id")?;
            let head_pane = request["head_pane"].as_str().ok_or("missing head_pane")?;
            let socket = request["socket"].as_str().ok_or("missing socket")?;
            let busy = request["busy"].as_bool().unwrap_or(false);
            let rec = register_head(state, head_id, head_pane, socket, busy, now)?;
            Ok(json!({"ok": true, "head": rec}))
        }
        "reconcile" => {
            let head_id = request["head_id"].as_str().ok_or("missing head_id")?;
            let head_busy = request["head_busy"].as_bool().unwrap_or(false);
            let observations = request["observations"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            reconcile(state, head_id, head_busy, &observations, now)
        }
        "ack_wake" => {
            let head_id = request["head_id"].as_str().ok_or("missing head_id")?;
            let wake_id = request["wake_id"].as_str().ok_or("missing wake_id")?;
            let authenticated = request["authenticated_head"].as_bool().unwrap_or(false);
            ack_wake(state, head_id, wake_id, authenticated)
        }
        "status" => {
            let filter = request["head_id"].as_str();
            let heads: Vec<Value> = match filter {
                Some(id) => state["heads"].get(id).cloned().into_iter().collect(),
                None => state["heads"]
                    .as_object()
                    .map(|m| m.values().cloned().collect())
                    .unwrap_or_default(),
            };
            let jobs: Vec<Value> = state["jobs"]
                .as_object()
                .map(|m| {
                    m.values()
                        .filter(|j| filter.is_none() || j["head_id"].as_str() == filter)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({
                "schema": SCHEMA_VERSION,
                "heads": heads,
                "jobs": jobs,
                "receipt_count": state["receipts"].as_array().map(Vec::len).unwrap_or(0),
            }))
        }
        "release_lane" => {
            let lane = request["lane_id"].as_str().ok_or("missing lane_id")?;
            let jobs = state["jobs"].as_object_mut().ok_or("missing jobs table")?;
            let before = jobs.len();
            jobs.retain(|_, j| j["lane_id"].as_str() != Some(lane));
            Ok(json!({"ok": true, "lane_id": lane, "released": before - jobs.len()}))
        }
        other => Err(format!("unsupported supervision action: {other}")),
    }
}

// ---- per-lane HUD file ------------------------------------------------------
// Fields mirror the pane header (status_segment.rs render): compact is
// "<lane> <state> unread:<n>". `hud_state` mirrors status_segment.rs `state()`
// (private there); keep the two in step.

/// Header alias mapping, applied to the raw lane state the header would show.
pub fn hud_state(value: &str) -> &str {
    match value {
        "running" | "queued" | "waiting" | "blocked" | "parked" | "error" | "done" => value,
        "waiting sign-in" | "waiting-sign-in" | "waiting-signin" | "waiting-auth" => {
            "waiting sign-in"
        }
        "waiting-resume" => "blocked",
        _ => "unknown",
    }
}

/// Supervisor worker state -> raw header state (before `hud_state` aliasing).
fn raw_header_state(worker: &str) -> &'static str {
    match worker {
        "running" => "running",
        "idle" => "queued",
        "auth_needed" => "waiting-auth",
        "blocked_backend" => "waiting-resume",
        "failed" => "error",
        "exited" => "parked",
        "done" => "done",
        _ => "unknown",
    }
}

fn hud_file_name(lane: &str) -> Option<String> {
    let clean: String = lane
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(64)
        .collect();
    (!clean.is_empty() && !clean.starts_with('.')).then(|| format!("{clean}.hud"))
}

/// Queued messages addressed to `lane` in the relay's sibling state.json.
fn unread_count(dir: &Path, lane: &str) -> u64 {
    let Ok(f) = fs::File::open(dir.join("state.json")) else {
        return 0;
    };
    let mut raw = String::new();
    if f.take(8 * 1024 * 1024).read_to_string(&mut raw).is_err() {
        return 0;
    }
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|v| {
            v["messages"].as_array().map(|m| {
                m.iter()
                    .filter(|m| m["to"] == lane && m["status"] == "queued")
                    .count() as u64
            })
        })
        .unwrap_or(0)
}

pub fn render_hud(job: &Value, unread: u64, now: u64) -> Option<(String, Value)> {
    let lane = job["lane_id"].as_str().or(job["job_id"].as_str())?;
    let name = hud_file_name(lane)?;
    let harness = job["harness"].as_str().unwrap_or("");
    let state = hud_state(raw_header_state(job["state"].as_str().unwrap_or("")));
    let elapsed = job["started_ts"]
        .as_u64()
        .filter(|t| *t <= now)
        .map(|t| format!("{}s", now - t))
        .unwrap_or_else(|| "?".into());
    Some((
        name,
        json!({
            "lane": lane, "harness": harness, "state": state,
            "unread": unread, "elapsed": elapsed,
            "compact": format!("{lane} {state} unread:{unread}"),
            "wide": format!("{lane} {harness} {state} elapsed:{elapsed} unread:{unread}"),
        }),
    ))
}

/// Temp file (0600) + rename. `crash_before_rename` simulates a crash between
/// the two steps: the destination is never partially written.
fn write_hud_atomic(path: &Path, hud: &Value, crash_before_rename: bool) -> Result<(), String> {
    let tmp = path.with_extension(format!("hud.tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut f = opts
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    f.write_all(&serde_json::to_vec(hud).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())?;
    drop(f);
    if crash_before_rename {
        return Err("simulated crash before rename".into());
    }
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Rewrite the HUD file of every supervised lane; remove files of `released` lanes.
pub fn sync_hud_files(
    dir: &Path,
    state: &Value,
    released: &[String],
    now: u64,
) -> Result<(), String> {
    for lane in released {
        if let Some(name) = hud_file_name(lane) {
            match fs::remove_file(dir.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
    }
    for job in state["jobs"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        let lane = job["lane_id"]
            .as_str()
            .or(job["job_id"].as_str())
            .unwrap_or("");
        if let Some((name, hud)) = render_hud(job, unread_count(dir, lane), now) {
            write_hud_atomic(&dir.join(name), &hud, false)?;
        }
    }
    Ok(())
}

pub fn cli_main(args: &[String]) {
    if args.len() != 3 {
        eprintln!("Usage: mios-agent-relay --supervise STATE_PATH < request.json");
        std::process::exit(2);
    }
    let state_path = Path::new(&args[2]);
    let res = (|| -> Result<Value, String> {
        let mut raw = String::new();
        std::io::stdin()
            .take(2 * 1024 * 1024)
            .read_to_string(&mut raw)
            .map_err(|e| e.to_string())?;
        let request: Value =
            serde_json::from_str(&raw).map_err(|e| format!("invalid JSON request: {e}"))?;
        let mut state = load_state(state_path)?;
        let now = now_secs();
        let out = handle_request(&mut state, &request, now)?;
        save_state_atomic(state_path, &state)?;
        let released: Vec<String> = if request["action"] == "release_lane" {
            request["lane_id"]
                .as_str()
                .map(str::to_owned)
                .into_iter()
                .collect()
        } else {
            Vec::new()
        };
        if let Some(dir) = state_path.parent() {
            // HUD is advisory: a write failure must not fail supervision.
            if let Err(e) = sync_hud_files(dir, &state, &released, now) {
                eprintln!("lane hud: {e}");
            }
        }
        Ok(out)
    })();
    match res {
        Ok(v) => {
            println!(
                "{}",
                serde_json::to_string(&v).unwrap_or_else(|_| "{}".into())
            );
            std::process::exit(0);
        }
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(job_id: &str, pane: &str, state: &str) -> Value {
        json!({
            "job_id": job_id,
            "head_id": "head-1",
            "pane_id": pane,
            "harness": "codex",
            "state": state,
            "summary": format!("{job_id} -> {state}"),
            "evidence_digest": if state == "done" { "sha256:deadbeef" } else { "" },
            "auth_challenge_id": if state == "auth_needed" { json!("google-oauth-001") } else { Value::Null },
            "transport_ack_only": false,
            "retry_suppressed": false,
        })
    }

    #[test]
    fn dedup_bounded_wake_busy_deferral_and_quiescence() {
        let mut st = empty_state();
        register_head(
            &mut st,
            "head-1",
            "%1",
            "/tmp/tmux-1000/mios-human",
            false,
            10,
        )
        .unwrap();

        // Idle shell startup is NOT actionable and does NOT wake the head.
        let r0 = reconcile(&mut st, "head-1", false, &[obs("j1", "%24", "idle")], 11).unwrap();
        assert_eq!(r0["new_transitions"], 1);
        assert!(r0["wake_issued"].is_null());
        assert_eq!(r0["quiescent"], false);

        // AuthNeeded while head is BUSY: receipt persisted, wake deferred (never interrupts busy head).
        let r1 = reconcile(
            &mut st,
            "head-1",
            true,
            &[obs("j1", "%40", "auth_needed")],
            12,
        )
        .unwrap();
        assert_eq!(r1["new_transitions"], 1);
        assert!(r1["wake_issued"].is_null());
        assert_eq!(r1["wake_suppressed_reason"], "head_busy");
        assert_eq!(r1["deferred_count"], 1);

        // Duplicate observation produces zero new transitions.
        let r1_dup = reconcile(
            &mut st,
            "head-1",
            true,
            &[obs("j1", "%40", "auth_needed")],
            13,
        )
        .unwrap();
        assert_eq!(r1_dup["new_transitions"], 0);

        // Head becomes idle -> exactly ONE wake emitted.
        let r2 = reconcile(&mut st, "head-1", false, &[], 14).unwrap();
        let wake_id = r2["wake_issued"]["wake_id"].as_str().unwrap().to_string();
        assert!(!wake_id.is_empty());

        // Second actionable event while wake is outstanding coalesces into the single wake (max 1).
        let r3 = reconcile(&mut st, "head-1", false, &[obs("j2", "%26", "failed")], 15).unwrap();
        assert!(r3["wake_issued"].is_null());
        assert_eq!(r3["wake_suppressed_reason"], "outstanding_wake_active");
        assert_eq!(
            r3["outstanding_wake"]["receipt_ids"]
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Wrong recipient cannot ACK wake.
        assert!(ack_wake(&mut st, "head-1", &wake_id, false).is_err());
        let ack = ack_wake(&mut st, "head-1", &wake_id, true).unwrap();
        assert_eq!(ack["receipt_state"], "recipient_ack");

        // Mark j1 Done -> emits new wake, ACK -> all jobs terminal -> quiescent!
        let r4 = reconcile(&mut st, "head-1", false, &[obs("j1", "%40", "done")], 16).unwrap();
        let wake2 = r4["wake_issued"]["wake_id"].as_str().unwrap().to_string();
        let ack2 = ack_wake(&mut st, "head-1", &wake2, true).unwrap();
        assert_eq!(ack2["quiescent"], true);
    }

    #[test]
    fn reject_transport_ack_as_done_and_speculative_auth() {
        let mut st = empty_state();
        register_head(
            &mut st,
            "head-1",
            "%1",
            "/tmp/tmux-1000/mios-human",
            false,
            10,
        )
        .unwrap();

        let mut bad_ack = obs("j1", "%24", "done");
        bad_ack["transport_ack_only"] = json!(true);
        assert!(reconcile(&mut st, "head-1", false, &[bad_ack], 11).is_err());

        let mut bad_done = obs("j1", "%24", "done");
        bad_done["evidence_digest"] = json!("");
        assert!(reconcile(&mut st, "head-1", false, &[bad_done], 12).is_err());

        let mut bad_auth = obs("j1", "%40", "auth_needed");
        bad_auth["auth_challenge_id"] = Value::Null;
        assert!(reconcile(&mut st, "head-1", false, &[bad_auth], 13).is_err());
    }

    #[test]
    fn backend_unavailable_parks_without_retry_loop() {
        let mut st = empty_state();
        register_head(
            &mut st,
            "head-1",
            "%1",
            "/tmp/tmux-1000/mios-human",
            false,
            10,
        )
        .unwrap();
        let r = reconcile(
            &mut st,
            "head-1",
            false,
            &[obs("j-local", "%26", "blocked_backend")],
            11,
        )
        .unwrap();
        assert_eq!(r["new_transitions"], 1);
        assert!(r["wake_issued"].is_object());
        assert_eq!(st["jobs"]["j-local"]["retry_suppressed"], true);
    }

    #[test]
    fn checkpoint_reconcile_advisory_reasons_and_dedup_event_id() {
        let req = json!({
            "action": "reconcile_checkpoint",
            "now": 1000,
            "max_age_s": 60,
            "stalled_s": 120,
            "delivery_s": 30,
            "checkpoint": {
                "workspace": "mios-x570",
                "task_id": "MOD-RELAY-06",
                "worker_id": "w6",
                "revision": "1937e325",
                "state": "running",
                "progress_at": 800,
                "generation": 2
            },
            "observation": {
                "workspace": "mios-x570",
                "observed_at": 990,
                "source_ok": true,
                "online": true,
                "pending": 0,
                "pane_present": true
            }
        });
        let a = reconcile_checkpoint(&req).unwrap();
        let b = reconcile_checkpoint(&req).unwrap();
        assert_eq!(a["notice"]["reason"], "checkpoint_stale");
        assert_eq!(a["notice"]["event_id"], b["notice"]["event_id"]);

        // Complete task never produces an advisory wake.
        let mut done_req = req.clone();
        done_req["checkpoint"]["state"] = json!("complete");
        assert!(reconcile_checkpoint(&done_req).unwrap()["notice"].is_null());

        // Foreign workspace is rejected.
        let mut foreign = req.clone();
        foreign["observation"]["workspace"] = json!("other-ws");
        assert!(reconcile_checkpoint(&foreign).is_err());

        // Stale observation triggers source_unavailable.
        let mut stale = req.clone();
        stale["observation"]["observed_at"] = json!(900);
        assert_eq!(
            reconcile_checkpoint(&stale).unwrap()["notice"]["reason"],
            "source_unavailable"
        );
    }

    fn hud_job(lane: &str, worker: &str) -> Value {
        json!({"job_id":"j1","lane_id":lane,"harness":"claude","state":worker,"started_ts":50})
    }

    #[test]
    fn hud_file_fields_match_header_for_waiting_states() {
        // Expected strings are the header's own output (status_segment.rs tests).
        for (worker, want) in [
            ("auth_needed", "waiting sign-in"),
            ("blocked_backend", "blocked"),
        ] {
            let (name, hud) = render_hud(&hud_job("lane-12", worker), 0, 100).unwrap();
            assert_eq!(name, "lane-12.hud");
            assert_eq!(hud["state"], want);
            assert_eq!(hud["compact"], format!("lane-12 {want} unread:0"));
            assert_eq!(hud["elapsed"], "50s");
            assert_eq!(hud["harness"], "claude");
        }
        assert!(render_hud(&hud_job("../x", "running"), 2, 100).unwrap().0 == "x.hud");
        assert!(render_hud(&hud_job("..", "running"), 0, 100).is_none());
    }

    #[test]
    fn hud_crash_between_temp_and_rename_leaves_no_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lane-12.hud");
        assert!(write_hud_atomic(&path, &json!({"state":"new"}), true).is_err());
        assert!(!path.exists());
        write_hud_atomic(&path, &json!({"state":"old"}), false).unwrap();
        assert!(write_hud_atomic(&path, &json!({"state":"new"}), true).is_err());
        let kept: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(kept["state"], "old");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn hud_release_removes_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = empty_state();
        state["jobs"]["j1"] = hud_job("lane-12", "running");
        sync_hud_files(dir.path(), &state, &[], 100).unwrap();
        assert!(dir.path().join("lane-12.hud").exists());
        let out = handle_request(
            &mut state,
            &json!({"action":"release_lane","lane_id":"lane-12"}),
            101,
        )
        .unwrap();
        assert_eq!(out["released"], 1);
        sync_hud_files(dir.path(), &state, &["lane-12".into()], 101).unwrap();
        assert!(!dir.path().join("lane-12.hud").exists());
        // Releasing an absent lane is not an error.
        sync_hud_files(dir.path(), &state, &["lane-12".into()], 102).unwrap();
    }
}
