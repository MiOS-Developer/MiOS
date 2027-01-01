// AI-hint: Narrowly guarded native systemd timer/subscriber wake adapter built on supervision.rs. Reconciles verified typed tasks, queues at most one wake when the owned head is idle, stops at quiescence, and enforces fail-closed guards (busy head, user input, failed/auth-needed tasks, target owner mismatch, finished work) without output-text-only guessing.
// AI-related: tools/native/mios-agent-relay/src/supervision.rs, tools/native/mios-agent-relay/src/main.rs, usr/lib/systemd/user/mios-workspace-wake.service, usr/lib/systemd/user/mios-workspace-wake.timer, usr/share/mios/mios.toml, src/mios-rs/mios-tests/src/mcp_and_agents/workers.rs
// AI-functions: cli_main, evaluate_wake_tick, probe_live_tmux_witness
use crate::supervision::{self, ReceiptState, WorkerState};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::fs::File;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const WAKE_SCHEMA_VERSION: &str = "mios.workspace.wake.v1";

#[cfg(unix)]
struct StateLock(File);

#[cfg(unix)]
impl Drop for StateLock {
    fn drop(&mut self) {
        unsafe extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
        }
        let _ = unsafe { flock(self.0.as_raw_fd(), 8) }; // LOCK_UN
    }
}

#[cfg(unix)]
fn acquire_state_lock(state_path: &Path) -> Result<StateLock, String> {
    if let Some(parent) = state_path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        builder.mode(0o700);
        builder
            .create(parent)
            .map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let lock_path = state_path.with_extension("wake.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    unsafe extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }
    if unsafe { flock(file.as_raw_fd(), 2) } != 0 {
        return Err(format!("failed to lock {}", lock_path.display()));
    }
    Ok(StateLock(file))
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

fn owned_socket(path: &Path) -> Result<(), String> {
    if !path.is_absolute() || path.as_os_str().len() >= 104 {
        return Err("unsafe tmux socket path".into());
    }
    #[cfg_attr(not(unix), allow(unused_variables))]
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        if !meta.file_type().is_socket() {
            return Err("tmux path is not a socket".into());
        }
        let parent = path.parent().ok_or("missing socket parent")?;
        let pmeta = fs::symlink_metadata(parent).map_err(|e| e.to_string())?;
        if pmeta.permissions().mode() & 0o077 != 0 {
            return Err("tmux socket parent directory is not private".into());
        }
        if meta.uid() != pmeta.uid() {
            return Err("tmux socket owner mismatch".into());
        }
    }
    Ok(())
}

fn tmux_query(socket: &str, args: &[&str]) -> Result<String, String> {
    owned_socket(Path::new(socket))?;
    let out = Command::new("tmux")
        .env("LC_ALL", "C")
        .env("LANG", "C")
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        .env_remove("TMUXOS_HELPER")
        .arg("-S")
        .arg(socket)
        .args(args)
        .output()
        .map_err(|e| format!("tmux exec failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tmux {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Strictly typed live witness collected from tmux metadata only.
/// NEVER scrapes pane stdout/text to guess state.
#[derive(Debug, Clone)]
pub struct HeadWitness {
    pub head_pane: String,
    pub socket: String,
    pub window_id: String,
    pub window_head_tag: String,
    pub pane_owner_tag: String,
    pub pane_dead: bool,
    pub pane_in_mode: bool,
    pub head_busy: bool,
    pub user_has_input: bool,
    pub workspace_viewport: String,
}

impl HeadWitness {
    pub fn from_json(v: &Value) -> Result<Self, String> {
        let head_pane = v["head_pane"]
            .as_str()
            .ok_or("missing witness.head_pane")?
            .to_string();
        if !valid_pane_id(&head_pane) {
            return Err("invalid witness.head_pane".into());
        }
        let socket = v["socket"]
            .as_str()
            .ok_or("missing witness.socket")?
            .to_string();
        Ok(Self {
            head_pane,
            socket,
            window_id: v["window_id"].as_str().unwrap_or("").to_string(),
            window_head_tag: v["window_head_tag"].as_str().unwrap_or("").to_string(),
            pane_owner_tag: v["pane_owner_tag"].as_str().unwrap_or("").to_string(),
            pane_dead: v["pane_dead"].as_bool().unwrap_or(false),
            pane_in_mode: v["pane_in_mode"].as_bool().unwrap_or(false),
            head_busy: v["head_busy"].as_bool().unwrap_or(false),
            user_has_input: v["user_has_input"].as_bool().unwrap_or(false),
            workspace_viewport: v["workspace_viewport"].as_str().unwrap_or("").to_string(),
        })
    }
}

/// Probe structured tmux pane/window metadata for the registered head.
/// Deliberately NEVER runs capture-pane or inspects terminal text output.
pub fn probe_live_tmux_witness(socket: &str, head_pane: &str) -> Result<HeadWitness, String> {
    if !valid_pane_id(head_pane) {
        return Err("invalid head_pane".into());
    }
    let fmt = "#{pane_id}|#{window_id}|#{pane_dead}|#{pane_in_mode}|#{@mios-workspace-head}|#{@mios-mcp-owner}|#{@mios-head-busy}|#{@mios-user-input-pending}|#{@mios-workspace-viewport}";
    let raw = tmux_query(socket, &["display-message", "-p", "-t", head_pane, fmt])?;
    let fields: Vec<&str> = raw.split('|').collect();
    if fields.len() != 9 {
        return Err("unexpected tmux witness metadata format".into());
    }
    Ok(HeadWitness {
        head_pane: fields[0].to_string(),
        socket: socket.to_string(),
        window_id: fields[1].to_string(),
        pane_dead: fields[2] == "1",
        pane_in_mode: fields[3] == "1",
        window_head_tag: fields[4].to_string(),
        pane_owner_tag: fields[5].to_string(),
        head_busy: fields[6] == "1",
        user_has_input: fields[7] == "1" || fields[3] == "1",
        workspace_viewport: fields[8].to_string(),
    })
}

fn write_atomic_json(path: &Path, value: &Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder
            .create(parent)
            .map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("wake.tmp.{}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let payload = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    file.write_all(&payload).map_err(|e| e.to_string())?;
    file.sync_all().map_err(|e| e.to_string())?;
    drop(file);
    fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

fn verify_head_ownership(
    head_rec: &Value,
    head_id: &str,
    witness: &HeadWitness,
) -> Result<(), &'static str> {
    let reg_pane = head_rec["head_pane"].as_str().unwrap_or("");
    let reg_socket = head_rec["socket"].as_str().unwrap_or("");
    if witness.pane_dead {
        return Err("target_owner_changed");
    }
    if witness.head_pane != reg_pane || witness.socket != reg_socket {
        return Err("target_owner_changed");
    }
    if witness.window_head_tag != reg_pane {
        return Err("target_owner_changed");
    }
    // If the pane carries an explicit MCP owner tag, it MUST match the registered head_id.
    if !witness.pane_owner_tag.is_empty() && witness.pane_owner_tag != head_id {
        return Err("target_owner_changed");
    }
    Ok(())
}

/// Evaluate one guarded wake tick against `supervision` state, typed task observations,
/// and a strictly typed `HeadWitness`.
///
/// Enforced invariants (positive + all 6 negative controls):
/// 1. Target owner/pane/socket/window mismatch -> Skip("target_owner_changed"), no wake.
/// 2. Existing outstanding wake -> Skip("outstanding_wake_active"), max 1 wake.
/// 3. Failed or AuthNeeded or BlockedBackend tasks -> quarantined as blocked; NEVER auto-wake.
/// 4. No runnable work & no active jobs -> Quiescent("work_finished"), should_stop=true.
/// 5. Head busy -> Skip("head_busy"), runnable receipts stay deferred until idle.
/// 6. User has pending input / copy mode -> Skip("user_has_input"), deferred until clear.
/// 7. Owned head idle + no user input + verified handoff/pending runnable receipt -> queues 1 wake.
pub fn evaluate_wake_tick(
    state: &mut Value,
    head_id: &str,
    witness: &HeadWitness,
    observations: &[Value],
    now: u64,
) -> Result<Value, String> {
    let head_rec = state["heads"]
        .get(head_id)
        .cloned()
        .ok_or("head_id is not registered")?;

    // Guard 1: Fail-closed ownership / witness check BEFORE mutating or waking anything.
    if let Err(reason) = verify_head_ownership(&head_rec, head_id, witness) {
        return Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "head_id": head_id,
            "head_pane": head_rec["head_pane"],
            "decision": "skip",
            "reason": reason,
            "wake_queued": false,
            "wake": Value::Null,
            "quiescent": false,
            "should_stop": false,
            "native_workspace_supported": !witness.workspace_viewport.is_empty(),
        }));
    }

    // Guard 1b: Reject output-text-only guessing and prevent terminal Done jobs
    // from regressing on late Exited pane-close events.
    let mut filtered_observations: Vec<Value> = Vec::with_capacity(observations.len());
    for obs in observations {
        if let Some(src) = obs["signal_source"].as_str() {
            if matches!(
                src,
                "output_text" | "stdout_scrape" | "pane_text" | "transcript_regex"
            ) {
                return Err(format!(
                    "output-text-only signal_source {src:?} is forbidden; require typed receipt/metadata"
                ));
            }
        }
        let job_id = obs["job_id"].as_str().unwrap_or("");
        let next_state = obs["state"].as_str().unwrap_or("");
        let already_done = state["jobs"]
            .get(job_id)
            .is_some_and(|j| j["head_id"].as_str() == Some(head_id) && j["state"] == "done");
        if already_done && next_state == "exited" {
            continue;
        }
        filtered_observations.push(obs.clone());
    }

    // Reconcile verified typed task observations into durable deduplicated receipts
    // using the existing supervision.rs policy with head_busy=true so no premature wake
    // fires before the full subscriber guard matrix runs.
    let rec = supervision::reconcile(state, head_id, true, &filtered_observations, now)?;
    let ignored_foreign_jobs = rec["ignored_foreign_jobs"].as_u64().unwrap_or(0);
    let new_transitions = rec["new_transitions"].as_u64().unwrap_or(0);

    // Partition deferred actionable receipts into runnable handoffs vs non-auto-wake blockers
    // (failed, auth_needed, blocked_backend). Blockers are preserved in durable state
    // under blocked_receipt_ids and NEVER auto-wake the head.
    let deferred: Vec<String> = state["heads"][head_id]["deferred_receipt_ids"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();

    let mut runnable_ids: Vec<String> = Vec::new();
    let mut blocked_auth_ids: Vec<String> = Vec::new();
    let mut blocked_failed_ids: Vec<String> = Vec::new();

    for rid in &deferred {
        let to_state = state["receipts"]
            .as_array()
            .and_then(|arr| {
                arr.iter()
                    .find(|r| r["receipt_id"].as_str() == Some(rid.as_str()))
            })
            .and_then(|r| r["to_state"].as_str())
            .unwrap_or("");
        match to_state {
            "done" | "exited" => runnable_ids.push(rid.clone()),
            "auth_needed" => blocked_auth_ids.push(rid.clone()),
            "failed" | "blocked_backend" => blocked_failed_ids.push(rid.clone()),
            _ => {}
        }
    }

    // Keep only runnable receipts in deferred_receipt_ids; quarantine auth/failed receipts
    // so they are durably recorded for operator review without triggering auto-wakes.
    state["heads"][head_id]["deferred_receipt_ids"] = json!(runnable_ids);
    if !blocked_auth_ids.is_empty() || !blocked_failed_ids.is_empty() {
        let blocked = state["heads"][head_id]
            .as_object_mut()
            .ok_or("invalid head record")?
            .entry("blocked_receipt_ids")
            .or_insert_with(|| json!([]));
        if let Some(arr) = blocked.as_array_mut() {
            for rid in blocked_auth_ids.iter().chain(blocked_failed_ids.iter()) {
                if !arr.iter().any(|v| v.as_str() == Some(rid.as_str())) {
                    arr.push(json!(rid));
                }
            }
        }
    }

    // Count active non-blocked jobs still running for this head.
    let mut active_running_jobs: usize = 0;
    let mut any_auth_blocked_job = !blocked_auth_ids.is_empty();
    let mut any_failed_job = !blocked_failed_ids.is_empty();
    if let Some(jobs) = state["jobs"].as_object() {
        for job in jobs.values() {
            if job["head_id"].as_str() != Some(head_id) {
                continue;
            }
            match job["state"]
                .as_str()
                .and_then(|s| WorkerState::parse(s).ok())
            {
                Some(WorkerState::Running | WorkerState::Idle) => active_running_jobs += 1,
                Some(WorkerState::AuthNeeded) => any_auth_blocked_job = true,
                Some(WorkerState::Failed | WorkerState::BlockedBackend) => any_failed_job = true,
                Some(WorkerState::Done | WorkerState::Exited) | None => {}
            }
        }
    }

    // Guard 2: At most ONE outstanding wake per head.
    if !state["heads"][head_id]["outstanding_wake"].is_null() {
        return Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "head_id": head_id,
            "head_pane": witness.head_pane,
            "decision": "skip",
            "reason": "outstanding_wake_active",
            "wake_queued": false,
            "wake": state["heads"][head_id]["outstanding_wake"],
            "active_running_jobs": active_running_jobs,
            "ignored_foreign_jobs": ignored_foreign_jobs,
            "new_transitions": new_transitions,
            "quiescent": false,
            "should_stop": false,
            "native_workspace_supported": !witness.workspace_viewport.is_empty(),
        }));
    }

    // Guard 3 & 4: No runnable handoffs ready -> check blocked auth/failed vs work_finished quiescence.
    if runnable_ids.is_empty() {
        let (decision, reason, quiescent, should_stop) = if any_auth_blocked_job {
            ("skip", "task_needs_auth", false, active_running_jobs == 0)
        } else if any_failed_job {
            ("skip", "task_failed", false, active_running_jobs == 0)
        } else if active_running_jobs == 0 {
            ("quiescent", "work_finished", true, true)
        } else {
            ("wait", "workers_in_progress", false, false)
        };
        state["heads"][head_id]["busy"] = json!(witness.head_busy);
        state["heads"][head_id]["quiescent"] = json!(quiescent);
        return Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "head_id": head_id,
            "head_pane": witness.head_pane,
            "decision": decision,
            "reason": reason,
            "wake_queued": false,
            "wake": Value::Null,
            "active_running_jobs": active_running_jobs,
            "ignored_foreign_jobs": ignored_foreign_jobs,
            "new_transitions": new_transitions,
            "blocked_auth_count": blocked_auth_ids.len(),
            "blocked_failed_count": blocked_failed_ids.len(),
            "quiescent": quiescent,
            "should_stop": should_stop,
            "native_workspace_supported": !witness.workspace_viewport.is_empty(),
        }));
    }

    // Guard 5: Never wake while owned head is busy.
    if witness.head_busy {
        state["heads"][head_id]["busy"] = json!(true);
        state["heads"][head_id]["quiescent"] = json!(false);
        return Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "head_id": head_id,
            "head_pane": witness.head_pane,
            "decision": "skip",
            "reason": "head_busy",
            "wake_queued": false,
            "wake": Value::Null,
            "deferred_runnable_count": runnable_ids.len(),
            "active_running_jobs": active_running_jobs,
            "ignored_foreign_jobs": ignored_foreign_jobs,
            "new_transitions": new_transitions,
            "quiescent": false,
            "should_stop": false,
            "native_workspace_supported": !witness.workspace_viewport.is_empty(),
        }));
    }

    // Guard 6: Never wake while operator has pending input or copy-mode active.
    if witness.user_has_input || witness.pane_in_mode {
        state["heads"][head_id]["busy"] = json!(false);
        state["heads"][head_id]["quiescent"] = json!(false);
        return Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "head_id": head_id,
            "head_pane": witness.head_pane,
            "decision": "skip",
            "reason": "user_has_input",
            "wake_queued": false,
            "wake": Value::Null,
            "deferred_runnable_count": runnable_ids.len(),
            "active_running_jobs": active_running_jobs,
            "ignored_foreign_jobs": ignored_foreign_jobs,
            "new_transitions": new_transitions,
            "quiescent": false,
            "should_stop": false,
            "native_workspace_supported": !witness.workspace_viewport.is_empty(),
        }));
    }

    // Positive path: owned head is idle, user has no input, owner matches, no outstanding wake,
    // and at least one verified runnable handoff receipt is pending -> queue AT MOST ONE wake!
    let wake_hash = sha256_hex(&format!("{head_id}|{now}|{}", runnable_ids.join(",")));
    let wake_id = format!("wake-{}", &wake_hash[..12]);
    let ticket = json!({
        "wake_id": wake_id,
        "head_id": head_id,
        "head_pane": witness.head_pane,
        "window_id": witness.window_id,
        "created_ts": now,
        "receipt_ids": runnable_ids,
        "delivered": true,
        "receipt_state": ReceiptState::Delivered.as_str(),
    });
    state["heads"][head_id]["busy"] = json!(false);
    state["heads"][head_id]["deferred_receipt_ids"] = json!([]);
    state["heads"][head_id]["outstanding_wake"] = ticket.clone();
    state["heads"][head_id]["quiescent"] = json!(false);

    if let Some(receipts_arr) = state["receipts"].as_array_mut() {
        for r in receipts_arr.iter_mut() {
            if r["receipt_id"]
                .as_str()
                .is_some_and(|id| runnable_ids.iter().any(|b| b == id))
            {
                r["receipt_state"] = json!(ReceiptState::Delivered.as_str());
            }
        }
    }

    Ok(json!({
        "schema": WAKE_SCHEMA_VERSION,
        "head_id": head_id,
        "head_pane": witness.head_pane,
        "decision": "wake_queued",
        "reason": "verified_handoff_ready",
        "wake_queued": true,
        "wake": ticket,
        "active_running_jobs": active_running_jobs,
        "ignored_foreign_jobs": ignored_foreign_jobs,
        "new_transitions": new_transitions,
        "quiescent": false,
        "should_stop": false,
        "native_workspace_supported": !witness.workspace_viewport.is_empty(),
    }))
}

fn default_state_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("mios/supervision-state.json");
        }
    }
    PathBuf::from("/tmp/mios-supervision-state.json")
}

/// CLI entrypoint for `mios-agent-relay --wake-tick ...`:
/// - `--wake-tick <state_path> --json` reads `{head_id, witness?, observations?, wake_queue_path?, live_tmux?, now?}` from stdin
/// - `--wake-tick [<state_path>]` runs one non-destructive timer tick over every registered head using live tmux witness metadata
pub fn cli_main(args: &[String]) -> ! {
    let res = (|| -> Result<Value, String> {
        let json_mode = args.iter().any(|a| a == "--json");
        let dry_run = args.iter().any(|a| a == "--dry-run");
        let state_path = args
            .get(2)
            .filter(|a| !a.starts_with("--"))
            .map(PathBuf::from)
            .unwrap_or_else(default_state_path);

        #[cfg(unix)]
        let _lock = acquire_state_lock(&state_path)?;

        if json_mode {
            let mut raw = String::new();
            std::io::stdin()
                .take(2 * 1024 * 1024)
                .read_to_string(&mut raw)
                .map_err(|e| e.to_string())?;
            let req: Value =
                serde_json::from_str(&raw).map_err(|e| format!("invalid wake-tick JSON: {e}"))?;
            let head_id = req["head_id"].as_str().ok_or("missing head_id")?;
            let now = req["now"].as_u64().unwrap_or_else(now_secs);
            let mut state = supervision::load_state(&state_path)?;
            let witness = if let Some(w) = req.get("witness").filter(|v| v.is_object()) {
                HeadWitness::from_json(w)?
            } else {
                let reg = state["heads"]
                    .get(head_id)
                    .ok_or("head_id is not registered")?;
                let sock = reg["socket"].as_str().ok_or("missing head socket")?;
                let pane = reg["head_pane"].as_str().ok_or("missing head_pane")?;
                probe_live_tmux_witness(sock, pane)?
            };
            let observations = req["observations"].as_array().cloned().unwrap_or_default();
            let outcome = evaluate_wake_tick(&mut state, head_id, &witness, &observations, now)?;
            if !dry_run {
                supervision::save_state_atomic(&state_path, &state)?;
                if let Some(qpath) = req["wake_queue_path"].as_str().filter(|s| !s.is_empty()) {
                    if outcome["wake_queued"] == true {
                        write_atomic_json(Path::new(qpath), &outcome["wake"])?;
                    }
                }
                if req["tag_tmux"].as_bool().unwrap_or(false) && !witness.window_id.is_empty() {
                    if let Some(wake_id) = outcome["wake"]["wake_id"].as_str() {
                        if outcome["wake_queued"] == true {
                            let _ = tmux_query(
                                &witness.socket,
                                &[
                                    "set-option",
                                    "-w",
                                    "-t",
                                    &witness.window_id,
                                    "@mios-wake-pending",
                                    wake_id,
                                ],
                            );
                        }
                    } else if outcome["quiescent"] == true {
                        let _ = tmux_query(
                            &witness.socket,
                            &[
                                "set-option",
                                "-wu",
                                "-t",
                                &witness.window_id,
                                "@mios-wake-pending",
                            ],
                        );
                    }
                }
            }
            return Ok(outcome);
        }

        // Default systemd timer tick mode: reconcile every registered head using live tmux witness.
        if !state_path.exists() {
            return Ok(json!({
                "schema": WAKE_SCHEMA_VERSION,
                "decision": "quiescent",
                "reason": "no_registered_state",
                "wake_queued": false,
                "should_stop": true,
                "results": [],
            }));
        }
        let mut state = supervision::load_state(&state_path)?;
        let head_ids: Vec<String> = state["heads"]
            .as_object()
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        if head_ids.is_empty() {
            return Ok(json!({
                "schema": WAKE_SCHEMA_VERSION,
                "decision": "quiescent",
                "reason": "work_finished",
                "wake_queued": false,
                "should_stop": true,
                "results": [],
            }));
        }
        let now = now_secs();
        let mut results = Vec::new();
        let mut all_should_stop = true;
        for head_id in head_ids {
            let reg = state["heads"][&head_id].clone();
            let sock = reg["socket"].as_str().unwrap_or("");
            let pane = reg["head_pane"].as_str().unwrap_or("");
            let outcome = match probe_live_tmux_witness(sock, pane) {
                Ok(witness) => {
                    let out = evaluate_wake_tick(&mut state, &head_id, &witness, &[], now)?;
                    if !dry_run && !witness.window_id.is_empty() {
                        if out["wake_queued"] == true {
                            if let Some(wake_id) = out["wake"]["wake_id"].as_str() {
                                let _ = tmux_query(
                                    &witness.socket,
                                    &[
                                        "set-option",
                                        "-w",
                                        "-t",
                                        &witness.window_id,
                                        "@mios-wake-pending",
                                        wake_id,
                                    ],
                                );
                            }
                        } else if out["quiescent"] == true {
                            let _ = tmux_query(
                                &witness.socket,
                                &[
                                    "set-option",
                                    "-wu",
                                    "-t",
                                    &witness.window_id,
                                    "@mios-wake-pending",
                                ],
                            );
                        }
                    }
                    out
                }
                Err(_) => json!({
                    "schema": WAKE_SCHEMA_VERSION,
                    "head_id": head_id,
                    "head_pane": pane,
                    "decision": "skip",
                    "reason": "target_owner_changed",
                    "wake_queued": false,
                    "should_stop": true,
                }),
            };
            if outcome["should_stop"] != true {
                all_should_stop = false;
            }
            results.push(outcome);
        }
        if !dry_run {
            supervision::save_state_atomic(&state_path, &state)?;
        }
        Ok(json!({
            "schema": WAKE_SCHEMA_VERSION,
            "quiescent": all_should_stop,
            "should_stop": all_should_stop,
            "results": results,
        }))
    })();

    match res {
        Ok(val) => {
            println!("{}", serde_json::to_string(&val).unwrap_or_default());
            std::process::exit(0);
        }
        Err(err) => {
            eprintln!("{}", json!({"ok": false, "error": err}));
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_witness() -> HeadWitness {
        HeadWitness {
            head_pane: "%1".into(),
            socket: "/tmp/tmux-1000/mios-human".into(),
            window_id: "@1".into(),
            window_head_tag: "%1".into(),
            pane_owner_tag: "mios-head-1".into(),
            pane_dead: false,
            pane_in_mode: false,
            head_busy: false,
            user_has_input: false,
            workspace_viewport: "192x51".into(),
        }
    }

    fn seed_state() -> Value {
        let mut s = supervision::empty_state();
        supervision::register_head(
            &mut s,
            "mios-head-1",
            "%1",
            "/tmp/tmux-1000/mios-human",
            false,
            100,
        )
        .unwrap();
        s
    }

    #[test]
    fn queues_at_most_one_wake_when_idle_and_stops_at_quiescence() {
        let mut state = seed_state();
        let w = idle_witness();
        let done_obs = vec![json!({
            "head_id": "mios-head-1",
            "job_id": "task_1001",
            "pane_id": "%9",
            "harness": "agy",
            "state": "done",
            "evidence_digest": "sha256:abc123",
            "summary": "verified completion"
        })];

        // Positive control: idle head + verified done handoff -> queues exactly 1 wake.
        let r1 = evaluate_wake_tick(&mut state, "mios-head-1", &w, &done_obs, 101).unwrap();
        assert_eq!(r1["decision"], "wake_queued");
        assert_eq!(r1["wake_queued"], true);
        assert_eq!(r1["native_workspace_supported"], true);
        let wake_id = r1["wake"]["wake_id"].as_str().unwrap().to_string();

        // Second tick while wake is outstanding -> max 1 wake enforced.
        let r2 = evaluate_wake_tick(&mut state, "mios-head-1", &w, &[], 102).unwrap();
        assert_eq!(r2["decision"], "skip");
        assert_eq!(r2["reason"], "outstanding_wake_active");
        assert_eq!(r2["wake_queued"], false);

        // Head acknowledges wake; no remaining work -> stops at quiescence.
        supervision::ack_wake(&mut state, "mios-head-1", &wake_id, true).unwrap();
        let r3 = evaluate_wake_tick(&mut state, "mios-head-1", &w, &[], 103).unwrap();
        assert_eq!(r3["decision"], "quiescent");
        assert_eq!(r3["reason"], "work_finished");
        assert_eq!(r3["wake_queued"], false);
        assert_eq!(r3["should_stop"], true);
    }

    #[test]
    fn no_wake_when_busy_or_user_has_input_or_copy_mode() {
        let mut state = seed_state();
        let done_obs = vec![json!({
            "head_id": "mios-head-1",
            "job_id": "task_1002",
            "pane_id": "%10",
            "harness": "vibe",
            "state": "done",
            "evidence_digest": "sha256:def456"
        })];

        // Negative control 1: head busy.
        let mut busy_w = idle_witness();
        busy_w.head_busy = true;
        let r_busy =
            evaluate_wake_tick(&mut state, "mios-head-1", &busy_w, &done_obs, 200).unwrap();
        assert_eq!(r_busy["decision"], "skip");
        assert_eq!(r_busy["reason"], "head_busy");
        assert_eq!(r_busy["wake_queued"], false);

        // Negative control 2: user has pending input.
        let mut input_w = idle_witness();
        input_w.user_has_input = true;
        let r_input = evaluate_wake_tick(&mut state, "mios-head-1", &input_w, &[], 201).unwrap();
        assert_eq!(r_input["decision"], "skip");
        assert_eq!(r_input["reason"], "user_has_input");
        assert_eq!(r_input["wake_queued"], false);

        // Negative control 2b: pane in copy/scroll mode.
        let mut copy_w = idle_witness();
        copy_w.pane_in_mode = true;
        let r_copy = evaluate_wake_tick(&mut state, "mios-head-1", &copy_w, &[], 202).unwrap();
        assert_eq!(r_copy["decision"], "skip");
        assert_eq!(r_copy["reason"], "user_has_input");
        assert_eq!(r_copy["wake_queued"], false);

        // Once head is idle and user clears input, deferred handoff queues exactly 1 wake.
        let r_go =
            evaluate_wake_tick(&mut state, "mios-head-1", &idle_witness(), &[], 203).unwrap();
        assert_eq!(r_go["decision"], "wake_queued");
        assert_eq!(r_go["wake_queued"], true);
    }

    #[test]
    fn no_wake_when_task_failed_or_needs_auth_or_owner_changed() {
        let w = idle_witness();

        // Negative control 3: task failed -> no auto-wake.
        let mut s_fail = seed_state();
        let r_fail = evaluate_wake_tick(
            &mut s_fail,
            "mios-head-1",
            &w,
            &[json!({
                "head_id": "mios-head-1",
                "job_id": "task_1003",
                "pane_id": "%11",
                "harness": "vibe",
                "state": "failed",
                "summary": "exit code 1"
            })],
            300,
        )
        .unwrap();
        assert_eq!(r_fail["decision"], "skip");
        assert_eq!(r_fail["reason"], "task_failed");
        assert_eq!(r_fail["wake_queued"], false);

        // Negative control 4: task needs auth -> no auto-wake.
        let mut s_auth = seed_state();
        let r_auth = evaluate_wake_tick(
            &mut s_auth,
            "mios-head-1",
            &w,
            &[json!({
                "head_id": "mios-head-1",
                "job_id": "task_1004",
                "pane_id": "%12",
                "harness": "gemini",
                "state": "auth_needed",
                "auth_challenge_id": "oauth-challenge-01"
            })],
            301,
        )
        .unwrap();
        assert_eq!(r_auth["decision"], "skip");
        assert_eq!(r_auth["reason"], "task_needs_auth");
        assert_eq!(r_auth["wake_queued"], false);

        // Negative control 5: target owner changed -> fail closed, no wake.
        let mut s_owner = seed_state();
        let mut hijacked = idle_witness();
        hijacked.pane_owner_tag = "foreign-agent-99".into();
        let r_owner = evaluate_wake_tick(
            &mut s_owner,
            "mios-head-1",
            &hijacked,
            &[json!({
                "head_id": "mios-head-1",
                "job_id": "task_1005",
                "pane_id": "%13",
                "harness": "agy",
                "state": "done",
                "evidence_digest": "sha256:999"
            })],
            302,
        )
        .unwrap();
        assert_eq!(r_owner["decision"], "skip");
        assert_eq!(r_owner["reason"], "target_owner_changed");
        assert_eq!(r_owner["wake_queued"], false);

        // Window head tag mismatch also fails closed.
        let mut moved = idle_witness();
        moved.window_head_tag = "%99".into();
        let r_moved = evaluate_wake_tick(&mut s_owner, "mios-head-1", &moved, &[], 303).unwrap();
        assert_eq!(r_moved["decision"], "skip");
        assert_eq!(r_moved["reason"], "target_owner_changed");
        assert_eq!(r_moved["wake_queued"], false);

        // Negative control 6: output-text-only guessing is rejected in code.
        let mut s_txt = seed_state();
        let err = evaluate_wake_tick(
            &mut s_txt,
            "mios-head-1",
            &w,
            &[json!({
                "head_id": "mios-head-1",
                "job_id": "task_1006",
                "pane_id": "%14",
                "harness": "vibe",
                "state": "done",
                "evidence_digest": "sha256:aaa",
                "signal_source": "output_text"
            })],
            304,
        )
        .unwrap_err();
        assert!(err.contains("output-text-only"));
    }
}
