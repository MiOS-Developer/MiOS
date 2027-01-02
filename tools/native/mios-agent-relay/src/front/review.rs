// AI-hint: The proof that lets a worker's task go: its exact review, landed on main, from a CLI that is still the same one.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
use super::{common::*, fleet, headctx, ledger, mail, names::SELF, wsd};
use crate::{arr, obj};
use mios_runtime::support::Json;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::Mutex,
    time::Duration,
};

/// The report the head approved, and the commit it approved it for.
pub struct Approved<'a> {
    pub report_id: &'a str,
    pub commit: &'a str,
}
type Refused = &'static str;

/// The verified review of ROW's current TASK, or why there is none. A read receipt alone never proves approval.
pub fn release_witness(
    row: &Json,
    ctx: &Json,
    task: &Json,
    relay: &Json,
    now: f64,
    approved: Option<&Approved>,
) -> Result<Json, Refused> {
    let latest = latest_review(row, task, relay, now, approved)?;
    let seen = || -> Res<Result<(), Refused>> {
        if let Err(why) = landed(row, ctx, &latest, approved.is_some())? {
            return Ok(Err(why));
        }
        if row.s("execution") != "interactive" {
            return Ok(Ok(()));
        }
        // The same checks as before typing into a pane; this only reads.
        let socket = ctx.at("ui.socket").and_then(Json::as_str);
        let socket = socket.ok_or("missing socket")?;
        let (pane, head) = (row.s("pane"), ctx.s("head_pane"));
        Ok(
            match wsd::hand_blocker(&*headctx::settings()?, socket, pane, head)? {
                "" => Ok(()),
                "not-owned" | "mode" => Err("handoff_worker_changed"),
                _ => Err("interactive_not_idle"),
            },
        )
    };
    seen().unwrap_or(Err("interactive_review_unverified"))?;
    Ok(latest.with(&obj! { "outcome" => "review_verified_on_main" }))
}

/// What the receipt, the task and the mail say, without a look at the running worker.
fn latest_review(
    row: &Json,
    task: &Json,
    relay: &Json,
    now: f64,
    approved: Option<&Approved>,
) -> Result<Json, Refused> {
    let truth = |row: &Json, key| row.get(key).is_some_and(Json::truthy);
    let interactive = row.s("execution") == "interactive";
    if !(interactive || row.s("execution") == "headless") || row.s("state") != "cli_started" {
        return Err("adapter_not_started");
    }
    let (head, worker) = (row.s("head_id"), row.s("worker_id"));
    let agent = relay.get("agents").and_then(|agents| agents.get(worker));
    let agent = agent.unwrap_or(&Json::Null);
    let lease = agent.get("expires").and_then(Json::number).unwrap_or(0.0);
    if truth(row, "paused")
        || truth(agent, "paused")
        || truth(agent, "closed")
        || lease <= now
        || agent.s("parent_agent_id") != head
    {
        return Err("lease_unavailable");
    }
    let held = task.s("owner") == worker;
    let open = matches!(task.s("status"), "pending" | "in_progress");
    if !(task.s("status") == "completed" || approved.is_some() && open && held)
        || truth(task, "owner") && !held
    {
        return Err("review_task_not_completed");
    }
    if fleet::goal_dispatch_mode(row).as_str() == Some("unsupported") {
        return Err("unsupported_goal_protocol");
    }
    let mail = relay.list("messages");
    let complete = row.s("native_goal") == "complete";
    if !complete
        && row
            .get("native_goal")
            .is_some_and(|goal| *goal != Json::Null)
        || mail
            .iter()
            .any(|m| m.s("to") == worker && m.s("status") == "queued")
    {
        return Err("handoff_prior_goal_unresolved");
    }
    let pid = row.int("cli_pid");
    let proven = pid.is_some()
        && row.int("cli_start").is_some()
        && if interactive {
            let cli = arr![pid, row.int("cli_start"), row.get("generation")];
            row.s("interactive_mcp_evidence") == "context_receive_send_observed"
                && row.get("interactive_mcp_cli") == Some(&cli)
        } else {
            truth(row, "mcp_verified")
                && row.int("verified_reviewer_pid") == pid
                && row.int("handoff_capable_pid") == pid
                && row.s("headless_status") == "waiting"
                && complete
        };
    if !proven {
        return Err("adapter_unverified");
    }

    let reports = mail
        .iter()
        .filter(|m| m.s("from") == worker && m.s("to") == head);
    let reviews = match approved {
        None => match mail::review_requests(row, agent, mail, now) {
            Json::List(reviews) => reviews,
            _ => Vec::new(),
        },
        Some(approved) => {
            let automatic = |id: &str| id.starts_with("attached-") || id.starts_with("startup-");
            let last = reports.clone().rfind(|m| !automatic(m.s("message_id")));
            let last = last.filter(|m| m.s("message_id") == approved.report_id);
            let last = last.ok_or("rolling_report_changed")?;
            vec![obj! {
                "receipt_id" => approved.report_id, "delivery" => last.s("status"),
                "revision" => approved.commit,
            }]
        }
    };
    if reviews.is_empty() {
        return Err("no_bound_review_receipt");
    }
    // Work the head assigned after a report makes that report old evidence.
    let created = |m: &Json| m.get("created").and_then(Json::number).unwrap_or(0.0);
    let assigned = mail.iter().filter(|m| {
        m.s("from") == head
            && m.s("to") == worker
            && (m.s("message").trim_start().starts_with("/goal ")
                || truth(row, "handoff_message_id")
                    && m.get("message_id") == row.get("handoff_message_id"))
    });
    let assigned = assigned.map(created).fold(0.0, f64::max);
    let known = reports.filter(|m| matches!(m.s("status"), "queued" | "received"));
    let known: HashMap<&str, f64> = known.map(|m| (m.s("message_id"), created(m))).collect();
    let at = |review: &Json| known.get(review.s("receipt_id")).copied();
    let latest = reviews
        .iter()
        .filter_map(|review| Some((at(review).filter(|at| *at >= assigned)?, review)))
        .reduce(|best, next| if next.0 > best.0 { next } else { best });
    let (_, latest) = latest.ok_or("review_receipt_superseded")?;
    if latest.s("delivery") != "received" {
        return Err("review_receipt_not_acknowledged");
    }
    Ok(latest.clone())
}

/// The CLI is the recorded one, in a clean checkout of the head's repository, and the reviewed commit is an ancestor of
/// both that checkout and main. A title, a squash that looks alike or local-only source is no proof.
fn landed(row: &Json, ctx: &Json, latest: &Json, approved: bool) -> Res<Result<(), Refused>> {
    let (Some(pid), Some(parent)) = (row.int("cli_pid"), row.int("bootstrap_pid")) else {
        return fail("the receipt has no processes");
    };
    let start = ledger::process_identity(pid)?.1;
    if row.get("cli_start") != Some(&start.to_json()) || !ledger::descendant(pid, parent) {
        return Ok(Err("handoff_worker_changed"));
    }
    let worktree = row.s("worktree");
    let own = ledger::worktree_identity(worktree)?.1;
    if own != ledger::worktree_identity(ctx.s("head_worktree"))?.1 {
        return Ok(Err("review_repository_mismatch"));
    }
    let git = |args: &[&str]| {
        let mut git = Command::new("git");
        git.args(["-C", worktree])
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(Stdio::null());
        capture(git, None, Duration::from_secs(5))
    };
    let status = git(&["status", "--porcelain", "--untracked-files=normal"])?;
    if status.code != 0 || !status.stdout.trim_ascii().is_empty() {
        return Ok(Err("review_checkout_dirty"));
    }
    const MAIN: &str = "refs/remotes/origin/main";
    let within = |commit: &str, tip| -> Res<bool> {
        Ok(git(&["merge-base", "--is-ancestor", commit, tip])?.code == 0)
    };
    if approved && !within("HEAD", MAIN)? {
        return Ok(Err("review_checkout_not_landed"));
    }
    let revision = latest.s("revision");
    if !within(revision, "HEAD")? || !within(revision, MAIN)? {
        return Ok(Err("review_revision_not_landed"));
    }
    Ok(Ok(()))
}

/// How far this session's client has shown that it can use the relay, by the client it was.
type Shown = Option<(Json, &'static str)>;
static SHOWN: Mutex<Shown> = Mutex::new(None);

/// Note on its receipt that the client people type into read its context and its mail and then wrote to its head. It is
/// only an observation: it confirms no mail and never fails the call it watches.
pub fn observe(held: &(ledger::Ledger, Json), name: &str, answer: &Json) {
    let role = verified_workspace();
    let bound = matches!(role.as_deref(), Some("workspace_worker" | "workspace_head"));
    if bound && held.1.s("execution") == "interactive" {
        let _ = observe_over(&mut lock(&SHOWN), held, name, answer);
    }
}
fn observe_over(
    shown: &mut Shown,
    (ledger, row): &(ledger::Ledger, Json),
    name: &str,
    answer: &Json,
) -> Res<()> {
    let client = this_client(row)?;
    if name == SELF {
        if shown.as_ref().is_none_or(|held| held.0 != client) {
            *shown = Some((client, "context"));
        }
        return Ok(());
    }
    let stage = shown.as_ref().filter(|held| held.0 == client);
    let Some(stage) = stage.map(|held| held.1).filter(|_| !answer.has("error")) else {
        return Ok(());
    };
    let read = name == "mios_agent_receive"
        && answer.get("agent_id") == row.get("worker_id")
        && matches!(answer.get("messages"), Some(Json::List(_)));
    let sent = name == "mios_agent_send"
        && answer.get("to") == row.get("head_id")
        && matches!(answer.s("status"), "queued" | "received")
        && !answer.s("message_id").is_empty();
    if stage == "context" && read {
        *shown = Some((client, "receive"));
    } else if stage == "receive" && sent {
        ledger.locked(|| {
            let now = ledger.get(row.s("launch_id"))?;
            let Some(mut now) = now.filter(|now| this_client(now).is_ok_and(|now| now == client))
            else {
                return blocked("worker_process_changed");
            };
            let cli = ["cli_pid", "cli_start", "generation"].map(|key| now.get(key).to_json());
            now.put("interactive_mcp_evidence", "context_receive_send_observed");
            now.put("interactive_mcp_observed_ns", now_ns());
            now.put("interactive_mcp_cli", cli.to_vec());
            ledger.write(&now)
        })?;
        *shown = Some((client, "observed"));
    }
    Ok(())
}
/// The running client of an interactive launch, with this process under it.
fn this_client(row: &Json) -> Res<Json> {
    let (Some(pid), Some(start)) = (row.int("cli_pid"), row.int("cli_start")) else {
        return fail("the receipt names no client");
    };
    let own = i64::from(std::process::id());
    if !is_id(row.s("agent"))
        || row.s("execution") != "interactive"
        || row.s("state") != "cli_started"
        || ledger::process_identity(pid)?.1.to_json() != start.to_json()
        || !ledger::descendant(own, pid)
    {
        return blocked("worker_process_changed");
    }
    let names = ["launch_id", "generation", "worker_id", "head_id"].map(|key| row.get(key));
    let (names, started) = (names.to_json(), ledger::process_identity(own)?.1);
    Ok(arr![names, pid, start, own, started])
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn json(text: &str) -> Json {
        strict_json(text).unwrap()
    }
    fn git(dir: &Path, line: &str) -> String {
        let mut git = Command::new("git");
        git.arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(line.split(' '));
        let done = capture(git, None, Duration::from_secs(20)).unwrap();
        assert_eq!(done.code, 0, "{line}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    }

    // Every answer below is the Python launcher's to the same receipt, mail and repository.
    #[test]
    fn only_an_exact_landed_review_frees_a_worker() {
        let place = tempfile::tempdir().unwrap();
        let path = |name: &str| place.path().join(name);
        for name in ["work", "foreign"] {
            std::fs::create_dir(path(name)).unwrap();
            git(&path(name), "init -q -b main");
            git(&path(name), "commit -q --allow-empty -m first");
        }
        let work = path("work");
        git(&work, "commit -q --allow-empty -m reviewed");
        let reviewed = git(&work, "rev-parse HEAD");
        let main = |at: &str| git(&work, &format!("update-ref refs/remotes/origin/main {at}"));

        let pid = i64::from(std::process::id());
        let start = ledger::process_identity(pid).unwrap().1;
        let row = obj! {
            "head_id" => "h", "worker_id" => "w", "launch_id" => "a".repeat(64), "generation" => "g", "task_id" => "t",
            "state" => "cli_started", "execution" => "headless", "headless_status" => "waiting", "mcp_verified" => true,
            "native_goal" => "complete", "cli_pid" => pid, "cli_start" => start, "verified_reviewer_pid" => pid,
            "handoff_capable_pid" => pid, "bootstrap_pid" => pid, "worktree" => work.to_str(), "created" => 1,
            "pane" => "%999", "socket" => "/none",
        };
        let ctx = obj! {
            "head_id" => "h", "generation" => "g", "head_pane" => "%1", "head_worktree" => work.to_str(),
            "ui" => obj! { "socket" => "/none" },
        };
        let request = obj! {
            "event" => "worker_review_request", "launch_id" => "a".repeat(64), "task_id" => "t", "revision" => &reviewed,
        };
        let bound = ledger::digest(&arr!["g", "h", "w", "a".repeat(64), "t", &reviewed]);
        let review = obj! {
            "from" => "w", "to" => "h", "status" => "received", "created" => 20,
            "message_id" => format!("review-{bound:.48}"), "message" => request.dumps(true, true),
        };
        // The changes of a case are to the ROW, AGENT, TASK and review MAIL; `more` is mail that came after it.
        // `approved` is the report a head approved with this commit.
        let ask = |changes: &str| {
            let changes = json(changes);
            let with =
                |base: &Json, key: &str| base.clone().with(changes.get(key).unwrap_or(&obj! {}));
            let agent = with(
                &obj! { "parent_agent_id" => "h", "expires" => 100 },
                "agent",
            );
            let task = with(
                &obj! { "id" => "t", "status" => "completed", "owner" => "w" },
                "task",
            );
            let mut mail = vec![with(&review, "mail")];
            mail.extend(changes.list("more").iter().cloned());
            let relay = obj! { "agents" => obj! { "w" => agent }, "messages" => mail };
            let approved = changes.get("approved").and_then(Json::as_str);
            let approved = approved.map(|report_id| Approved {
                report_id,
                commit: &reviewed,
            });
            let row = with(&row, "row");
            let done = release_witness(&row, &ctx, &task, &relay, 50.0, approved.as_ref());
            match done {
                Ok(seen) => format!("{} {}", seen.s("outcome"), seen.s("delivery")),
                Err(why) => why.to_owned(),
            }
        };
        let check = |table: &str| {
            for line in table.trim().lines() {
                let (changes, want) = line.trim().split_once(" | ").unwrap();
                assert_eq!(ask(changes), want, "{changes}");
            }
        };
        check(r#"{} | review_revision_not_landed"#);
        main("HEAD");
        check(
            r#"
            {} | review_verified_on_main received
            {"row": {"execution": "legacy"}} | adapter_not_started
            {"row": {"state": "exited"}} | adapter_not_started
            {"agent": {"expires": 50}} | lease_unavailable
            {"agent": {"parent_agent_id": "o"}} | lease_unavailable
            {"row": {"paused": true}} | lease_unavailable
            {"task": {"status": "in_progress"}} | review_task_not_completed
            {"task": {"owner": "o"}} | review_task_not_completed
            {"task": {"owner": ""}} | review_verified_on_main received
            {"row": {"goal_dispatch_protocol": "zz", "goal_dispatch_pid": 1, "cli_pid": 1}} | unsupported_goal_protocol
            {"row": {"native_goal": "active"}} | handoff_prior_goal_unresolved
            {"row": {"native_goal": null}} | adapter_unverified
            {"more": [{"from": "x", "to": "w", "status": "queued", "message_id": "m", "created": 1}]} | handoff_prior_goal_unresolved
            {"row": {"headless_status": "running"}} | adapter_unverified
            {"row": {"verified_reviewer_pid": 1}} | adapter_unverified
            {"row": {"cli_start": "1"}} | adapter_unverified
            {"row": {"execution": "interactive"}} | adapter_unverified
            {"mail": {"message": "ready"}} | no_bound_review_receipt
            {"mail": {"message_id": "review-1"}} | no_bound_review_receipt
            {"mail": {"status": "queued"}} | review_receipt_not_acknowledged
            {"more": [{"from": "h", "to": "w", "status": "received", "message_id": "m", "created": 21, "message": " /goal t2 go"}]} | review_receipt_superseded
            {"more": [{"from": "h", "to": "w", "status": "received", "message_id": "m", "created": 21, "message": "thanks"}]} | review_verified_on_main received
            {"row": {"cli_start": 1}} | handoff_worker_changed
            {"row": {"bootstrap_pid": 999999999}} | handoff_worker_changed
            {"row": {"worktree": "/none"}} | interactive_review_unverified
            {"approved": "review-1"} | rolling_report_changed
            {"approved": "r", "task": {"status": "in_progress"}, "more": [{"from": "w", "to": "h", "status": "received", "message_id": "r", "created": 30, "message": "done"}]} | review_verified_on_main received
            {"approved": "r", "task": {"status": "in_progress", "owner": ""}, "more": [{"from": "w", "to": "h", "status": "received", "message_id": "r", "created": 30, "message": "done"}]} | review_task_not_completed
            {"approved": "r", "more": [{"from": "w", "to": "h", "status": "queued", "message_id": "r", "created": 30, "message": "done"}]} | review_receipt_not_acknowledged"#,
        );
        // A client people type into proves itself by its own relay use, and its pane must be there to look at.
        let cli = arr![pid, start, "g"].dumps(false, true);
        let typed = format!(
            r#"{{"row": {{"execution": "interactive", "native_goal": null, "mcp_verified": false, "interactive_mcp_evidence": "context_receive_send_observed", "interactive_mcp_cli": {cli}}}}}"#
        );
        assert_eq!(ask(&typed), "interactive_review_unverified");
        let foreign = obj! { "row" => obj! { "worktree" => path("foreign").to_str() } };
        assert_eq!(
            ask(&foreign.dumps(false, true)),
            "review_repository_mismatch"
        );
        // Work on top of the review may not be landed for an approved next task.
        git(&work, "commit -q --allow-empty -m later");
        let rolling = r#"{"approved": "r", "more": [{"from": "w", "to": "h", "status": "received", "message_id": "r", "created": 30, "message": "done"}]}"#;
        check(r#"{} | review_verified_on_main received"#);
        check(&format!("{rolling} | review_checkout_not_landed"));
        std::fs::write(work.join("new"), "x").unwrap();
        check(r#"{} | review_checkout_dirty"#);
    }

    // The launcher's own cases: only context, mailbox and a note to the head, in that order and from one client.
    #[test]
    fn a_typed_client_proves_its_own_relay_use() {
        let place = tempfile::tempdir().unwrap();
        let ledger = ledger::Ledger::new(&place.path().join("launches"), 8).unwrap();
        let pid = i64::from(std::process::id());
        let row = obj! {
            "launch_id" => "a".repeat(64), "generation" => "g1", "worker_id" => "w", "head_id" => "head", "task_id" => "t",
            "agent" => "one", "execution" => "interactive", "state" => "cli_started", "cli_pid" => pid,
            "cli_start" => ledger::process_identity(pid).unwrap().1,
        };
        let held = (ledger, row.clone());
        let (read, send) = ("mios_agent_receive", "mios_agent_send");
        let inbox = obj! { "agent_id" => "w", "messages" => arr![] };
        let other = obj! { "agent_id" => "x", "messages" => arr![] };
        let note =
            |to: &str, status: &str| obj! { "to" => to, "status" => status, "message_id" => "m" };
        let sent = note("head", "queued");
        let none = Json::Null;
        for (n, (stored, calls, proven)) in [
            (
                obj! {},
                vec![(SELF, &none), (read, &inbox), (send, &sent)],
                true,
            ),
            (obj! {}, vec![(read, &inbox), (send, &sent)], false),
            (obj! {}, vec![(SELF, &none), (send, &sent)], false),
            (
                obj! {},
                vec![(SELF, &none), (read, &other), (send, &sent)],
                false,
            ),
            (
                obj! {},
                vec![
                    (SELF, &none),
                    (read, &inbox),
                    (send, &note("head", "outcome_unknown")),
                ],
                false,
            ),
            (
                obj! {},
                vec![
                    (SELF, &none),
                    (read, &inbox),
                    (send, &note("peer", "queued")),
                ],
                false,
            ),
            (
                obj! { "generation" => "other" },
                vec![(SELF, &none), (read, &inbox), (send, &sent)],
                false,
            ),
        ]
        .into_iter()
        .enumerate()
        {
            held.0.write(&row.clone().with(&stored)).unwrap();
            let mut shown = None;
            for (name, answer) in calls {
                let _ = observe_over(&mut shown, &held, name, answer);
            }
            let now = held.0.get(row.s("launch_id")).unwrap().unwrap();
            assert_eq!(now.has("interactive_mcp_evidence"), proven, "{n}");
            if proven {
                let cli = arr![pid, row.get("cli_start"), "g1"];
                assert_eq!(now.get("interactive_mcp_cli"), Some(&cli));
                assert!(now.int("interactive_mcp_observed_ns").unwrap() > 0);
                assert!(!now.has("mcp_verified"));
                let other = ledger::public(&now.with(&obj! { "cli_start" => 1 }));
                assert!(!other.has("interactive_mcp_evidence"));
            }
        }
        for change in [
            obj! { "execution" => "headless" },
            obj! { "cli_start" => 1 },
            obj! { "agent" => "" },
        ] {
            assert!(
                this_client(&row.clone().with(&change)).is_err(),
                "{change:?}"
            );
        }
    }
}
