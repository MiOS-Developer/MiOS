// AI-hint: Relay calls of a workspace session, task dispatch runs, plans, repair and worker refill.
// AI-related: usr/lib/mios/mios_worker_launch.py
use super::{common::*, delivery, fleet, headctx, ledger, mail, names::*, relay, worker};
use crate::{arr, obj};
use ledger::Ledger;
use mail::HeadKey;
use mios_runtime::support::Json;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant},
};

const LIVE_CLAIM: [&str; 2] = ["pending", "in_progress"];
const CURRENT: [&str; 2] = ["current", "updated"];

struct Pending {
    confirm: String,
    made: Instant,
    revision: String,
    jobs: Vec<Json>,
}
static PENDING_RUNS: Mutex<BTreeMap<HeadKey, Pending>> = Mutex::new(BTreeMap::new());

/// `row[key]` for a string.
fn text_at<'a>(row: &'a Json, key: &str) -> Res<&'a str> {
    row.get(key)
        .and_then(Json::as_str)
        .ok_or_else(|| Fail::Other(format!("missing {key}")))
}
fn int_at(row: &Json, key: &str) -> Res<i64> {
    row.int(key)
        .ok_or_else(|| Fail::Other(format!("missing {key}")))
}
fn number_at(row: &Json, key: &str) -> f64 {
    row.get(key).and_then(Json::number).unwrap_or(0.0)
}
fn truth(row: &Json, key: &str) -> bool {
    row.get(key).is_some_and(Json::truthy)
}
fn items(value: &Json) -> &[Json] {
    match value {
        Json::List(rows) => rows,
        _ => &[],
    }
}
/// The task a launch works on now.
fn active_task(row: &Json) -> Res<&str> {
    match row.s("current_task_id") {
        "" => text_at(row, "task_id"),
        task => Ok(task),
    }
}
/// `text.lstrip()`: Python also strips the four separator controls.
fn left_stripped(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}
fn first(rows: &[Json], count: usize) -> &[Json] {
    &rows[..rows.len().min(count)]
}
/// The named keys ROW has.
fn pick(row: &Json, keys: &[&str]) -> Json {
    Json::Dict(
        keys.iter()
            .filter_map(|key| Some((key.to_string(), row.get(key)?.clone())))
            .collect(),
    )
}

fn relay_state(ledger: &Ledger) -> Res<Json> {
    let path = ledger.root.with_file_name("state.json");
    let state = strict_json(&std::fs::read_to_string(path)?)?;
    match (state.get("agents"), state.get("messages")) {
        (Some(Json::Dict(_)), Some(Json::List(_))) => Ok(state),
        _ => fail("malformed relay state"),
    }
}
/// Every readable receipt, in directory order.
fn receipts(ledger: &Ledger) -> Res<Vec<Json>> {
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(&ledger.root)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(id) = name.strip_suffix(".json").filter(|id| is_hex(id)) {
            rows.extend(ledger.get(id)?);
        }
    }
    Ok(rows)
}
fn message_known(state: &Json, id: &str) -> bool {
    let mut messages = state.list("messages").iter();
    messages.any(|m| m.s("message_id") == id)
}
fn inbox(state: &Json, worker: &str) -> Vec<Json> {
    let mine = state
        .list("messages")
        .iter()
        .filter(|m| m.s("to") == worker);
    mine.cloned().collect()
}
fn agent<'a>(state: &'a Json, id: &str) -> &'a Json {
    let found = state.get("agents").and_then(|agents| agents.get(id));
    found.unwrap_or(&Json::Null)
}
/// (eligible tasks, every task) of the canonical registry.
fn tasks(root: &Path) -> Res<(Vec<Json>, Vec<Json>)> {
    if let Json::List(parts) = fleet::fleet_registry_state(root)? {
        if let Ok([Json::List(ready), Json::Dict(rows)]) = <[Json; 2]>::try_from(parts) {
            return Ok((ready, rows.into_iter().map(|row| row.1).collect()));
        }
    }
    fail("malformed task registry")
}
/// Every claim by its ID and by its numeric alias; an alias of two claims refuses the whole read.
fn claims(rows: &[Json]) -> Res<BTreeMap<String, Json>> {
    let Json::Dict(index) = mail::claim_index(rows) else {
        return fail("malformed task registry");
    };
    let index: BTreeMap<String, Json> = index.into_iter().collect();
    let numbers = rows.iter().filter_map(|row| row.int("number"));
    let mut aliases = numbers.map(|number| format!("task_{number}"));
    if aliases.any(|alias| !index.contains_key(&alias)) {
        return blocked("ambiguous_task_alias");
    }
    Ok(index)
}
fn head_live(ctx: &Json, head: &Json) -> bool {
    truth(ctx, "visible")
        && !truth(head, "closed")
        && !truth(head, "paused")
        && number_at(head, "expires") > now()
}
/// The registered head process is unchanged and this one runs under it.
fn under_head(head: &Json) -> Res<bool> {
    let (cli, start) = ledger::process_identity(int_at(head, "runtime_pid")?)?;
    Ok(head.get("runtime_start") == Some(&start.to_json())
        && ledger::descendant(std::process::id().into(), cli))
}
fn worker_processes_unchanged(row: &Json) -> Res<bool> {
    let bootstrap = int_at(row, "bootstrap_pid")?;
    Ok(
        row.get("bootstrap_start") == Some(&ledger::process_identity(bootstrap)?.1.to_json())
            && ledger::descendant(int_at(row, "cli_pid")?, bootstrap),
    )
}
fn worker_pane_unchanged(ctx: &Json, row: &Json) -> Res<bool> {
    let launch = text_at(row, "launch_id")?;
    let seen = tmux(
        ctx.at("ui.socket")
            .and_then(Json::as_str)
            .ok_or("missing socket")?,
        &[
            "display-message",
            "-pt",
            text_at(row, "pane")?,
            "#{pane_dead}|#{pane_pid}|#{@mios-workspace-worker}|#{@mios-worker-launch-id}|#{@mios-mcp-owner}",
        ],
    )?;
    let expected = format!(
        "0|{}|{}|{launch}|{launch}",
        int_at(row, "bootstrap_pid")?,
        text_at(ctx, "head_pane")?
    );
    Ok(seen == expected)
}

/// Exactly these keys, each a non-blank string of at most 512 characters, with valid identifiers.
fn plan_item(item: &Json, keys: &[&str]) -> bool {
    item.rows().len() == keys.len()
        && keys.iter().all(|key| {
            let value = item.s(key);
            !left_stripped(value).is_empty() && value.chars().count() <= 512
        })
        && ["worker", "task", "id"]
            .iter()
            .all(|key| is_id(item.s(key)))
}
fn check_jobs(jobs: Option<&Json>) -> Res<Vec<Json>> {
    let jobs = jobs.map(items).unwrap_or_default();
    if !(1..=64).contains(&jobs.len()) {
        return blocked("invalid_plan");
    }
    let mut seen = BTreeSet::new();
    for job in jobs {
        if !plan_item(job, &["worker", "task", "id", "objective", "action"])
            || !["continue", "launch", "answer"].contains(&job.s("action"))
            || !["worker", "task", "id"]
                .iter()
                .all(|key| seen.insert((*key, job.s(key))))
            || left_stripped(job.s("objective")).starts_with('/')
        {
            return blocked("invalid_plan_item");
        }
    }
    Ok(jobs.to_vec())
}

/// The first call previews the jobs. The second consumes the confirmation and dispatches them in order.
pub fn dispatch_run(args: &Json) -> Res<Json> {
    let Some(binding) = mail::bound_head()? else {
        return blocked("verified_head_required");
    };
    let only = |key| args.rows().len() == 1 && args.has(key);
    if only("prepare") {
        let jobs = check_jobs(args.get("prepare"))?;
        let ctx = headctx::head_context(true)?;
        let revision = ledger::worktree_identity(text_at(&ctx, "head_worktree")?)?.0;
        let confirm = token_hex(16)?;
        let preview = obj! { "confirm" => confirm, "revision" => revision, "jobs" => jobs };
        let made = Instant::now();
        let run = Pending {
            confirm,
            made,
            revision,
            jobs,
        };
        lock(&PENDING_RUNS).insert(binding, run);
        return Ok(preview);
    }
    if !only("confirm") {
        return blocked("invalid_confirmation");
    }
    let run = take_confirmed(&mut lock(&PENDING_RUNS), &binding, args.s("confirm"))?;
    let mut receipts = Vec::new();
    for job in &run.jobs {
        let done = match mail::bound_head() {
            Ok(Some(now)) if now == binding => dispatch_one(&binding, &run.revision, job),
            Ok(_) => blocked("head_changed"),
            Err(error) => Err(error),
        };
        receipts.push(arr![job.s("id"), outcome(done)]);
    }
    Ok(obj! { "receipts" => receipts })
}
fn take_confirmed(
    runs: &mut BTreeMap<HeadKey, Pending>,
    binding: &HeadKey,
    confirm: &str,
) -> Res<Pending> {
    if runs
        .get(binding)
        .is_some_and(|run| run.confirm == confirm && run.made.elapsed() <= Duration::from_secs(600))
    {
        runs.remove(binding)
            .ok_or_else(|| Fail::Blocked("stale_confirmation".into()))
    } else {
        blocked("stale_confirmation")
    }
}
/// A refusal is its code. After any other failure the message may have been sent.
fn outcome(done: Res<Json>) -> Json {
    done.unwrap_or_else(|error| match error {
        Fail::Blocked(code) => Json::Str(code),
        _ => "check_receipt".to_json(),
    })
}

fn dispatch_one(binding: &HeadKey, revision: &str, job: &Json) -> Res<Json> {
    let ctx = headctx::head_context(true)?;
    let ledger = headctx::ledger(None)?;
    let (w, key, id) = (job.s("worker"), job.s("task"), job.s("id"));
    let (_, rows) = tasks(&fleet::fleet_registry(&ctx)?)?;
    let index = claims(&rows)?;
    let task = index.get(key).unwrap_or(&Json::Null);
    if task.s("owner") != w || !LIVE_CLAIM.contains(&task.s("status")) {
        return blocked("claim_changed");
    }
    let head_id = text_at(&ctx, "head_id")?;
    let relay_dir = ledger.root.parent().ok_or("no relay directory")?;
    let rosters = mail::peer_rosters(relay_dir, Some(head_id))?;
    if mail::exclude_peer_claims(vec![task.clone()], &rows, &rosters).is_empty() {
        return blocked("peer_claim");
    }
    let state = relay_state(&ledger)?;
    if !head_live(&ctx, agent(&state, head_id)) {
        return blocked("head_changed");
    }
    if message_known(&state, id) {
        return blocked("existing_receipt");
    }
    if job.s("action") == "continue" {
        let row = pick(job, &["worker", "task", "id", "objective"]);
        let done = head_plan(&obj! { "plan" => arr![row] })?;
        let status = done.list("receipts").first().and_then(|r| items(r).get(1));
        return Ok(status.ok_or("no receipt")?.clone());
    }
    let mut started = receipts(&ledger)?;
    started.retain(|row| row.s("worker_id") == w && row.s("state") == "cli_started");
    if job.s("action") == "launch" {
        let worktree = text_at(&ctx, "head_worktree")?;
        if !started.is_empty()
            || state.get("agents").is_some_and(|agents| agents.has(w))
            || ledger::worktree_identity(worktree)?.0 != revision
        {
            return blocked("launch_binding_changed");
        }
        let request = obj! {
            "request_id" => id, "generation" => ctx.get("generation"), "worker_id" => w, "task_id" => key,
            "agent" => "codex", "worktree" => "auto", "revision" => revision, "execution" => "headless",
            "task" => job.s("objective"),
        };
        let result = worker::call(LAUNCH, &request);
        return Ok(pick(&result, &["state", "launch_id", "blocker"]));
    }
    let [row] = &started[..] else {
        return blocked("ambiguous_launch");
    };
    if !headctx::matches_head(row, &ctx) {
        return blocked("ambiguous_launch");
    }
    if active_task(row)? != key
        || !["blocked", "goal_dispatch_deferred_blocked"].contains(&row.s("native_goal"))
    {
        return blocked("binding_changed");
    }
    let mail = Json::List(inbox(&state, w));
    let blocker = fleet::worker_refill_blocker(row, agent(&state, w), task, &mail, now());
    if blocker.as_str() != Some("native_goal_blocked")
        || row.s("headless_status") != "waiting"
        || items(&mail).iter().any(|m| m.s("status") == "queued")
    {
        return blocked("review_inbox_or_hold");
    }
    send(binding, w, id, format!("For {key}: {}", job.s("objective")))
}
fn send(binding: &HeadKey, to: &str, id: &str, message: String) -> Res<Json> {
    let args = obj! { "to" => to, "message_id" => id, "message" => message };
    let receipt = mail::head_mail(binding, "mios_agent_send", &args)?;
    Ok(receipt.get("status").ok_or("missing status")?.clone())
}

/// Correct a malformed goal token only: the answer, and the row to store once the replacement is queued.
fn repair_proposal(row: &Json, inbox: &[Json], old: &str) -> Res<(Json, Option<Json>)> {
    let task = text_at(row, "current_task_id")?;
    let dispatched = row.at("goal_dispatch.message_id").and_then(Json::as_str);
    if row.s("native_goal") != "worker_goal_dispatch_invalid"
        || row.s("handoff_message_id") != old
        || fleet::handoff_message_id(row).as_str() != Some(old)
        || row.s("goal_message_id") == old
        || dispatched == Some(old)
        || fleet::goal_dispatch_mode(row).as_str() != Some("exact")
    {
        return blocked("repair_requires_rejected_dispatch");
    }
    let named = |id: &str| -> Vec<Json> {
        let rows = inbox.iter().filter(|m| m.s("message_id") == id);
        rows.cloned().collect()
    };
    let originals = named(old);
    let [original] = &originals[..] else {
        return blocked("repair_requires_queued_original");
    };
    if fleet::handoff_delivery(row, &originals).s("state") != "queued" {
        return blocked("repair_requires_queued_original");
    }
    let tokens: Vec<&str> = text_at(original, "message")?.splitn(3, ' ').collect();
    let text = match tokens[..] {
        ["/goal", wrong, text]
            if is_id(wrong)
                && wrong != task
                && !left_stripped(text).is_empty()
                && text.chars().count() <= 1500 =>
        {
            text
        }
        _ => return blocked("repair_requires_wrong_task_token"),
    };
    let mut amended = row.clone();
    amended.put(
        "handoff_digest",
        ledger::digest(&arr!["correct-task", old, task]),
    );
    let id = fleet::handoff_message_id(&amended);
    let mid = id.as_str().ok_or("missing message id")?;
    amended.put("handoff_message_id", mid);
    let message = format!("/goal {task} {text}");
    if inbox
        .iter()
        .any(|m| m.s("status") == "queued" && ![old, mid].contains(&m.s("message_id")))
    {
        return blocked("repair_other_pending_mail");
    }
    let replacement = named(mid);
    match &replacement[..] {
        [] => {
            let args =
                obj! { "to" => row.s("worker_id"), "message_id" => mid, "message" => message };
            Ok((obj! { "send" => args }, None))
        }
        [sent]
            if sent.s("message") == message
                && delivery::head_goal(&amended, &replacement.to_json())? != Json::Null
                && number_at(sent, "created") >= number_at(original, "created") =>
        {
            amended.put("superseded_dispatch_id", old);
            amended.put("updated", now_ns());
            let bound = obj! { "bound" => mid, "verify_native_goal" => task, "superseded" => old };
            Ok((bound, Some(amended)))
        }
        _ => blocked("repair_message_changed"),
    }
}

/// This head's launch whose handoff was sent as OLD; a launch without a handoff matches no ID.
fn dispatched_as(row: &Json, ctx: &Json, old: &str) -> bool {
    headctx::matches_head(row, ctx)
        && row.get("handoff_message_id").and_then(Json::as_str) == Some(old)
}

/// The verified sender previews a replacement, then binds it after delivery.
pub fn repair_dispatch(old: &str) -> Res<Json> {
    let ctx = headctx::head_context(true)?;
    let root = fleet::fleet_registry(&ctx)?;
    let ledger = headctx::ledger(None)?;
    let index = claims(&tasks(&root)?.1)?;
    let mut found = receipts(&ledger)?;
    found.retain(|row| dispatched_as(row, &ctx, old));
    let ([one], true) = (&found[..], truth(&ctx, "visible")) else {
        return blocked("repair_ambiguous_binding");
    };
    ledger.locked(|| {
        let row = ledger.get(text_at(one, "launch_id")?)?;
        let state = relay_state(&ledger)?;
        let Some(row) = row.filter(|row| headctx::matches_head(row, &ctx)) else {
            return blocked("repair_binding_changed");
        };
        let head = agent(&state, text_at(&ctx, "head_id")?);
        let worker = text_at(&row, "worker_id")?;
        let task = index
            .get(text_at(&row, "current_task_id")?)
            .unwrap_or(&Json::Null);
        let none = Json::List(Vec::new());
        if !under_head(head)?
            || !head_live(&ctx, head)
            || task.s("owner") != worker
            || !LIVE_CLAIM.contains(&task.s("status"))
            || fleet::worker_refill_blocker(&row, agent(&state, worker), task, &none, now())
                .truthy()
            || !worker_processes_unchanged(&row)?
        {
            return blocked("repair_inactive_binding");
        }
        if !worker_pane_unchanged(&ctx, &row)? {
            return blocked("repair_worker_changed");
        }
        let (result, amended) = repair_proposal(&row, &inbox(&state, worker), old)?;
        if let Some(amended) = amended {
            ledger.write(&amended)?;
        }
        Ok(result)
    })
}

fn check_plan(plan: Option<&Json>) -> Res<&[Json]> {
    let plan = plan.map(items).unwrap_or_default();
    if !(1..=64).contains(&plan.len()) {
        return blocked("invalid_plan");
    }
    let mut seen = BTreeSet::new();
    for item in plan {
        let (worker, id) = (item.s("worker"), item.s("id"));
        if !plan_item(item, &["worker", "task", "objective", "id"])
            || seen.contains(worker)
            || seen.contains(id)
        {
            return blocked("invalid_plan_item");
        }
        seen.extend([worker, id]);
    }
    Ok(plan)
}
/// Why this idle worker may not continue its task now.
fn check_continuation(row: &Json, state: &Json, claim: &Json, item: &Json) -> Res<()> {
    let (worker, task) = (item.s("worker"), item.s("task"));
    if row.s("worker_id") != worker
        || active_task(row)? != task
        || claim.s("owner") != worker
        || !LIVE_CLAIM.contains(&claim.s("status"))
    {
        return blocked("claim_changed");
    }
    let mail = Json::List(inbox(state, worker));
    let reason = fleet::worker_refill_blocker(row, agent(state, worker), claim, &mail, now());
    if let Some(reason) = reason.as_str() {
        return blocked(reason);
    }
    if row.s("native_goal") == "complete" {
        return blocked("review_completed_goal");
    }
    if !CURRENT.contains(&row.s("checkout_status")) {
        return blocked("checkout_review");
    }
    if truth(row, "handoff_message_id") {
        let evidence = fleet::handoff_delivery(row, items(&mail));
        if !evidence.truthy() || !fleet::handoff_goal_verified(row, &evidence) {
            return blocked("verify_handoff_first");
        }
    }
    if message_known(state, item.s("id")) {
        return blocked("existing_receipt");
    }
    Ok(())
}

fn continue_task(
    row: &Json,
    state: &Json,
    claim: &Json,
    item: &Json,
    send: impl FnOnce(String) -> Res<Json>,
) -> Res<Json> {
    check_continuation(row, state, claim, item)?;
    send(format!("/goal {} {}", item.s("task"), item.s("objective")))
}

/// Send independent continuations under the current head lease only.
pub fn head_plan(args: &Json) -> Res<Json> {
    let Some(binding) = mail::bound_head()? else {
        return blocked("verified_head_required");
    };
    let plan = check_plan(args.get("plan"))?;
    let ctx = headctx::head_context(true)?;
    let ledger = headctx::ledger(None)?;
    let index = claims(&tasks(&fleet::fleet_registry(&ctx)?)?.1)?;
    let mut launches = receipts(&ledger)?;
    launches.retain(|row| headctx::matches_head(row, &ctx) && row.s("state") == "cli_started");
    let run = |item: &Json| -> Res<Json> {
        let (worker, task) = (item.s("worker"), item.s("task"));
        let mut mine = launches.iter().filter(|row| row.s("worker_id") == worker);
        let (Some(launch), None) = (mine.next(), mine.next()) else {
            return blocked("ambiguous_launch");
        };
        let row = ledger.get(launch.s("launch_id"))?;
        let state = relay_state(&ledger)?;
        if !head_live(&ctx, agent(&state, text_at(&ctx, "head_id")?))
            || mail::bound_head()?.as_ref() != Some(&binding)
        {
            return blocked("head_changed");
        }
        let Some(row) = row.filter(|row| headctx::matches_head(row, &ctx)) else {
            return blocked("claim_changed");
        };
        let claim = index.get(task).unwrap_or(&Json::Null);
        continue_task(&row, &state, claim, item, |message| {
            send(&binding, worker, item.s("id"), message)
        })
    };
    Ok(plan_receipts(plan, run))
}
fn plan_receipts(plan: &[Json], run: impl Fn(&Json) -> Res<Json>) -> Json {
    let each = plan
        .iter()
        .map(|item| arr![item.s("id"), outcome(run(item))]);
    obj! { "receipts" => each.collect::<Vec<_>>() }
}

/// The witnessed head's list arguments. Malformed values are refused, never defaulted.
fn list_bounds(args: &Json) -> Res<(bool, usize)> {
    let online_only = match args.get("online_only").map(Json::as_str) {
        None | Some(Some("true")) => true,
        Some(Some("false")) => false,
        _ => return blocked("invalid_list_online_only"),
    };
    let limit = args
        .get("limit")
        .map_or(Some(LIST_LIMIT_DEFAULT), Json::as_str)
        .filter(|text| matches(r"[1-9][0-9]{0,2}", text))
        .and_then(|text| text.parse().ok())
        .filter(|limit| *limit <= LIST_LIMIT_MAX as usize);
    match limit {
        Some(limit) => Ok((online_only, limit)),
        None => blocked("invalid_list_limit"),
    }
}
/// The roster in relay order as compact rows: one bounded page for a head, every live row for a worker.
fn list_page(rows: &[Json], bounds: Option<(bool, usize)>) -> Json {
    let (online_only, limit) = bounds.unwrap_or((true, usize::MAX));
    let live = |row: &&Json| truth(row, "online") || truth(row, "pending");
    let shown: Vec<&Json> = rows.iter().filter(|r| !online_only || live(r)).collect();
    let page: Vec<Json> = shown
        .iter()
        .take(limit)
        .map(|row| pick(row, &["agent_id", "kind", "online", "pending"]))
        .collect();
    let returned = page.len();
    let mut answer = obj! {
        "agents" => page, "registered" => rows.len(), "offline_hidden" => rows.len() - shown.len(),
    };
    if bounds.is_some() {
        answer.put("returned", returned);
        answer.put("truncated", shown.len() > returned);
    }
    answer
}

pub fn relay_call(name: &str, args: &Json) -> Res<Json> {
    if name == "mios_agent_next" {
        if mail::bound_head()?.is_none() || args.truthy() {
            return blocked("verified_head_required");
        }
        return worker_next(true, false);
    }
    if name == "mios_agent_plan" {
        return if args.rows().len() == 1 && args.has("plan") {
            head_plan(args)
        } else {
            dispatch_run(args)
        };
    }
    let binding = headctx::find_worker()?;
    if binding.is_none()
        && (WORKER_MAIL.contains(&name)
            || ["mios_agent_register", "mios_agent_unregister"].contains(&name))
    {
        if let Some(head) = mail::bound_head()? {
            return mail::head_mail(&head, name, args);
        }
    }
    let (ledger, row) = match binding {
        Some(binding) if !WORKER_READ.contains(&name) => binding,
        binding => return relay_read(name, args, binding.is_some()),
    };
    if !WORKER_MAIL.contains(&name) {
        return blocked("worker_relay_action_not_allowed");
    }
    let launch = text_at(&row, "launch_id")?;
    let token = ledger.read_lease(launch)?;
    let request = if name == "mios_agent_send" && args.get("to") != row.get("head_id") {
        let relay_dir = ledger.root.parent().ok_or("no relay directory")?;
        let note = mail::peer_note(relay_dir, &row, args, now())?;
        mail::relay_args(&row, name, &note, &token)?
    } else {
        mail::relay_args(&row, name, args, &token)?
    };
    match relay::agent_relay_call(name, &request) {
        // Receive is read-only. Sends and acknowledgements are never replayed.
        Err(Fail::Timeout(_)) if name == "mios_agent_receive" => {}
        answer => return answer,
    }
    let same = |now: &Json| {
        ["launch_id", "worker_id", "generation", "cli_pid", "head_id"]
            .iter()
            .all(|key| now.get(key) == row.get(key))
    };
    match headctx::find_worker()? {
        Some((ledger, now)) if same(&now) => {
            if ledger.read_lease(launch)? != token {
                return blocked("worker_lease_changed");
            }
        }
        _ => return blocked("worker_process_changed"),
    }
    relay::agent_relay_call(name, &request)
}
fn relay_read(name: &str, args: &Json, worker: bool) -> Res<Json> {
    let role = verified_workspace();
    if name != "mios_agent_list" || role.is_none() {
        return relay::agent_relay_call(name, args);
    }
    let mut args = args.clone();
    let mut bounds = None;
    if !worker && role.as_deref() == Some("workspace_head") {
        bounds = Some(list_bounds(&args)?);
        for key in LIST_ARGS {
            args.take(key);
        }
    }
    let data = relay::agent_relay_call(name, &args)?;
    Ok(list_page(data.list("agents"), bounds))
}

enum View {
    Full,
    Brief,
    /// The tasks peer heads hold.
    Recovery(BTreeSet<String>),
}

/// Current task options and the head's workers, read fresh, never from saved mappings.
pub fn worker_next(brief: bool, recovery: bool) -> Res<Json> {
    let ctx = headctx::head_context(true)?;
    let root = fleet::fleet_registry(&ctx)?;
    let ledger = headctx::ledger(None)?;
    let state = relay_state(&ledger)?;
    let head_id = text_at(&ctx, "head_id")?;
    let head = agent(&state, head_id);
    if !head_live(&ctx, head) {
        return blocked("handoff_lease_unavailable");
    }
    if !under_head(head)? {
        return blocked("handoff_head_changed");
    }
    let (eligible, rows) = tasks(&root)?;
    let index = claims(&rows)?;
    let view = if recovery {
        let relay_dir = ledger.root.parent().ok_or("no relay directory")?;
        let peers = mail::peer_rosters(relay_dir, Some(head_id))?;
        let held = items(&peers)
            .iter()
            .flat_map(|peer| peer.get("members").map(Json::rows).unwrap_or_default());
        View::Recovery(held.filter_map(|m| Some(m.1.as_str()?.into())).collect())
    } else if brief {
        View::Brief
    } else {
        View::Full
    };
    let mut launches = receipts(&ledger)?;
    // Adopted viewer tiles are not workers: no refill, no target accounting.
    launches.retain(|row| headctx::matches_head(row, &ctx) && !row.is_true("adopted"));
    let registry = root.join("tasks.jsonl").to_string_lossy().into_owned();
    board(
        head_id,
        &state,
        (&eligible, &index),
        &launches,
        &view,
        &registry,
    )
}

fn board(
    head_id: &str,
    state: &Json,
    (eligible, index): (&[Json], &BTreeMap<String, Json>),
    launches: &[Json],
    view: &View,
    registry: &str,
) -> Res<Json> {
    let claim_of = |id: &str| index.get(id).unwrap_or(&Json::Null);
    let time = now();
    let mut by_worker: BTreeMap<&str, Vec<Json>> = BTreeMap::new();
    let mut replies_by: BTreeMap<&str, Vec<Json>> = BTreeMap::new();
    for m in state.list("messages") {
        by_worker.entry(m.s("to")).or_default().push(m.clone());
        if m.s("to") == head_id {
            replies_by.entry(m.s("from")).or_default().push(m.clone());
        }
    }
    let inboxes: BTreeMap<&str, Json> = by_worker
        .into_iter()
        .map(|(worker, mail)| (worker, Json::List(mail)))
        .collect();
    let no_mail = Json::List(Vec::new());
    let (mut counts, mut blockers) = (obj! {}, Vec::new());
    let mut note = |worker: &str, task: &str, reason: &str| {
        counts.put(reason, counts.int(reason).unwrap_or(0) + 1);
        blockers.push(obj! { "worker_id" => worker, "task_id" => task, "reason" => reason });
    };
    let (mut recovery, mut released, mut workers) = (Vec::new(), BTreeSet::new(), Vec::new());
    let (mut continuations, mut attention) = (Vec::new(), Vec::new());
    let (mut reviews, mut interactive) = (Vec::new(), Vec::new());
    for row in launches {
        let w = text_at(row, "worker_id")?;
        let active = active_task(row)?;
        let (claim, seat) = (claim_of(active), agent(state, w));
        let replies = replies_by.get(w).map(Vec::as_slice).unwrap_or_default();
        let witnessed = mail::review_requests(row, seat, replies, time);
        if row.s("execution") == "interactive" && row.s("state") == "cli_started" {
            let status = if witnessed.truthy() {
                "review_outcome_unrecorded"
            } else {
                "no_bound_review_receipt"
            };
            interactive.push(obj! { "worker_id" => w, "task_id" => active, "status" => status });
        }
        reviews.extend_from_slice(items(&witnessed));
        let inbox = inboxes.get(w).unwrap_or(&no_mail);
        let blocker = fleet::worker_refill_blocker(row, seat, claim, inbox, time);
        let blocker = blocker.as_str();
        // An exact pending receipt is shown even if its unread mail also blocks refill.
        let evidence = fleet::handoff_delivery(row, items(inbox));
        let unverified = evidence.truthy() && !fleet::handoff_goal_verified(row, &evidence);
        if let View::Recovery(held) = view {
            let id = claim.get("id").and_then(Json::as_str);
            let alias = claim.int("number").map(|n| format!("task_{n}"));
            let why = if unverified {
                "review_handoff"
            } else if held.contains(active)
                || id.is_some_and(|id| held.contains(id))
                || alias.is_some_and(|alias| held.contains(&alias))
            {
                "peer_claim"
            } else {
                blocker.unwrap_or_default()
            };
            recovery.push(mail::recovery_entry(row, claim, why, inbox));
        }
        if unverified {
            let intent = row.get("goal_dispatch").unwrap_or(&Json::Null);
            let same = intent.get("message_id") == evidence.get("message_id");
            let mut item = obj! { "worker_id" => w, "task_id" => active }.with(&evidence);
            item.put("goal_state", intent.get("state").filter(|_| same));
            attention.push(item);
            note(w, active, blocker.unwrap_or("exact_goal_unverified"));
            continue;
        }
        if let Some(blocker) = blocker {
            note(w, active, blocker);
            continue;
        }
        let checkout = CURRENT.contains(&row.s("checkout_status"));
        let complete = row.s("native_goal") == "complete";
        if claim.s("owner") == w && LIVE_CLAIM.contains(&claim.s("status")) && checkout && !complete
        {
            continuations.push(arr![w, active, claim.get("number")]);
        }
        let created = |m: &Json| number_at(m, "created");
        let since = items(inbox)
            .iter()
            .filter(|m| m.s("from") == head_id)
            .map(created)
            .fold(0.0, f64::max);
        let fresh = replies.iter().filter(|m| {
            !["startup-", "attached-", "review-"]
                .iter()
                .any(|kind| m.s("message_id").starts_with(kind))
                && created(m) >= since
                && created(m) > number_at(row, "handoff_at")
        });
        let newest = fresh
            .clone()
            .reduce(|best, m| if created(m) > created(best) { m } else { best });
        let oldest = fresh.min_by(|a, b| created(a).total_cmp(&created(b)));
        let (Some(report), Some(oldest)) = (newest, oldest) else {
            note(w, active, "no_recent_worker_report");
            continue;
        };
        let acknowledged = report.s("status") == "received";
        let pid = |key| row.get(key).filter(|pid| **pid != Json::Null);
        if complete
            && acknowledged
            && claim.s("status") == "completed"
            && checkout
            && pid("verified_reviewer_pid") == pid("cli_pid")
        {
            released.insert(w);
        }
        let owned: Vec<_> = eligible
            .iter()
            .filter(|t| t.s("owner") == w && t.s("id") != active)
            .map(|t| t.s("id"))
            .collect();
        workers.push(obj! {
            "launch_id" => row.get("launch_id"), "worker_id" => w, "from_task_id" => active,
            "report_id" => report.get("message_id"), "acknowledged" => acknowledged,
            "waiting_since" => oldest.get("created"), "dispatch_mode" => fleet::goal_dispatch_mode(row),
            "owned" => owned,
        });
    }
    if let View::Recovery(_) = view {
        recovery.sort_by(|a, b| a.s("worker").cmp(b.s("worker")));
        let (issues, ready): (Vec<Json>, Vec<Json>) =
            recovery.into_iter().partition(|item| item.has("reason"));
        let mut seen = BTreeSet::new();
        let ready: Vec<&Json> = ready
            .iter()
            .filter(|item| seen.insert(item.s("worker")))
            .collect();
        let batches: Vec<_> = ready
            .chunks(64)
            .map(|plan| obj! { "plan" => plan })
            .collect();
        return Ok(obj! {
            "head" => head_id, "batches" => batches, "review" => issues,
            "dispatch_attention" => attention, "review_requests" => first(&reviews, 32),
        });
    }
    workers.sort_by(|a, b| {
        let since = |w| number_at(w, "waiting_since");
        since(a)
            .total_cmp(&since(b))
            .then_with(|| a.s("worker_id").cmp(b.s("worker_id")))
    });
    reviews.sort_by_cached_key(|r| {
        let key = |name| r.s(name).to_owned();
        (
            r.s("delivery") != "queued",
            key("worker_id"),
            key("receipt_id"),
        )
    });
    // Free tasks keep the shared roadmap order the daemon uses.
    let mut free = Vec::new();
    for task in eligible.iter().filter(|t| !truth(t, "owner")) {
        let row = claim_of(task.s("id"));
        if !truth(row, "owner") && row.s("status") == "pending" {
            free.push(row);
        }
    }
    attention.sort_by(|a, b| a.s("worker_id").cmp(b.s("worker_id")));
    blockers.sort_by_cached_key(|b| (b.s("reason") == "running", b.s("worker_id").to_owned()));
    let brief = matches!(view, View::Brief);
    let shown = if brief { 3 } else { 32 };
    let running = counts.int("running").unwrap_or(0);
    let acknowledged = workers.iter().filter(|w| w.is_true("acknowledged")).count();
    let summary = obj! {
        "tracked_launches" => blockers.len() + workers.len(), "running_reported" => running,
        "blocked" => blockers.len() as i64 - running, "reports_to_review" => workers.len() - acknowledged,
        "reports_acknowledged" => acknowledged,
    };
    let mut readiness = obj! {
        "counts" => counts, "workers" => first(&blockers, shown), "truncated" => blockers.len() > shown,
        "summary" => summary, "review_request_count" => reviews.len(),
        "review_requests" => first(&reviews, shown), "interactive_review" => first(&interactive, shown),
    };
    let offered = &free[..free.len().min(workers.len())];
    if !brief {
        let refill = propose_refill(&workers, &released, &free);
        let keys = [
            "id",
            "number",
            "priority",
            "size",
            "title",
            "workstream",
            "goal",
            "epic",
        ];
        let candidates = offered.iter().map(|t| {
            Json::Dict(
                keys.iter()
                    .map(|k| (k.to_string(), t.get(k).to_json()))
                    .collect(),
            )
        });
        let candidates: Vec<_> = candidates.collect();
        return Ok(obj! {
            "registry" => registry, "waiting" => workers, "available" => free.len(),
            "proposed_refill" => refill, "dispatch_attention" => attention,
            "readiness" => readiness, "candidates" => candidates,
        });
    }
    readiness.put("attention_total", attention.len());
    let number = |id: &str| claim_of(id).get("number").to_json();
    let waiting = workers.iter().map(|w| {
        let owned = w.list("owned").iter().filter_map(Json::as_str);
        let owned: Vec<Json> = owned.map(number).collect();
        arr![
            w.s("worker_id"),
            number(w.s("from_task_id")),
            w.get("acknowledged"),
            owned
        ]
    });
    let waiting: Vec<_> = waiting.collect();
    let candidates: Vec<_> = offered.iter().map(|t| t.get("number")).collect();
    Ok(obj! {
        "registry" => registry, "available" => free.len(), "continuations" => first(&continuations, 8),
        "continuation_count" => continuations.len(), "dispatch_attention" => first(&attention, 3),
        "readiness" => readiness,
        "columns" => ["worker_id", "current_number", "acknowledged", "other_eligible_numbers"],
        "waiting" => waiting, "candidates" => candidates,
    })
}

/// Rows to review for a refill. A read never claims a task.
fn propose_refill(workers: &[Json], released: &BTreeSet<&str>, free: &[&Json]) -> Vec<Json> {
    let ready = workers
        .iter()
        .filter(|w| released.contains(w.s("worker_id")) && w.list("owned").is_empty());
    // Only roadmap-linked tasks are proposed.
    let jobs = free
        .iter()
        .filter(|t| items(&fleet::roadmap_cost(t)).first() == Some(&Json::Bool(false)));
    ready
        .zip(jobs)
        .map(|(w, t)| {
            pick(w, &["worker_id", "launch_id", "from_task_id", "report_id"])
                .with(&obj! { "task_id" => t.get("id") })
        })
        .collect()
}

/// (inode, modification time) of the registry files.
fn revision(root: &Path) -> Res<[(u64, i64, i64); 2]> {
    let of = |name| -> Res<_> {
        let info = std::fs::metadata(root.join(name))?;
        Ok((info.ino(), info.mtime(), info.mtime_nsec()))
    };
    Ok([of("tasks.jsonl")?, of("TASKS.md")?])
}

/// Head-only local command: bind reviewed transitions, claiming first with `claim`. It sends no message.
pub fn handoff(list: &Json, claim: bool) -> Res<Json> {
    if items(list).is_empty() {
        return blocked("invalid_handoff_batch");
    }
    let ctx = headctx::head_context(true)?;
    let root = fleet::fleet_registry(&ctx)?;
    let ledger = headctx::ledger(None)?;
    let mut baseline = revision(&root)?;
    let mut registry = fleet::fleet_registry_state(&root)?;
    let mut results = Vec::new();
    for item in items(list) {
        let mut step = || -> Res<()> {
            let Some(launch) = item.get("launch_id").and_then(Json::as_str) else {
                return blocked("invalid_handoff");
            };
            let bound = ledger.locked(|| {
                bind_handoff(&ledger, &ctx, item, launch, claim, &registry, || {
                    Ok(revision(&root)? == baseline)
                })
            })?;
            if let Some(result) = bound {
                results.push(result);
                return Ok(());
            }
            // The claim is a compare-and-set outside the launch lock. The whole live
            // binding, owner and lease are checked again after it.
            let (task, worker) = (item.s("task_id"), item.s("worker_id"));
            fleet::fleet_task(&root, &["claim", task, worker, "--exact"])?;
            let again = handoff(&arr![item], false)?;
            let mut result = items(&again).first().ok_or("no result")?.clone();
            result.put("claimed_task_id", task);
            results.push(result);
            baseline = revision(&root)?;
            registry = fleet::fleet_registry_state(&root)?;
            Ok(())
        };
        match step() {
            Err(Fail::Blocked(code)) => results.push(obj! { "blocker" => code }),
            done => done?,
        }
    }
    Ok(Json::List(results))
}
/// Under the ledger lock: the bound receipt, or None when the task must be claimed first.
fn bind_handoff(
    ledger: &Ledger,
    ctx: &Json,
    item: &Json,
    launch: &str,
    claim: bool,
    registry: &Json,
    unchanged: impl FnOnce() -> Res<bool>,
) -> Res<Option<Json>> {
    let mut row = ledger.get(launch)?.unwrap_or(Json::Null);
    let state = relay_state(ledger)?;
    let time = now().floor();
    let change = fleet::handoff_check(&row, ctx, item, registry, &state, time, claim)?.truthy();
    if !under_head(agent(&state, text_at(ctx, "head_id")?))? {
        return blocked("handoff_head_changed");
    }
    if !worker_pane_unchanged(ctx, &row)? || !worker_processes_unchanged(&row)? {
        return blocked("handoff_worker_changed");
    }
    if !unchanged()? {
        return blocked("handoff_registry_changed");
    }
    let target = item.s("task_id");
    if change {
        let rows = items(registry).get(1).unwrap_or(&Json::Null);
        if claim && !rows.get(target).is_some_and(|task| truth(task, "owner")) {
            return Ok(None);
        }
        row.put("current_task_id", target);
        row.put("handoff_at", time as i64);
        row.put("handoff_digest", ledger::digest(item));
        row.put("updated", now_ns());
        row = fleet::bind_dispatch_mode(&row)?;
        ledger.write(&row)?;
    }
    let exact = truth(&row, "handoff_message_id");
    let mut result = obj! {
        "worker_id" => text_at(&row, "worker_id")?, "current_task_id" => text_at(&row, "current_task_id")?,
        "duplicate" => !change, "dispatch_mode" => if exact { "exact" } else { "legacy" },
    };
    let evidence = fleet::handoff_delivery(&row, state.list("messages"));
    if evidence.truthy() {
        result.put("dispatch", evidence);
    }
    Ok(Some(result))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Json {
        strict_json(text).unwrap()
    }
    fn code<T: std::fmt::Debug>(done: Res<T>) -> String {
        match done {
            Err(Fail::Blocked(code)) => code,
            other => format!("{other:?}"),
        }
    }
    /// One row a line, its cells between bars.
    fn table<const N: usize>(text: &str) -> Vec<[&str; N]> {
        let lines = text.trim().lines().map(|line| line.trim().split(" | "));
        lines
            .map(|line| line.collect::<Vec<_>>().try_into().unwrap())
            .collect()
    }
    /// A verified idle launch of head h, changed by FIELDS.
    fn launch(fields: &Json) -> Json {
        parse(
            r#"{"state":"cli_started","cli_pid":9,"handoff_capable_pid":9,"verified_reviewer_pid":9,"mcp_verified":true,"headless_status":"waiting","checkout_status":"current","generation":"g","head_id":"h"}"#,
        )
        .with(fields)
    }
    const DISPATCHED: &str = r#"{"launch_id":"0000","worker_id":"w0","task_id":"T-0","current_task_id":"T-0","handoff_digest":"d","handoff_at":10,"goal_dispatch_pid":9,"goal_dispatch_protocol":"exact-goal-v1","handoff_message_id":"dispatch-28f0bf154d05cd4f988f02e5275ca478ffe00e809797"}"#;

    // Every expected text below is the Python launcher's answer to the same input.
    #[test]
    fn boards_plans_and_repairs_answer_as_the_launcher() {
        let state = parse(
            r#"{"agents":{"h":{"expires":9000000000,"runtime_pid":1,"runtime_start":2},"w0":{"parent_agent_id":"h","expires":9000000000},"w1":{"parent_agent_id":"h","expires":9000000000},"w2":{"parent_agent_id":"h","expires":9000000000},"w3":{"parent_agent_id":"h","expires":9000000000}},"messages":[{"from":"h","to":"w0","message_id":"dispatch-28f0bf154d05cd4f988f02e5275ca478ffe00e809797","status":"queued","created":11},{"from":"w2","to":"h","message_id":"r1","status":"received","created":20},{"from":"w2","to":"h","message_id":"r2","status":"received","created":20},{"from":"w3","to":"h","message_id":"startup-1","status":"received","created":20}]}"#,
        );
        let rows = [
            r#"{"id":"T-0","number":0,"owner":"w0","status":"pending","goal":""}"#,
            r#"{"id":"T-1","number":1,"owner":"w1","status":"in_progress","goal":""}"#,
            r#"{"id":"T-2","number":2,"owner":"w2","status":"completed","goal":""}"#,
            r#"{"id":"T-3","number":3,"owner":"w3","status":"in_progress","goal":""}"#,
            r#"{"id":"T-4","number":4,"owner":"","status":"pending","goal":""}"#,
            r#"{"id":"T-5","number":5,"owner":"","status":"pending","goal":"g"}"#,
            r#"{"id":"T-6","number":6,"owner":"w3","status":"pending","goal":""}"#,
        ]
        .map(parse);
        let eligible = [5, 4, 6].map(|n: usize| rows[n].clone());
        let launches = [
            r#"{"launch_id":"3333","worker_id":"w3","task_id":"T-3","native_goal":"active"}"#,
            r#"{"launch_id":"1111","worker_id":"w1","task_id":"T-1","headless_status":"running","execution":"interactive"}"#,
            r#"{"launch_id":"2222","worker_id":"w2","task_id":"T-2","native_goal":"complete"}"#,
            DISPATCHED,
        ]
        .map(|fields| launch(&parse(fields)));
        let index = claims(&rows).unwrap();
        let show = |view| {
            let tasks = (&eligible[..], &index);
            board("h", &state, tasks, &launches, &view, "/r/tasks.jsonl").unwrap()
        };
        assert_eq!(
            show(View::Brief).compact(false, true),
            r#"{"registry":"/r/tasks.jsonl","available":2,"continuations":[["w3","T-3",3]],"continuation_count":1,"dispatch_attention":[{"worker_id":"w0","task_id":"T-0","message_id":"dispatch-28f0bf154d05cd4f988f02e5275ca478ffe00e809797","state":"queued","goal_state":null}],"readiness":{"counts":{"no_recent_worker_report":1,"running":1,"unread_mail":1},"workers":[{"worker_id":"w0","task_id":"T-0","reason":"unread_mail"},{"worker_id":"w3","task_id":"T-3","reason":"no_recent_worker_report"},{"worker_id":"w1","task_id":"T-1","reason":"running"}],"truncated":false,"summary":{"tracked_launches":4,"running_reported":1,"blocked":2,"reports_to_review":0,"reports_acknowledged":1},"review_request_count":0,"review_requests":[],"interactive_review":[{"worker_id":"w1","task_id":"T-1","status":"no_bound_review_receipt"}],"attention_total":1},"columns":["worker_id","current_number","acknowledged","other_eligible_numbers"],"waiting":[["w2",2,true,[]]],"candidates":[5]}"#
        );
        assert_eq!(
            show(View::Recovery(["task_1".to_owned()].into())).compact(false, true),
            r#"{"head":"h","batches":[{"plan":[{"worker":"w3","task":"T-3","id":"recover-ecde51256459625bd51b9620a2135e95adeca0f1","objective":"Continue your current owned implementation in this worktree. Preserve edits, finish the missing acceptance criteria, run a focused check and send changed paths, commit or exact blocker to your head over MCP."}]}],"review":[{"worker":"w0","task":"T-0","reason":"review_handoff","checkout":"current","goal":null},{"worker":"w1","task":"T-1","reason":"peer_claim","checkout":"current","goal":null},{"worker":"w2","task":"T-2","reason":"review_completion","checkout":"current","goal":"complete"}],"dispatch_attention":[{"worker_id":"w0","task_id":"T-0","message_id":"dispatch-28f0bf154d05cd4f988f02e5275ca478ffe00e809797","state":"queued","goal_state":null}],"review_requests":[]}"#
        );
        let mut full = show(View::Full);
        assert_eq!(full.take("readiness").unwrap().list("workers").len(), 3);
        assert_eq!(
            full.compact(false, true),
            r#"{"registry":"/r/tasks.jsonl","waiting":[{"launch_id":"2222","worker_id":"w2","from_task_id":"T-2","report_id":"r1","acknowledged":true,"waiting_since":20,"dispatch_mode":"legacy","owned":[]}],"available":2,"proposed_refill":[{"worker_id":"w2","launch_id":"2222","from_task_id":"T-2","report_id":"r1","task_id":"T-5"}],"dispatch_attention":[{"worker_id":"w0","task_id":"T-0","message_id":"dispatch-28f0bf154d05cd4f988f02e5275ca478ffe00e809797","state":"queued","goal_state":null}],"candidates":[{"id":"T-5","number":5,"priority":null,"size":null,"title":null,"workstream":null,"goal":"g","epic":null}]}"#
        );
        // A peer that holds no task claims nothing, not even a launch whose task is unknown.
        let gone = launch(&parse(
            r#"{"launch_id":"4444","worker_id":"w3","task_id":"gone"}"#,
        ));
        let idle_peer = View::Recovery(["".to_owned()].into());
        let answer = board("h", &state, (&[], &index), &[gone], &idle_peer, "").unwrap();
        assert_eq!(answer.list("review")[0].s("reason"), "review_claim");
        let second = rows[2].clone().with(&obj! { "number" => 1 });
        let twice = [rows[1].clone(), second];
        assert_eq!(code(claims(&twice)), "ambiguous_task_alias");

        // A continuation needs an idle worker, a live claim and a fresh id.
        let state = parse(
            r#"{"agents":{"w3":{"parent_agent_id":"h","expires":9000000000}},"messages":[{"from":"w3","to":"h","message_id":"old"}]}"#,
        );
        let row = launch(&parse(
            r#"{"launch_id":"3333","worker_id":"w3","task_id":"T-3"}"#,
        ));
        for [change, owner, id, want] in table(
            r#"
            {} | w3 | new | queued
            {"paused":true} | w3 | new | paused
            {"headless_status":"running"} | w3 | new | running
            {"native_goal":"blocked"} | w3 | new | native_goal_blocked
            {"native_goal":"complete"} | w3 | new | review_completed_goal
            {"checkout_status":"operation"} | w3 | new | checkout_review
            {"handoff_message_id":"x"} | w3 | new | verify_handoff_first
            {"current_task_id":"T-4"} | w3 | new | claim_changed
            {} | w1 | new | claim_changed
            {} | w3 | old | existing_receipt"#,
        ) {
            let row = row.clone().with(&parse(change));
            let claim = obj! { "owner" => owner, "status" => "in_progress" };
            let item = obj! { "worker" => "w3", "task" => "T-3", "objective" => "Go", "id" => id };
            let sent = std::cell::RefCell::new(Vec::new());
            let done = plan_receipts(&[item], |item| {
                continue_task(&row, &state, &claim, item, |message| {
                    sent.borrow_mut().push(message);
                    Ok("queued".to_json())
                })
            });
            let receipts = obj! { "receipts" => arr![arr![id, want]] };
            assert_eq!(done, receipts, "{change} {owner} {id}");
            let told: &[&str] = if want == "queued" {
                &["/goal T-3 Go"]
            } else {
                &[]
            };
            assert_eq!(sent.into_inner(), told, "{change} {owner} {id}");
        }

        // Python's strip() counts the separator controls as blank.
        for [kind, changes, want] in table(
            r#"
            plan | [{}] | Ok(())
            plan | [{},{}] | invalid_plan_item
            jobs | [{"action":"launch"}] | Ok(())
            jobs | [{}] | invalid_plan_item
            jobs | [{"action":"answer","objective":" /goal x"}] | invalid_plan_item
            jobs | [{"action":"answer","objective":"\u001c/goal x"}] | invalid_plan_item
            jobs | [{"action":"answer","objective":" \u001f"}] | invalid_plan_item
            jobs | [{"action":"stop"}] | invalid_plan_item"#,
        ) {
            let item = parse(r#"{"worker":"w","task":"t","objective":"Go","id":"m"}"#);
            let list = parse(changes);
            let list = items(&list).iter().map(|change| item.clone().with(change));
            let list = Json::List(list.collect());
            let done = match kind {
                "plan" => check_plan(Some(&list)).map(|_| ()),
                _ => check_jobs(Some(&list)).map(|_| ()),
            };
            assert_eq!(code(done), want, "{kind} {changes}");
        }
        assert_eq!(code(check_plan(None)), "invalid_plan");

        let head = |id: &str| -> HeadKey { (id.into(), "g".into(), "s".into(), "%1".into()) };
        let pending = Pending {
            confirm: "yes".into(),
            made: Instant::now(),
            revision: "r".into(),
            jobs: vec![],
        };
        let mut runs = BTreeMap::from([(head("h"), pending)]);
        for (n, (id, confirm, ok)) in [
            ("h", "no", false),
            ("other", "yes", false),
            ("h", "yes", true),
            ("h", "yes", false),
        ]
        .into_iter()
        .enumerate()
        {
            let taken = take_confirmed(&mut runs, &head(id), confirm);
            assert_eq!(taken.is_ok(), ok, "{n}: {id} {confirm}");
        }
        assert_eq!(outcome(blocked("claim_changed")), "claim_changed".to_json());
        assert_eq!(outcome(fail("broken pipe")), "check_receipt".to_json());

        // A wrong goal token is previewed, then bound.
        let row = launch(&parse(DISPATCHED))
            .with(&obj! { "native_goal" => "worker_goal_dispatch_invalid" });
        let old = row.s("handoff_message_id");
        let original = parse(
            r#"{"from":"h","to":"w0","status":"queued","created":11,"message":"/goal T-9 implement it"}"#,
        )
        .with(&obj! { "message_id" => old });
        let (answer, amended) =
            repair_proposal(&row, std::slice::from_ref(&original), old).unwrap();
        assert_eq!(
            answer.compact(false, true),
            r#"{"send":{"to":"w0","message_id":"dispatch-aabe58d459c1426cea30c2c02634282bbdced2fa4eda","message":"/goal T-0 implement it"}}"#
        );
        assert_eq!(amended, None);
        let sent = original.clone().with(answer.get("send").unwrap());
        let (answer, amended) =
            repair_proposal(&row, &[original.clone(), sent.clone()], old).unwrap();
        assert_eq!(answer.s("verify_native_goal"), "T-0");
        let amended = amended.unwrap();
        assert_eq!(amended.s("handoff_message_id"), answer.s("bound"));
        assert_eq!(amended.s("superseded_dispatch_id"), old);
        let changed = sent.with(&obj! { "message" => "/goal T-0 changed" });
        assert_eq!(
            code(repair_proposal(&row, &[original.clone(), changed], old)),
            "repair_message_changed"
        );
        assert!(dispatched_as(&row, &row, old));
        assert!(!dispatched_as(&row, &obj! { "head_id" => "other" }, old));
        let idle = launch(&obj! { "launch_id" => "1111" });
        assert!(!dispatched_as(&idle, &idle, ""));
        let right = original.with(&obj! { "message" => "/goal T-0 implement it" });
        assert_eq!(
            code(repair_proposal(&row, &[right], old)),
            "repair_requires_wrong_task_token"
        );

        // List bounds are refused, not defaulted.
        for [args, want] in table(
            r#"
            {} | Ok((true, 25))
            {"online_only":"false","limit":"100"} | Ok((false, 100))
            {"limit":"0"} | invalid_list_limit
            {"limit":"1"} | Ok((true, 1))
            {"limit":"25"} | Ok((true, 25))
            {"limit":"100"} | Ok((true, 100))
            {"limit":"abc"} | invalid_list_limit
            {"limit":"2.5"} | invalid_list_limit
            {"online_only":"yes"} | invalid_list_online_only
            {"online_only":"True"} | invalid_list_online_only
            {"online_only":"1"} | invalid_list_online_only
            {"online_only":""} | invalid_list_online_only
            {"online_only":null} | invalid_list_online_only
            {"limit":"101"} | invalid_list_limit
            {"limit":"1000"} | invalid_list_limit
            {"limit":""} | invalid_list_limit
            {"limit":" 5"} | invalid_list_limit
            {"limit":"007"} | invalid_list_limit
            {"limit":5} | invalid_list_limit
            {"limit":null} | invalid_list_limit
            {"online_only":true} | invalid_list_online_only"#,
        ) {
            assert_eq!(code(list_bounds(&parse(args))), want, "{args}");
        }
        let rows = [(true, 0), (false, 0), (false, 2)].map(
            |(online, pending)| obj! { "agent_id" => "a", "online" => online, "pending" => pending, "label" => "x" },
        );
        assert_eq!(
            list_page(&rows, Some((true, 1))).compact(false, true),
            r#"{"agents":[{"agent_id":"a","online":true,"pending":0}],"registered":3,"offline_hidden":1,"returned":1,"truncated":true}"#
        );
        assert!(!list_page(&rows, None).has("returned"));
    }

    const ROSTER: &str = "front::dispatch::tests::a_session_lists_only_what_its_role_may_see";
    /// Starts itself again with its own settings: the relay there keeps each request and answers 110 agents.
    #[test]
    fn a_session_lists_only_what_its_role_may_see() {
        if let Some(dir) = env("ROSTER_DIR") {
            return roster_session(Path::new(&dir));
        }
        let top = tempfile::tempdir().unwrap();
        let file = |name: &str| top.path().join(name).display().to_string();
        let rows = (0..110).map(|i| {
            obj! {
                "agent_id" => format!("a{i:03}"), "kind" => "codex", "role" => "worker", "workspace_id" => "ws",
                "label" => "x".repeat(40), "online" => i == 5 || i == 50, "pending" => i64::from(i == 100),
            }
        });
        let reply =
            obj! { "ok" => true, "result" => obj! { "agents" => rows.collect::<Vec<_>>() } };
        std::fs::write(file("reply"), reply.dumps(false, true)).unwrap();
        let toml = format!(
            "[mcp.agents]\nenabled = true\nbinary = {:?}\n",
            file("relay")
        );
        std::fs::write(file("user.toml"), toml).unwrap();
        let mut child = std::process::Command::new("sh");
        let script = r#"printf '#!/bin/sh\ncat > "$ROSTER_DIR/asked"\ncat "$ROSTER_DIR/reply"\n' > "$ROSTER_DIR/relay"
chmod +x "$ROSTER_DIR/relay"; exec "$0" --exact --nocapture "$1""#;
        child
            .args(["-c", script])
            .arg(std::env::current_exe().unwrap());
        child.arg(ROSTER).env("ROSTER_DIR", top.path());
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        for (name, value) in [
            ("MIOS_AGENT_RELAY_STATE", file("state")),
            ("MIOS_VENDOR_TOML", vendor.into()),
            ("MIOS_HOST_TOML", file("none")),
            ("MIOS_USER_TOML", file("user.toml")),
        ] {
            child.env(name, value);
        }
        for name in [
            "TMUX",
            "TMUX_PANE",
            "MIOS_WORKER_LAUNCH_ID",
            "MIOS_AGENT_ROLE",
        ] {
            child.env_remove(name);
        }
        let done = child.output().unwrap();
        assert!(
            done.status.success(),
            "{}{}",
            text(&done.stdout),
            text(&done.stderr)
        );
    }
    fn roster_session(dir: &Path) {
        let asked = || {
            let request = std::fs::read_to_string(dir.join("asked")).ok();
            let _ = std::fs::remove_file(dir.join("asked"));
            request.map(|request| parse(&request))
        };
        let list = |role: &str, args: &str| {
            set_verified_workspace((!role.is_empty()).then(|| role.into()));
            let args = parse(args);
            match role {
                "workspace_worker" => relay_read("mios_agent_list", &args, true),
                _ => relay_call("mios_agent_list", &args),
            }
        };
        let (head, worker) = ("workspace_head", "workspace_worker");
        let ids = |to: i64| (0..to).map(|i| format!("a{i:03}")).collect::<Vec<_>>();
        let live = ["a005", "a050", "a100"].map(String::from);
        for (role, args, agents, counts) in [
            (head, "{}", live.to_vec(), r#"[110, 107, 3, false]"#),
            (
                head,
                r#"{"limit":"2"}"#,
                live[..2].to_vec(),
                "[110, 107, 2, true]",
            ),
            (
                head,
                r#"{"online_only":"true","limit":"3"}"#,
                live.to_vec(),
                "[110, 107, 3, false]",
            ),
            (
                head,
                r#"{"online_only":"false"}"#,
                ids(25),
                "[110, 0, 25, true]",
            ),
            (
                head,
                r#"{"online_only":"false","limit":"100"}"#,
                ids(100),
                "[110, 0, 100, true]",
            ),
            (worker, "{}", live.to_vec(), "[110, 107]"),
        ] {
            let page = list(role, args).unwrap();
            let shown = page.list("agents").iter().map(|row| {
                let keys: Vec<_> = row.rows().iter().map(|field| &*field.0).collect();
                assert_eq!(
                    keys,
                    ["agent_id", "kind", "online", "pending"],
                    "{role} {args}"
                );
                row.s("agent_id").to_owned()
            });
            assert_eq!(shown.collect::<Vec<_>>(), agents, "{role} {args}");
            let told: Vec<_> = page.rows()[1..]
                .iter()
                .map(|field| field.1.clone())
                .collect();
            assert_eq!(Json::List(told).dumps(false, true), counts, "{role} {args}");
            let request = asked().unwrap();
            assert_eq!(request.s("action"), "list");
            assert!(
                LIST_ARGS.iter().all(|key| !request.has(key)),
                "{role} {args}"
            );
        }
        let whole = parse(&std::fs::read_to_string(dir.join("reply")).unwrap());
        assert_eq!(list("", "{}").as_ref(), Ok(whole.get("result").unwrap()));
        asked().unwrap();
        // Refused before the relay is asked. Only a head's list takes the bounds.
        let odd = "unexpected fields";
        for (role, args, refusal) in [
            (head, r#"{"limit":"0"}"#, "invalid_list_limit"),
            (head, r#"{"online_only":"yes"}"#, "invalid_list_online_only"),
            (head, r#"{"limit":"2","scope":"local"}"#, odd),
            ("", r#"{"limit":"2"}"#, odd),
            (worker, r#"{"limit":"2"}"#, odd),
        ] {
            let told = code(list(role, args));
            assert!(told.contains(refusal), "{role} {args}: {told}");
            assert_eq!(asked(), None, "{role} {args}");
        }

        // The rows of a session follow its role too.
        let tools = || [worker::tool_rows(), relay::agent_relay_tools().unwrap()].concat();
        let rows = |role: Option<&str>| {
            set_verified_workspace(role.map(Into::into));
            let rows = mail::project_relay_rows(tools()).unwrap();
            let bare = mail::project_relay_rows(vec![]).unwrap();
            let bare: Vec<_> = bare.iter().map(|row| row.s("name").to_owned()).collect();
            (rows, bare)
        };
        let named = |rows: &[Json], name: &str| rows.iter().find(|r| r.s("name") == name).cloned();
        let (plain, none) = rows(None);
        assert_eq!(none, Vec::<String>::new());
        assert_eq!(named(&plain, ADOPT), None);
        let mut kept = tools();
        kept.retain(|row| row.s("name") != ADOPT);
        assert_eq!(plain, kept);
        let listing = named(&plain, "mios_agent_list").unwrap();
        assert_eq!(listing.at("inputSchema.properties"), Some(&obj! {}));
        for tool in ["mios_agent_next", "mios_agent_plan"] {
            let args = if tool.ends_with("plan") {
                obj! { "plan" => arr![] }
            } else {
                obj! {}
            };
            assert_eq!(
                code(relay_call(tool, &args)),
                "verified_head_required",
                "{tool}"
            );
        }
        let (leading, own) = rows(Some(head));
        assert_eq!(own, HEAD_ONLY_TOOLS);
        assert!(named(&leading, ADOPT).is_some());
        let stop = named(&leading, STOP_WORKER).unwrap();
        assert!(stop.at("inputSchema.properties.launch_id").is_some());
        assert!(stop.at("inputSchema.properties.head_token").is_none());
        let schema = named(&leading, "mios_agent_list").unwrap();
        let schema = schema.get("inputSchema").unwrap();
        let keys: Vec<_> = schema
            .at("properties")
            .unwrap()
            .rows()
            .iter()
            .map(|p| &*p.0)
            .collect();
        assert_eq!(
            keys.iter().collect::<BTreeSet<_>>(),
            LIST_ARGS.iter().collect()
        );
        assert_eq!(schema.get("required"), Some(&arr![]));
        assert_eq!(schema.get("additionalProperties"), Some(&Json::Bool(false)));
    }

    struct Server(String);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = tmux(&self.0, &["kill-server"]);
        }
    }

    #[test]
    fn a_reviewed_handoff_binds_once_to_the_live_pane() {
        let place = tempfile::tempdir().unwrap();
        let ledger = Ledger::new(&place.path().join("launches"), 2).unwrap();
        let server = Server(place.path().join("s").display().to_string());
        let new = "-f /dev/null new-session -d -P -F #{pane_id}|#{pane_pid} sleep 60";
        let made = tmux(&server.0, &new.split(' ').collect::<Vec<_>>()).unwrap();
        let (pane, pid) = made.split_once('|').unwrap();
        let pid: i64 = pid.parse().unwrap();
        let start = |pid| ledger::process_identity(pid).unwrap().1;
        let id = "a".repeat(64);
        let row = launch(&obj! {
            "launch_id" => id, "worker_id" => "w", "task_id" => "old", "execution" => "headless", "pane" => pane, "head_pane" => "%99",
            "cli_pid" => pid, "handoff_capable_pid" => pid, "verified_reviewer_pid" => pid,
            "bootstrap_pid" => pid, "bootstrap_start" => start(pid),
        });
        ledger.write(&row).unwrap();
        let own = i64::from(std::process::id());
        let mut state = parse(
            r#"{"agents":{"w":{"parent_agent_id":"h","expires":9000000000}},"messages":[{"from":"w","to":"h","message_id":"r","status":"received","created":9}]}"#,
        );
        let save = |state: &Json, start: u64| {
            let head = obj! { "expires" => 9_000_000_000_i64, "runtime_pid" => own, "runtime_start" => start };
            let agents = state.get("agents").unwrap().clone();
            let agents = agents.with(&obj! { "h" => head });
            let state = state.clone().with(&obj! { "agents" => agents });
            let path = place.path().join("state.json");
            std::fs::write(path, state.compact(false, true)).unwrap();
        };
        let ctx = obj! {
            "head_id" => "h", "generation" => "g", "visible" => true, "head_pane" => "%99",
            "ui" => obj! { "socket" => server.0 },
        };
        let item = obj! {
            "launch_id" => id, "worker_id" => "w", "from_task_id" => "old", "task_id" => "new", "report_id" => "r",
        };
        let registry = |owner: &str| {
            let task = obj! { "id" => "new", "owner" => owner, "status" => "pending" };
            arr![arr![task], obj! { "new" => task }]
        };
        let bind = |owner: &str, claim, same| {
            bind_handoff(&ledger, &ctx, &item, &id, claim, &registry(owner), || {
                Ok(same)
            })
        };
        save(&state, 1);
        assert_eq!(code(bind("w", false, true)), "handoff_head_changed");
        save(&state, start(own));
        assert_eq!(code(bind("w", false, true)), "handoff_worker_changed");
        for (tag, value) in [
            ("@mios-workspace-worker", "%99"),
            ("@mios-worker-launch-id", &id),
            ("@mios-mcp-owner", &id),
        ] {
            tmux(&server.0, &["set-option", "-pt", pane, tag, value]).unwrap();
        }
        assert_eq!(code(bind("w", false, false)), "handoff_registry_changed");
        assert_eq!(code(bind("", false, true)), "handoff_claim_unavailable");
        assert_eq!(bind("", true, true), Ok(None));
        assert!(!ledger.get(&id).unwrap().unwrap().has("current_task_id"));
        let bound = |duplicate| {
            obj! { "worker_id" => "w", "current_task_id" => "new", "duplicate" => duplicate, "dispatch_mode" => "legacy" }
        };
        assert_eq!(bind("w", false, true), Ok(Some(bound(false))));
        assert_eq!(bind("w", true, true), Ok(Some(bound(true))));
        let saved = ledger.get(&id).unwrap().unwrap();
        assert_eq!(saved.s("handoff_digest"), ledger::digest(&item));
        state.put("messages", Json::Null);
        save(&state, start(own));
        assert!(matches!(bind("w", false, true), Err(Fail::Other(_))));
    }
}
