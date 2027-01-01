// AI-hint: Records on a worker's receipt that its interactive client read its context, its mail and then wrote to its head.
// AI-related: usr/lib/mios/mios_worker_launch.py, tools/native/mios-agent-relay/src/front/ledger.rs
use super::{common::*, ledger, names::SELF};
use crate::{arr, obj};
use ledger::Ledger;
use mios_runtime::support::Json;
use std::sync::Mutex;

/// The client process and this server of an interactive worker; another one starts the sequence again.
fn identity(row: &Json) -> Option<Json> {
    let role = verified_workspace()?;
    let verified = ["workspace_worker", "workspace_head"].contains(&&*role);
    verified.then(|| client(row)).flatten()
}
fn client(row: &Json) -> Option<Json> {
    let (pid, start) = (row.int("cli_pid")?, row.int("cli_start")?);
    let own = i64::from(std::process::id());
    let ours = is_id(row.s("agent"))
        && (row.s("execution"), row.s("state")) == ("interactive", "cli_started")
        && ledger::process_identity(pid).ok()?.1 as i64 == start
        && ledger::descendant(own, pid);
    let served = ledger::process_identity(own).ok()?.1;
    let names = ["launch_id", "generation", "worker_id", "head_id"].map(|key| row.s(key));
    ours.then(|| arr![names.to_vec(), pid, start, own, served])
}

/// How far the client of one identity has come.
#[derive(Clone, PartialEq)]
enum Step {
    Context,
    Receive,
    Observed,
}
type Progress = Mutex<Option<(Json, Step)>>;
static PROGRESS: Progress = Mutex::new(None);

/// A worker tool answered ANSWER to NAME. Evidence only: whatever goes wrong here never changes that answer.
pub fn observe(held: &(Ledger, Json), name: &str, answer: &Json) {
    let _ = step(&PROGRESS, &identity, held, name, answer);
}
fn step(
    progress: &Progress,
    identity: &dyn Fn(&Json) -> Option<Json>,
    (ledger, row): &(Ledger, Json),
    name: &str,
    answer: &Json,
) -> Res<()> {
    let Some(who) = identity(row) else {
        return Ok(());
    };
    let mut progress = lock(progress);
    let step = progress
        .as_ref()
        .filter(|(held, _)| *held == who)
        .map(|held| held.1.clone());
    let next = match (name, step) {
        (SELF, None) => Step::Context,
        ("mios_agent_receive", Some(Step::Context))
            if !answer.has("error")
                && answer.s("agent_id") == row.s("worker_id")
                && matches!(answer.get("messages"), Some(Json::List(_))) =>
        {
            Step::Receive
        }
        ("mios_agent_send", Some(Step::Receive))
            if !answer.has("error")
                && answer.s("to") == row.s("head_id")
                && ["queued", "received"].contains(&answer.s("status"))
                && !answer.s("message_id").is_empty() =>
        {
            let same = ledger.locked(|| {
                let now = ledger.get(row.s("launch_id"))?;
                let Some(now) = now.filter(|now| identity(now).as_ref() == Some(&who)) else {
                    return Ok(false);
                };
                let cli = arr![
                    now.get("cli_pid"),
                    now.get("cli_start"),
                    now.get("generation")
                ];
                ledger.write(&now.with(&obj! {
                    "interactive_mcp_evidence" => "context_receive_send_observed",
                    "interactive_mcp_observed_ns" => now_ns(), "interactive_mcp_cli" => cli,
                }))?;
                Ok(true)
            })?;
            if !same {
                return Ok(());
            }
            Step::Observed
        }
        _ => return Ok(()),
    };
    *progress = Some((who, next));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sequence and its refusals are those of tests/test-mios-worker-review.py.
    #[test]
    fn only_context_then_mail_then_a_note_to_the_head_is_evidence() {
        let inbox = || obj! { "agent_id" => "w", "messages" => arr![] };
        let sent = |to: &str, status: &str, id: &str| obj! { "to" => to, "status" => status, "message_id" => id };
        let (receive, send) = ("mios_agent_receive", "mios_agent_send");
        let good = || (send, sent("h", "queued", "m"));
        let own = || (SELF, Json::Null);
        for (case, calls, later, seen) in [
            (
                "in order",
                vec![own(), (receive, inbox()), good()],
                "g",
                true,
            ),
            (
                "context again",
                vec![own(), (receive, inbox()), own(), good()],
                "g",
                true,
            ),
            ("no context", vec![(receive, inbox()), good()], "g", false),
            ("no mail", vec![own(), good()], "g", false),
            (
                "another's mail",
                vec![
                    own(),
                    (receive, obj! { "agent_id" => "x", "messages" => arr![] }),
                    good(),
                ],
                "g",
                false,
            ),
            (
                "a failed read",
                vec![
                    own(),
                    (receive, inbox().with(&obj! { "error" => "x" })),
                    good(),
                ],
                "g",
                false,
            ),
            (
                "to a peer",
                vec![own(), (receive, inbox()), (send, sent("p", "queued", "m"))],
                "g",
                false,
            ),
            (
                "unknown outcome",
                vec![
                    own(),
                    (receive, inbox()),
                    (send, sent("h", "outcome_unknown", "m")),
                ],
                "g",
                false,
            ),
            (
                "no ID",
                vec![own(), (receive, inbox()), (send, sent("h", "queued", ""))],
                "g",
                false,
            ),
            (
                "a new generation",
                vec![own(), (receive, inbox()), good()],
                "other",
                false,
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let held = Ledger::new(&temp.path().join("receipts"), 2).unwrap();
            let row = obj! {
                "launch_id" => "a".repeat(64), "generation" => "g", "worker_id" => "w", "head_id" => "h",
                "cli_pid" => 123, "cli_start" => 456, "state" => "cli_started",
            };
            held.write(&row.clone().with(&obj! { "generation" => later }))
                .unwrap();
            let held = (held, row);
            let who = |row: &Json| Some(arr![row.get("generation"), row.get("cli_start")]);
            let progress = Mutex::new(None);
            for (name, answer) in calls {
                step(&progress, &who, &held, name, &answer).unwrap();
            }
            let row = held.0.get(&"a".repeat(64)).unwrap().unwrap();
            let public = ledger::public(&row);
            assert_eq!(public.has("interactive_mcp_evidence"), seen, "{case}");
            assert_eq!(row.has("interactive_mcp_cli"), seen, "{case}");
            if seen {
                assert_eq!(row.get("interactive_mcp_cli"), Some(&arr![123, 456, "g"]));
                assert!(row.int("interactive_mcp_observed_ns") > Some(0));
                let restarted = ledger::public(&row.with(&obj! { "cli_start" => 999 }));
                assert!(!restarted.has("interactive_mcp_evidence"), "{case}");
            }
        }
    }

    /// The identity is the kernel's: this test process stands for both the client and its server.
    #[test]
    fn a_headless_foreign_or_replaced_client_has_no_identity() {
        let own = i64::from(std::process::id());
        let start = ledger::process_identity(own).unwrap().1;
        let row = obj! {
            "launch_id" => "a", "generation" => "g", "worker_id" => "w", "head_id" => "h", "agent" => "x",
            "execution" => "interactive", "state" => "cli_started", "cli_pid" => own, "cli_start" => start,
        };
        let found = [
            obj! {},
            obj! { "execution" => "headless" },
            obj! { "state" => "exited" },
            obj! { "cli_start" => 1 },
            obj! { "cli_pid" => 1 },
            obj! { "agent" => "" },
        ]
        .map(|change| client(&row.clone().with(&change)).is_some());
        assert_eq!(found, [true, false, false, false, false, false]);
    }
}
