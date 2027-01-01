// AI-hint: The native worker tools: their rows and the call that admits, reports, stops or adopts a worker.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
use super::{adopt, common::*, fleet, headctx, ledger, mail, names::*, recover, review, trust};
use crate::obj;
use mios_runtime::support::Json;
use std::{cell::Cell, path::Path};

const RUN_ID: (&str, &str) = ("run_id", "Run ID from fleet_workflow.");
const GENERATION: (&str, &str) = ("generation", "Witnessed head generation.");
const LEASE: (&str, &str) = ("head_token", "Private head lease.");

fn string(description: &str) -> Json {
    obj! { "type" => "string", "description" => description }
}
fn whole(least: i64) -> Json {
    obj! { "type" => "integer", "minimum" => least }
}
fn kind(name: &str) -> Json {
    obj! { "type" => name }
}
fn one_of(values: &[&str]) -> Json {
    obj! { "type" => "string", "enum" => values }
}
fn noted(mut schema: Json, description: &str) -> Json {
    schema.put("description", description);
    schema
}
fn object(properties: Json, required: &[&str]) -> Json {
    obj! { "type" => "object", "properties" => properties, "required" => required, "additionalProperties" => false }
}

/// Launch evidence as an MCP structured output, never task completion.
fn receipt_schema() -> Json {
    let mut fields = obj! {};
    for name in ledger::PUBLIC_FIELDS {
        fields.put(name, kind("string"));
    }
    object(
        fields.with(&obj! {
            "state" => noted(one_of(ledger::RECEIPT_STATES), "viewing: an adopted lane's read-only viewer tile is open."),
            "adopted" => noted(kind("boolean"), "External lane adopted as a read-only viewer tile."),
            "viewer" => kind("boolean"),
            "counted" => noted(kind("boolean"), "Counts toward worker capacity and the concurrent-worker target."),
            "lane_state" => noted(one_of(&["running", "finished"]), "Kernel evidence for the adopted lane PID; not task completion."),
            "lane_pid" => whole(1),
            "provider_auth" => string("Provider evidence, independent of pane admission and process start."),
            "relay_status" => noted(one_of(&["not_requested", "outcome_unknown", "queued", "received"]), "Mailbox delivery only; not task acceptance or completion."),
            "exit_code" => noted(kind("integer"), "Process exit, not task review."),
            "cli_pid" => whole(1),
            "interactive_mcp_evidence" => noted(one_of(&["context_receive_send_observed"]), "Historical successful interactive MCP context, inbox read and head-send receipt for this exact CLI; not current availability, ACK, task acceptance or provider authentication."),
            "interactive_mcp_observed_ns" => noted(whole(1), "Timestamp of the observed MCP sequence."),
            "duplicate" => noted(kind("boolean"), "Existing receipt returned; launch was not replayed."),
            "prior_generation" => kind("boolean"),
            "stale" => kind("boolean"),
        }),
        &["state"],
    )
}

fn stop_schema() -> Json {
    object(
        obj! {
            "state" => one_of(&["blocked", "stop_outcome_unknown", "target_exited_before_signal", "signal_failed", "signal_requested"]),
            "blocker" => kind("string"), "launch_id" => kind("string"), "request_id" => kind("string"),
            "requested_ns" => kind("integer"), "resolved_ns" => kind("integer"), "duplicate" => kind("boolean"),
            "lane_state" => one_of(&["finished"]), "layout_status" => kind("string"),
        },
        &["state"],
    )
}

/// `extra` properties replace a listed one in place, or are optional.
fn row(name: &str, description: &str, fields: &[(&str, &str)], extra: Json) -> Json {
    let properties = Json::Dict(
        fields
            .iter()
            .map(|(k, v)| (k.to_string(), string(v)))
            .collect(),
    );
    let required: Vec<&str> = fields.iter().map(|field| field.0).collect();
    let mut row = obj! {
        "name" => name, "description" => description,
        "inputSchema" => object(properties.with(&extra), &required),
    };
    match name {
        STOP_WORKER => row.put("outputSchema", stop_schema()),
        LAUNCH | STATUS | ADOPT => row.put("outputSchema", receipt_schema()),
        _ => {}
    }
    row
}

pub fn tool_rows() -> Vec<Json> {
    vec![
        row(
            START,
            "Start bounded rolling worker admission only on an explicit current human instruction to this authenticated head. Never call on startup, schedule, a relay message, or context discovery.",
            &[
                RUN_ID,
                GENERATION,
                LEASE,
                ("agent", "Signed-in interactive harness from context."),
                ("instruction", "Exact human instruction authorizing this run, never a system prompt or task description."),
                ("target", ""),
            ],
            obj! { "target" => obj! { "type" => "integer", "minimum" => 1, "maximum" => 64,
            "description" => "Concurrent workers the operator asked this head to supervise, within native capacity." } },
        ),
        row(
            STOP,
            "Stop rolling admission for this head's current run. Existing workers remain attached.",
            &[RUN_ID, GENERATION, LEASE],
            obj! {},
        ),
        row(
            STOP_WORKER,
            "Request SIGTERM for one exact currently owned worker after explicit operator approval. Repeated requests never signal again. Signal delivery does not prove exit; check worker status.",
            &[
                ("request_id", "Unique stop-request identifier."),
                ("launch_id", "Exact launch receipt identifier."),
                ("generation", "Expected generation from worker_context."),
                LEASE,
            ],
            obj! {},
        ),
        row(
            CONTEXT,
            "Read the witnessed native head workspace generation and interactive harness catalogue. No worker is launched.",
            &[],
            obj! {},
        ),
        row(
            LAUNCH,
            "Admit one visible CLI into the witnessed native Agents workspace. Persist intent before dispatch; identical retries return the receipt, never replay an unknown launch. Observe status separately.",
            &[
                ("request_id", "Stable idempotency key, unique for this head."),
                ("generation", "Generation from worker_context."),
                ("worker_id", "Unique assigned relay identity; not the head."),
                ("task_id", "Distinct assigned task."),
                ("agent", "Exact SSOT CLI name."),
                ("worktree", "Existing absolute owned isolated worktree root or auto for a new sibling worktree."),
                ("revision", "Expected full worktree HEAD object ID."),
                ("task", "Bounded task brief, without credentials."),
                ("head_token", "Existing private head relay lease, never persisted or echoed."),
            ],
            obj! {
                "execution" => noted(one_of(&["interactive", "headless"]),
                "Codex: omit or headless. interactive only on explicit operator request. headless streams a native goal in the visible worker pane."),
                "offline_fence" => obj! { "type" => "string", "pattern" => "^peer-[0-9a-f]{16}-members\\.json:[0-9a-f]{64}:[0-9a-f]{64}$" },
                "adopt_manifest" => string("Private reviewed recovery manifest under /var/lib/mios/workspace/adopt."),
                "adopt_manifest_sha256" => obj! { "type" => "string", "pattern" => "^[0-9a-f]{64}$" },
            },
        ),
        row(
            STATUS,
            "Read a durable launch receipt from this head. Admission, relay queueing and process exit are not task completion.",
            &[("launch_id", "Launch receipt ID.")],
            obj! {},
        ),
        row(
            SELF,
            "Read current_task_id for the head-approved assignment. task_id is immutable launch identity. No credentials.",
            &[],
            obj! {},
        ),
        row(
            ADOPT,
            "Head only. Show one running external lane as a read-only viewer tile. It is verified, never signalled, and \
             takes no worker capacity. A repeated lane_id returns its receipt. Once lane_state is finished, release it \
             with mios_tmux_worker_stop.",
            &[
                ("lane_id", "Lane identifier: letters, digits, '_', '.', '-'."),
                ("worktree", "Absolute owned Git worktree root that is the lane process's current directory."),
                ("pid", "Decimal PID of the running lane process, owned by this account."),
                ("log_path", "Absolute path of the lane transcript or log: an owned regular file."),
                ("harness", "Harness kind (catalogued CLI name)."),
                ("model", "Model label shown on the tile."),
                ("caption", "Short task caption shown on the tile."),
            ],
            obj! {},
        ),
    ]
}

/// Never fails: a refusal is {"state": "blocked", "blocker": CODE}.
pub fn call(name: &str, args: &Json) -> Json {
    let blocker = match answer(name, args) {
        Ok(data) => return data,
        Err(Fail::Blocked(code)) => code,
        // The diagnostics of a failed command stay out of the answer.
        Err(_) => "worker_context_unverified".into(),
    };
    obj! { "state" => "blocked", "blocker" => blocker }
}

fn witnessed() -> bool {
    verified_workspace().as_deref() == Some("workspace_head")
}

fn answer(name: &str, args: &Json) -> Res<Json> {
    if name == SELF {
        if args.truthy() {
            return blocked("invalid_worker_context_arguments");
        }
        return match headctx::find_worker()? {
            Some(held) => {
                review::observe(&held, SELF, &Json::Null);
                Ok(ledger::public(&held.1))
            }
            None => headctx::slot_worker()
                .ok_or_else(|| Fail::Blocked("worker_context_unavailable".into())),
        };
    }
    if name == ADOPT {
        if headctx::find_worker()?.is_some() {
            return blocked("not_workspace_head");
        }
        if !witnessed() {
            return blocked("verified_head_required");
        }
    }
    let ctx = headctx::head_context([LAUNCH, START, ADOPT].contains(&name))?;
    let mut args = args.clone();
    if [START, STOP, LAUNCH, STOP_WORKER].contains(&name) && witnessed() {
        let key = ["head_id", "generation", "socket", "head_pane"].map(|k| ctx.s(k).to_owned());
        let token = lock(&mail::HEAD_LEASES).get(&key.into()).cloned();
        let token = token.filter(|held| {
            !held.is_empty()
                && args
                    .get("head_token")
                    .is_none_or(|v| v.as_str() == Some(held))
        });
        let Some(token) = token else {
            return blocked("head_registration_required");
        };
        args.put("head_token", token);
    }
    match name {
        ADOPT => adopt::adopt(&ctx, &args),
        START | STOP => fleet::fleet_control(&ctx, name, &args),
        CONTEXT => context(&ctx, &args),
        STOP_WORKER => adopt::stop_worker(&ctx, &args),
        STATUS => {
            if args.rows().len() != 1 || !args.has("launch_id") {
                return blocked("invalid_status_arguments");
            }
            let store = headctx::ledger(None)?;
            match store.get(args.s("launch_id"))? {
                Some(row) => status(&ctx, &store, &row),
                None => blocked("receipt_not_in_workspace"),
            }
        }
        LAUNCH => launch(&ctx, &args),
        _ => blocked("unknown_worker_tool"),
    }
}

/// What is known of ROW, also when an earlier generation of this head launched it.
fn status(ctx: &Json, store: &ledger::Ledger, row: &Json) -> Res<Json> {
    let current = headctx::matches_head(row, ctx);
    if !current && !headctx::same_lineage(row, ctx) {
        return blocked("receipt_not_in_workspace");
    }
    let seen = match row.is_true("adopted") {
        true => adopt::adopted_status(store, row)?,
        false => ledger::public(row),
    };
    if current {
        return Ok(seen);
    }
    let stale = !Path::new(row.s("worktree")).is_dir()
        || ["exited", "blocked", "outcome_unknown"].contains(&row.s("state"))
        || ledger::reclaimable(row, ctx);
    Ok(seen.with(&obj! { "prior_generation" => true, "stale" => stale }))
}

/// The CLI rows. A table without them is broken configuration, not an empty catalogue.
fn tools(cli: &Json) -> Res<&[Json]> {
    match cli.get("tools") {
        Some(Json::List(rows)) => Ok(rows),
        _ => fail("[agent_cli].tools is not a list"),
    }
}

fn context(ctx: &Json, args: &Json) -> Res<Json> {
    if args.truthy() {
        return blocked("invalid_context_arguments");
    }
    let templates = ledger::worker_prompt_templates(&*headctx::settings()?)?;
    let mut eligible = Vec::new();
    for row in tools(&agent_cli_config()?)? {
        let usable =
            ledger::interactive_args(row, &templates).and_then(|_| headctx::native_executable(row));
        match usable {
            Ok(_) => eligible.push(row.s("name").to_owned()),
            Err(Fail::Blocked(_)) => {}
            Err(error) => return Err(error),
        }
    }
    eligible.sort();
    let revision = match ctx.s("head_worktree") {
        "" => None,
        path => match ledger::worktree_identity(path) {
            Ok((revision, _)) => Some(revision),
            Err(Fail::Blocked(_)) => None,
            Err(error) => return Err(error),
        },
    };
    let mut result = obj! {
        "generation" => ctx.get("generation"), "head_id" => ctx.get("head_id"), "visible" => ctx.get("visible"),
        "eligible_harnesses" => eligible, "head_worktree" => ctx.get("head_worktree"),
        "head_revision" => revision, "auto_worktree" => true,
    };
    if !ctx.s("worktree_blocker").is_empty() {
        result.put("worktree_blocker", ctx.s("worktree_blocker"));
    }
    // This pane is already proven to be the head's, so an unwitnessed session lacks its head-only tools.
    result.put("witnessed", witnessed());
    if !witnessed() {
        result.put("missing_tools", HEAD_ONLY_TOOLS);
        result.put(
            "hint",
            "This MCP session did not witness the head at startup, so mios_agent_next and \
             mios_agent_plan are absent and the relay lease is not held for you; restart \
             the head from its owned Git worktree root.",
        );
    }
    if let Some(workflow) = fleet::fleet_workflow(ctx, None)? {
        result.put("fleet_workflow", workflow);
    }
    Ok(result)
}

fn launch(ctx: &Json, args: &Json) -> Res<Json> {
    ledger::validate_shape(args)?;
    // The pane witness is not a relay identity: the head's lease must hold too.
    fleet::fleet_lease(ctx, args.s("head_token"))?;
    let store = headctx::ledger(None)?;
    if let Some(prior) = store.retry(ctx.s("head_id"), args)? {
        if !headctx::matches_head(&prior, ctx) {
            return blocked("receipt_not_in_workspace");
        }
        return Ok(ledger::public(&prior).with(&obj! { "duplicate" => true }));
    }
    if !ctx.get("visible").is_some_and(Json::truthy) {
        return blocked("workspace_not_visible");
    }
    let cfg = headctx::settings()?;
    let recovers = args.s("task").starts_with(ledger::RECOVER);
    let cli = agent_cli_config()?;
    let catalog = tools(&cli)?;
    let templates = ledger::worker_prompt_templates(&cfg)?;
    let fleet = match recovers {
        true => None,
        false => fleet::fleet_workflow(ctx, Some(args))?,
    };
    let home = account_home().to_string_lossy().into_owned();
    // ASKED is ARGS with its worktree made: check it, reserve its receipt and open its tile.
    let admit = |asked: &Json, recovery: Option<(&recover::Adoption, ledger::Recovery)>| {
        let bound = |table: &str, key: &str| {
            let value = need(&cfg, table)?.int(key);
            value.ok_or_else(|| Fail::Other(format!("[{table}].{key} is not an integer")))
        };
        let mut payload = ledger::validate_request(
            asked,
            ctx,
            catalog,
            &templates,
            bound("mcp.agents", "max_message_bytes")?,
            &home,
            &headctx::provider_preflight,
        )?;
        if let Some((adoption, _)) = &recovery {
            recover::apply(adoption, payload.s("worktree"))?;
            payload.put("recovered_worktree", true);
            payload.put("adopt_old_task_id", adoption.s("old_task_id"));
        }
        let tool = catalog.iter().find(|r| r.s("name") == payload.s("agent"));
        headctx::native_executable(tool.ok_or("harness left the catalogue")?)?;
        // A retry repeats the caller's own words, so "auto" is fingerprinted, not the worktree made for it.
        let mut words = args.clone();
        words.take("head_token");
        payload.put("request_fingerprint", ledger::digest(&words));
        if fleet.is_some() {
            fleet::fleet_workflow(ctx, Some(args))?;
        }
        let split = |row: &Json| {
            let slots = bound("mcp.tmux", "max_slots")?;
            let slots = adopt::worker_slot_budget(&store, ctx, slots)?;
            adopt::split_tile(ctx, &store, row, slots)
        };
        ledger::admit(
            &store,
            &payload,
            &|row| match &fleet {
                None => split(row),
                Some(plan) => {
                    let splitting = Cell::new(false);
                    let result = claim_and_split(ctx, plan, row, &|| {
                        splitting.set(true);
                        split(row)
                    });
                    match result {
                        // A tile may exist once splitting began, and a silent command may have acted: outcome unknown.
                        Err(Fail::Other(_)) if !splitting.get() => claim_failed(),
                        Err(Fail::Blocked(_)) => claim_failed(),
                        result => result,
                    }
                }
            },
            recovery.map(|held| held.1),
        )
    };
    let mut asked = args.clone();
    let roots = recover::Roots::installed();
    let recovery = match recovers {
        true => Some(recovery(ctx, &store, args, &cfg, &roots)?),
        false => None,
    };
    if recovers {
        asked.put("execution", "headless");
    }
    if args.s("worktree") == "auto" {
        let made = trust::ensure_worker_worktree(
            ctx.s("head_worktree"),
            args.s("worker_id"),
            args.s("revision"),
            &cfg,
            &home,
        )?;
        asked.put("worktree", made);
    }
    let Some((adoption, old)) = recovery else {
        return admit(&asked, None);
    };
    let head = ctx.s("head_worktree");
    let remove = |path: &str| recover::remove_worktree(head, path, args.s("revision"));
    let guard = |data: &Json, held: &[(Json, bool)]| {
        let held = !held.is_empty();
        fleet::fleet_try_locked(|| {
            recover::predecessor(&roots, &cfg, (ctx, &store), data, held, &adoption)
        })
    };
    let done = admit(&asked, Some((&adoption, &guard)));
    let Ok(shown) = &done else {
        // Without a receipt nobody else will ever take this worktree away.
        if matches!(store.retry(ctx.s("head_id"), args), Ok(None))
            && remove(asked.s("worktree")).is_err()
        {
            return blocked("adopt_rollback_unverified");
        }
        return done;
    };
    let id = shown.s("launch_id");
    if shown.s("state") == "blocked" && store.rollback_adoption(id, &old, remove).is_err() {
        return Ok(obj! {
            "state" => "outcome_unknown", "blocker" => "adopt_rollback_unverified", "launch_id" => id,
        });
    }
    done
}

/// The checked manifest of a launch that takes over a dead worker's files, and the launch ID of that worker.
fn recovery(
    ctx: &Json,
    store: &ledger::Ledger,
    args: &Json,
    cfg: &Json,
    roots: &recover::Roots,
) -> Res<(recover::Adoption, String)> {
    let sum = args.s("adopt_manifest_sha256");
    let adoption = recover::load_manifest(&roots.adopt, args.s("adopt_manifest"), sum)?;
    let (head, _) = ledger::worktree_identity(ctx.s("head_worktree"))?;
    let bound = [
        ("worker_id", "new_worker_id"),
        ("task_id", "new_task_id"),
        ("revision", "base_revision"),
    ];
    let holds = is_hex(args.s("request_id"))
        && mail::bound_head()?.is_some()
        && bound
            .iter()
            .all(|(asked, held)| args.s(asked) == adoption.s(held))
        && args.s("worker_id") != adoption.s("old_worker_id")
        && args.s("generation") == ctx.s("generation")
        && args.s("revision") == head
        && (args.s("worktree"), args.s("agent")) == ("auto", "codex")
        && ["", "headless"].contains(&args.s("execution"));
    if !holds {
        return blocked("adopt_manifest_binding_changed");
    }
    let data = args.clone().with(&obj! {
        "head_id" => ctx.get("head_id"), "profile" => ctx.get("profile"),
    });
    let check = || recover::predecessor(roots, cfg, (ctx, store), &data, false, &adoption);
    let (old, _) = store.locked(|| fleet::fleet_try_locked(check))?;
    Ok((adoption, old))
}

fn claim_failed() -> Res<Json> {
    Ok(obj! { "managed" => false, "blocker" => "fleet_claim_failed" })
}

/// Whether the listing shows the claim. A row without an ID makes the rows after it untrusted.
fn claimed(listed: &Json, task: &str, worker: &str) -> bool {
    matches!(listed, Json::List(rows) if rows
        .iter()
        .map_while(|row| Some((row.get("id")?.as_str(), row)))
        .any(|(id, row)| id == Some(task) && row.s("owner") == worker))
}

/// Claim the task, read the claim back, and open the tile while the run is still authorized.
fn claim_and_split(
    ctx: &Json,
    plan: &Json,
    row: &Json,
    split: &dyn Fn() -> Res<Json>,
) -> Res<Json> {
    let id = plan.s("run_id");
    let (task, worker) = (row.s("task_id"), row.s("worker_id"));
    let authorized = || {
        let checksum = fleet::fleet_load_run(id)?.1;
        let run = fleet::fleet_authorized(ctx, &checksum, Some(row.s("agent")), id)?;
        let current = fleet::fleet_revision(ctx, run.s("baseline"))? == row.s("revision");
        Ok::<_, Fail>((run, current))
    };
    let root = fleet::fleet_registry(ctx)?;
    fleet::fleet_locked(|| {
        if !authorized()?.1 {
            return blocked("fleet_revision_changed");
        }
        fleet::fleet_task(&root, &fleet::claim_args(task, worker))
    })?;
    let listed = fleet::fleet_task(&root, &["next", "--json", "--limit", "5000"])?;
    if !claimed(&strict_json(&listed)?, task, worker) {
        return claim_failed();
    }
    fleet::fleet_locked(|| {
        let (run, current) = authorized()?;
        if run.s("node") != plan.s("node") || !current {
            return claim_failed();
        }
        split()
    })
}

#[cfg(test)]
mod tests {
    use super::super::dispatch;
    use super::*;

    #[test]
    fn rows_match_python_and_broken_tables_are_refused() {
        let rows = tool_rows();
        let names: Vec<_> = rows.iter().map(|row| row.s("name")).collect();
        assert!(names.len() == TOOL_NAMES.len() && names.iter().all(|n| TOOL_NAMES.contains(n)));
        // sha256 of json.dumps(tool_rows(), separators=(",", ":")) from the Python launcher
        // with the adopt description as it is here: Python's was over the limit checked below.
        let text = Json::List(rows.clone()).compact(false, true);
        assert_eq!(text.len(), 13324, "{text}");
        assert_eq!(
            <sha2::Sha256 as sha2::Digest>::digest(&text)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "3cf5f03ba8ecc2a9bbbb8b4c2ca6099857a6d388dabf1d7661f8982464657f59"
        );
        // A session that is no head never lists the adopt row, so src/mios-rs/mios-tests/src/mcp_and_agents/catalogue/tools.rs misses it.
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let vendor: toml::Table = std::fs::read_to_string(vendor).unwrap().parse().unwrap();
        let limit = vendor["mcp"]["catalog"]["desc_max_chars"]
            .as_integer()
            .unwrap();
        let mut hinted = rows;
        super::super::relay::annotate_static(&mut hinted);
        for row in &hinted {
            let (name, said) = (row.s("name"), row.s("description"));
            let size = said.chars().count() as i64;
            assert!(!said.trim().is_empty() && size <= limit, "{name}: {size}");
            let hints = row.get("annotations").unwrap_or_else(|| panic!("{name}"));
            assert!(hints.has("readOnlyHint"), "{name}");
            let spec = [
                "title",
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ];
            assert!(
                hints.rows().iter().all(|(key, _)| spec.contains(&&**key)),
                "{name}"
            );
            for (field, schema) in row.at("inputSchema.properties").unwrap().rows() {
                if let Some(said) = schema.get("description").and_then(Json::as_str) {
                    let empty = said.trim().is_empty() || said == format!("value for {field}");
                    assert!(!empty, "{name}.{field}");
                }
            }
        }

        assert_eq!(tools(&obj! { "tools" => [1, 2] }).map(<[_]>::len), Ok(2));
        for table in [obj! {}, obj! { "tools" => "codex" }] {
            assert!(matches!(tools(&table), Err(Fail::Other(_))));
        }
        let mine = obj! { "id" => "t1", "owner" => "w1" };
        let row = |change: Json| mine.clone().with(&change);
        assert!(claimed(
            &crate::arr![obj! { "id" => "t0" }, mine, 5],
            "t1",
            "w1"
        ));
        for listed in [
            crate::arr![],
            obj! {},
            crate::arr![row(obj! { "owner" => "w2" })],
            crate::arr![row(obj! { "id" => "t2" })],
            crate::arr![obj! { "owner" => "w1" }, mine],
            crate::arr![5, mine],
        ] {
            assert!(!claimed(&listed, "t1", "w1"), "{listed:?}");
        }
    }

    const LEASED: &str = "0123456789abcdef0123456789abcdef";

    /// The calls of one head session: (witnessed and leased, tool, arguments, what the relay does).
    fn steps(revision: &str) -> Vec<(bool, &'static str, Json, &'static str)> {
        let ask = obj! {
            "request_id" => "r1", "generation" => "g1", "worker_id" => "w1", "task_id" => "t1",
            "agent" => "codex", "worktree" => "auto", "revision" => revision, "task" => "Say hello",
        };
        let other = |n: &str| {
            let ids = obj! { "request_id" => format!("r{n}"), "worker_id" => format!("w{n}") };
            ask.clone().with(&ids)
        };
        vec![
            (false, SELF, obj! {}, ""),
            (false, SELF, obj! { "x" => 1 }, ""),
            (false, ADOPT, obj! {}, ""),
            (false, CONTEXT, obj! {}, ""),
            (false, LAUNCH, ask.clone(), ""),
            (true, CONTEXT, obj! { "x" => 1 }, ""),
            (true, CONTEXT, obj! {}, ""),
            (true, ADOPT, obj! {}, ""),
            (true, "mios_nothing", obj! {}, ""),
            (
                true,
                LAUNCH,
                ask.clone().with(&obj! { "head_token" => "wrong" }),
                "",
            ),
            (true, LAUNCH, ask.clone(), ""),
            (true, LAUNCH, ask.clone(), ""),
            (
                true,
                LAUNCH,
                ask.clone().with(&obj! { "task" => "Changed" }),
                "",
            ),
            (true, LAUNCH, other("2"), "hide"),
            (true, LAUNCH, other("3"), "break"),
            (
                true,
                LAUNCH,
                other("4").with(&obj! { "agent" => "nobody" }),
                "",
            ),
            (true, LAUNCH, other("5"), "expire"),
            (true, STATUS, obj! {}, ""),
            (true, STATUS, obj! { "launch_id" => "x" }, ""),
            (true, STATUS, obj! { "launch_id" => "0".repeat(64) }, ""),
            (true, STATUS, obj! { "launch_id" => "R3" }, ""),
            (true, STOP_WORKER, obj! {}, ""),
            (true, STATUS, obj! { "launch_id" => "R3" }, "moved"),
            (true, LAUNCH, other("3"), "moved"),
        ]
    }

    /// Runs inside the pane that `a_head_session_answers_as_the_python_did` opens.
    #[test]
    #[ignore = "needs the pane the next test makes"]
    fn drive() {
        let dir = std::path::PathBuf::from(env("WORKER_FIXTURE").unwrap());
        let revision = std::fs::read_to_string(dir.join("revision")).unwrap();
        let mut answers: Vec<Json> = Vec::new();
        for (leased, name, mut args, relay) in steps(&revision) {
            set_verified_workspace(leased.then(|| "workspace_head".into()));
            if leased {
                let head = answers[3].s("head_id").to_owned();
                let key = (
                    head,
                    "g1".into(),
                    dir.join("mux").to_string_lossy().into_owned(),
                    "%0".into(),
                );
                lock(&mail::HEAD_LEASES).insert(key, LEASED.into());
            }
            if args.s("launch_id") == "R3" {
                args = obj! { "launch_id" => answers[14].s("launch_id") };
            }
            if relay == "moved" {
                // The receipt now names another head's pane.
                let id = answers[14].s("launch_id");
                let path = dir.join(format!("state/worker-launches/{id}.json"));
                let row = std::fs::read_to_string(&path).unwrap();
                std::fs::write(
                    path,
                    row.replace(r#""head_pane":"%0""#, r#""head_pane":"%9""#),
                )
                .unwrap();
            }
            std::fs::write(dir.join("mode"), relay).unwrap();
            answers.push(call(name, &args));
        }
        // A prepared run waits for its own confirmation, which works once and tries every job in order.
        std::fs::write(dir.join("mode"), "").unwrap();
        let job = |n: &str| {
            obj! { "worker" => format!("w{n}"), "task" => format!("t{n}"), "id" => format!("m{n}"),
            "objective" => "Go", "action" => "answer" }
        };
        let plan = obj! { "prepare" => crate::arr![job("0"), job("1")] };
        let plan = dispatch::dispatch_run(&plan).unwrap();
        assert!(!plan.has("receipts"));
        assert_eq!(plan.list("jobs"), [job("0"), job("1")]);
        assert_eq!(plan.s("revision"), revision);
        for (confirm, want) in [
            ("wrong", None),
            (plan.s("confirm"), Some(["m0", "m1"])),
            (plan.s("confirm"), None),
        ] {
            let done = dispatch::dispatch_run(&obj! { "confirm" => confirm });
            let Some(ids) = want else {
                assert_eq!(done, blocked("stale_confirmation"), "{confirm}");
                continue;
            };
            // No checkout is configured here, so each job is refused by itself.
            let refused = ids.map(|id| crate::arr![id, "fleet_registry_mismatch"]);
            assert_eq!(done, Ok(obj! { "receipts" => refused.to_vec() }));
        }
        // A launch of an earlier generation of this head is shown, never signalled; a stranger's is neither.
        let id = answers[10].s("launch_id");
        let store = headctx::ledger(None).unwrap();
        let held = store.get(id).unwrap().unwrap();
        for (change, prior, stop) in [
            (
                obj! { "generation" => "g0" },
                Ok(true),
                "target_exited_before_signal",
            ),
            // Its caller may still be at work.
            (
                obj! { "generation" => "g0", "state" => "dispatching" },
                Ok(false),
                "worker_stop_identity_unverified",
            ),
            (
                obj! { "generation" => "g0", "state" => "dispatching", "worktree" => "/gone" },
                Ok(true),
                "worker_stop_identity_unverified",
            ),
            (
                obj! { "generation" => "g0", "adopted" => true, "lane_state" => "finished" },
                Ok(true),
                "receipt_changed",
            ),
            (
                obj! { "generation" => "g0", "stop" => obj! { "request_id" => "s", "state" => "signal_requested" } },
                Ok(true),
                "signal_requested",
            ),
            (
                obj! { "generation" => "g0", "head_id" => "other" },
                Err(()),
                "receipt_not_in_workspace",
            ),
            (
                obj! { "generation" => "g0", "socket" => "/other" },
                Err(()),
                "receipt_not_in_workspace",
            ),
        ] {
            let base = held.s("head_id").strip_suffix("g1").unwrap();
            let old = held
                .clone()
                .with(&obj! { "head_id" => format!("{base}g0") });
            store.write(&old.with(&change)).unwrap();
            let seen = call(STATUS, &obj! { "launch_id" => id });
            match prior {
                Ok(stale) => {
                    assert!(seen.is_true("prior_generation"), "{change:?} {seen:?}");
                    assert_eq!(seen.get("stale"), Some(&Json::Bool(stale)), "{change:?}");
                }
                Err(()) => assert_eq!(seen.s("blocker"), "receipt_not_in_workspace", "{change:?}"),
            }
            if !change.is_true("adopted") {
                let ask = obj! { "request_id" => "s", "launch_id" => id, "generation" => "g1" };
                let done = call(STOP_WORKER, &ask);
                let said = if done.s("blocker").is_empty() {
                    done.s("state")
                } else {
                    done.s("blocker")
                };
                assert_eq!(said, stop, "{change:?}");
            }
        }
        store.write(&held).unwrap();
        // A recovery reads the operator's manifest before it makes anything.
        let sum = "a".repeat(64);
        let recover = obj! {
            "request_id" => &*sum, "generation" => "g1", "worker_id" => "w9", "task_id" => "t9", "agent" => "codex",
            "worktree" => "auto", "revision" => held.s("revision"), "task" => "recover-local:r",
            "adopt_manifest" => "/etc/passwd", "adopt_manifest_sha256" => &*sum,
            "offline_fence" => format!("peer-0123456789abcdef-members.json:{sum}:{sum}"),
        };
        let refused = call(LAUNCH, &recover);
        assert_eq!(refused.s("blocker"), "adopt_manifest_path_invalid");
        dispatch::tests::an_approved_task_is_bound_and_sent_once(&dir);
        set_verified_workspace(None);
        let ctx = headctx::head_context(false).unwrap();
        let blocker = "worktree_root_required";
        let loose = obj! { "head_worktree" => Json::Null, "worktree_blocker" => blocker };
        answers.push(context(&ctx.with(&loose), &obj! {}).unwrap());
        let untag = "set-option -p -t %0 @mios-agent-role other";
        let mux = dir.join("mux");
        tmux(
            &mux.to_string_lossy(),
            &untag.split(' ').collect::<Vec<_>>(),
        )
        .unwrap();
        answers.push(call(CONTEXT, &obj! {}));
        std::fs::write(
            dir.join("answers.part"),
            Json::List(answers).dumps(false, true),
        )
        .unwrap();
        std::fs::rename(dir.join("answers.part"), dir.join("answers")).unwrap();
    }

    #[test]
    fn a_head_session_answers_as_the_python_did() {
        if which("tmux").is_none() || which("git").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("mios-worker-{}", token_hex(6).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        let here = dir.to_string_lossy().into_owned();
        let script = r#"set -e; chmod 700 .; mkdir bin head state cli cli/npm cli/npm/bin
git init -q -b main head
GIT_AUTHOR_DATE='@0 +0000' GIT_COMMITTER_DATE='@0 +0000' git -C head -c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m init
git -C head rev-parse HEAD | tr -d '\n' > revision
cat > bin/relay <<'S'
#!/bin/sh
cd "$WORKER_FIXTURE"; ask=$(cat); mode=$(cat mode)
case "$1$ask" in
  *'"message":'*) printf '%s\n' "$ask" >> sent; result='{"status":"queued"}' ;;
  --state*) [ "$mode" != expire ] || { echo '{"ok":false,"error":"expired"}'; exit 1; }
    id=$(printf %s "$ask" | sed 's/.*"agent_id": *"\([^"]*\)".*/\1/'); result="{\"agent_id\":\"$id\",\"messages\":[]}" ;;
  *launch-context*) result='{"managed":true,"head":"%0","window":"@0","generation":"g1","visible":true}' ;;
  *launch-worker*) [ "$mode" != break ] || { echo '{"ok":false,"error":"broken"}'; exit 1; }
    result='{"managed":true,"pane":"%5"}' ;;
  *) result='{"managed":true}'; [ "$mode" != hide ] || result='{"managed":false}' ;;
esac
printf '{"ok":true,"result":%s}\n' "$result"
S
printf '#!/bin/sh\necho "me:x:0:0::%s:/bin/sh"\n' "$PWD" > bin/getent
printf '#!/bin/sh\n' > cli/npm/bin/codex; chmod 755 bin/* cli/npm/bin/codex
cat > mios.toml <<S
[mcp.agents]
binary = "$PWD/bin/relay"
[agent_cli]
linux_prefix = "$PWD/cli"
[mcp.tmux.workspace.worktrees]
root = "$PWD/trees"
S
tmux -f /dev/null -S "$PWD/mux" new-session -d -x 80 -y 24 -c "$PWD/head" "$RUN; sleep 60"
tmux -S "$PWD/mux" set-option -p -t %0 @mios-workspace-head %0 \; set-option -p -t %0 @mios-agent-role head \; wait-for -S tagged
"#;
        let exe = std::env::current_exe().unwrap();
        let run = format!(
            "tmux -S {here}/mux wait-for tagged; {} --ignored --exact front::worker::tests::drive >{here}/log 2>&1",
            exe.display()
        );
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", script]).current_dir(&dir).env_clear();
        let path = format!("{here}/bin:{}", std::env::var("PATH").unwrap());
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        for (key, value) in [
            ("RUN", run.as_str()),
            ("PATH", &path),
            ("HOME", &here),
            ("WORKER_FIXTURE", &here),
            ("XDG_CONFIG_HOME", &here),
            ("XDG_STATE_HOME", &here),
            ("MIOS_AGENT_RELAY_STATE", &format!("{here}/state")),
            ("MIOS_VENDOR_TOML", vendor),
            ("MIOS_HOST_TOML", ""),
            ("MIOS_USER_TOML", &format!("{here}/mios.toml")),
        ] {
            cmd.env(key, value);
        }
        let made = capture(cmd, None, std::time::Duration::from_secs(20)).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(90);
        while made.code == 0 && !dir.join("answers").exists() && std::time::Instant::now() < end {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        let answers = std::fs::read_to_string(dir.join("answers"));
        let log = std::fs::read_to_string(dir.join("log")).unwrap_or_default();
        let mut kept = String::new();
        for entry in std::fs::read_dir(dir.join("state/worker-launches"))
            .into_iter()
            .flatten()
        {
            kept += &std::fs::read_to_string(entry.unwrap().path()).unwrap_or_default();
        }
        let _ = tmux(&format!("{here}/mux"), &["kill-server"]);
        std::fs::remove_dir_all(&dir).unwrap();
        let answers = answers.unwrap_or_else(|_| panic!("{}{log}", text(&made.stderr)));
        assert!(!kept.is_empty() && !kept.contains(LEASED));
        let Ok(Json::List(answers)) = strict_json(&answers) else {
            panic!("{log}");
        };
        // The Python launcher's own answers to these calls on this fixture.
        let brief = |a: &Json| match (a.s("state"), a.s("blocker")) {
            ("blocked", code) if !a.has("launch_id") => code.to_owned(),
            (state, code) => format!("{state} {code} {}", a.is_true("duplicate")),
        };
        assert_eq!(
            answers.iter().map(brief).collect::<Vec<_>>(),
            [
                "worker_context_unavailable",
                "invalid_worker_context_arguments",
                "verified_head_required",
                "  false",
                "invalid_launch_arguments",
                "invalid_context_arguments",
                "  false",
                "invalid_adopt_arguments",
                "unknown_worker_tool",
                "head_registration_required",
                "admitted  false",
                "admitted  true",
                "request_id_conflict",
                "blocked workspace_not_visible false",
                "outcome_unknown post_dispatch_outcome_unknown false",
                "harness_not_catalogued",
                "head_relay_auth_required",
                "invalid_status_arguments",
                "invalid_launch_id",
                "receipt_not_in_workspace",
                "outcome_unknown post_dispatch_outcome_unknown false",
                "invalid_worker_stop_arguments",
                // Another pane, but the same head's work.
                "outcome_unknown post_dispatch_outcome_unknown false",
                "receipt_not_in_workspace",
                "  false",
                "not_workspace_head",
            ]
        );
        assert_eq!(
            answers[6].rows()[3..]
                .iter()
                .map(|row| row.1.dumps(false, true))
                .collect::<Vec<_>>(),
            [
                r#"["codex"]"#.to_owned(),
                format!("\"{here}/head\""),
                r#""b48aabd96c3cda99d45c42de387a381d0a92991e""#.into(),
                "true".into(),
                "true".into(),
            ]
        );
        // Outside a head's pane there is a refusal and no advice.
        assert_eq!(
            answers[answers.len() - 1],
            obj! { "state" => "blocked", "blocker" => "not_workspace_head" }
        );
        let loose = &answers[answers.len() - 2];
        let shown = "generation head_id visible eligible_harnesses head_worktree head_revision auto_worktree witnessed";
        let shown: Vec<_> = shown.split(' ').collect();
        let fields = answers[6].rows().iter();
        assert_eq!(fields.map(|row| &*row.0).collect::<Vec<_>>(), shown);
        assert_eq!(loose.s("worktree_blocker"), "worktree_root_required");
        for bare in [&answers[3], loose] {
            for key in &shown {
                assert!(bare.has(key), "{key}");
            }
            assert_eq!(bare.get("witnessed"), Some(&Json::Bool(false)));
            assert_eq!(bare.get("missing_tools"), Some(&HEAD_ONLY_TOOLS.to_json()));
            let hint = bare.s("hint");
            assert!(!hint.contains('\n') && HEAD_ONLY_TOOLS.iter().all(|tool| hint.contains(tool)));
        }
    }
}
