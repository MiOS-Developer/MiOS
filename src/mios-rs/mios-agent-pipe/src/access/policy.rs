// AI-hint: Who may run which tool: permission tiers, per-agent and per-person rules, quotas, and the approval and arbiter gates.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/policy.py, src/mios-rs/mios-agent-pipe/src/access/hitlflow.rs, usr/libexec/mios/mios-policy-arbiter
use crate::{
    access::{
        hitl::{self, Gates, Verdict},
        hitlflow::pending_hash,
        pdp::{self, Check, Decision},
        quota::{Budget, QuotaTracker},
    },
    app::{App, Part},
    context::grounding::get_client_env,
    ctx,
    dbwrite::{db_create, db_fire, db_fire_post, Create},
    http,
    kernel::config::toml_section,
    memory, py,
    routing::{
        agentreg::AgentRegistry,
        verbcatalog::{RecipeCatalog, VerbCatalog},
    },
};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
    time::Duration,
};

/// `_dispatch_agent_var`: the agent whose tool calls run in this context; unset or "" when there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct DispatchAgent(pub String);

/// `_hitl_approved_var`: the `pending_hash` of the one action a person approved for this turn.
#[derive(Clone, Debug, PartialEq)]
pub struct HitlApproved(pub String);

/// The gate settings this module reads from mios.toml `[ai]` and `[ports]`.
pub struct Policy {
    /// `_PERMISSION_TIERS`, safest first.
    pub permission_tiers: Vec<String>,
    /// `[ai].hitl_mode`; not the `[hitl]` mode in `Settings`.
    pub hitl_mode: String,
    pub hitl_threshold: String,
    /// Never empty: falls back to the loopback arbiter port.
    pub hitl_arbiter_url: String,
    pub arbiter_fail_closed: bool,
    pub pdp_audit_allow: bool,
}

impl Part for Policy {
    fn build(app: &App) -> Self {
        let ai = toml_section(app, "ai");
        let text = |key: &str| py::str_or_empty(&ai[key]).trim().to_string();
        let word = |key: &str, default: &str| {
            let set = py::str_or_empty(&ai[key]);
            let set = if set.is_empty() { default } else { &set };
            set.trim().to_lowercase()
        };
        let mut permission_tiers: Vec<String> = ai["permission_tiers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tier| py::str(tier).trim().to_lowercase())
            .filter(|tier| !tier.is_empty())
            .collect();
        if permission_tiers.is_empty() {
            permission_tiers = ["read", "write", "interactive"].map(String::from).to_vec();
        }
        let mut hitl_arbiter_url = text("hitl_arbiter_url");
        if hitl_arbiter_url.is_empty() {
            let port = py::int(&toml_section(app, "ports")["arbiter"])
                .filter(|port| *port != 0)
                .unwrap_or(8760);
            hitl_arbiter_url = format!("http://127.0.0.1:{port}");
        }
        Policy {
            permission_tiers,
            hitl_mode: word("hitl_mode", "off"),
            hitl_threshold: word("hitl_threshold", "interactive"),
            hitl_arbiter_url,
            // Only an explicit "open" lets a dead arbiter permit.
            arbiter_fail_closed: word("hitl_arbiter_fail", "closed") != "open",
            pdp_audit_allow: matches!(
                word("pdp_audit_allow", "").as_str(),
                "1" | "true" | "yes" | "on"
            ),
        }
    }
}

/// Whether the arbiter gave no verdict last time, so that a change is logged once.
#[derive(Default)]
struct ArbiterDown(AtomicBool);

impl Part for ArbiterDown {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

fn verb_permission(app: &App, tool: &str) -> String {
    let catalog = app.part::<VerbCatalog>();
    let set = catalog
        .verbs
        .get(tool)
        .and_then(|row| row.get("permission"));
    set.map_or_else(|| "read".into(), |tier| py::str(tier).to_lowercase())
}

/// The tier of this call (a recipe has its own) and whether it reaches the approval threshold.
fn call_tier(app: &App, tool: &str, args: Option<&Value>) -> (String, bool) {
    let mut tier = verb_permission(app, tool);
    if tool == "os_recipe" {
        let name = args.map_or_else(String::new, |args| py::str_or_empty(&args["name"]));
        let name = name.trim().replace('_', "-");
        let catalog = app.part::<RecipeCatalog>();
        if let Some(set) = catalog
            .recipes
            .get(&name)
            .and_then(|row| row.get("permission"))
        {
            tier = py::str(set).to_lowercase();
        }
    }
    let policy = app.part::<Policy>();
    let rank = |tier: &str| pdp::permission_rank(tier, &policy.permission_tiers);
    let in_scope = rank(&tier) >= rank(&policy.hitl_threshold);
    (tier, in_scope)
}

fn tier_verdict(policy: &Policy, in_tier_scope: bool) -> Verdict {
    hitl::decide(Gates {
        in_tier_scope,
        ai_mode: &policy.hitl_mode,
        ..Gates::default()
    })
}

/// Would the approval gate hold this call? Records no refusal and no proposal.
pub fn needs_approval(app: &Arc<App>, tool: &str, args: Option<&Value>) -> bool {
    let (_, in_scope) = call_tier(app, tool, args);
    tier_verdict(&app.part::<Policy>(), in_scope) == Verdict::Block
}

/// The refusal text when `[ai].hitl_mode` holds this call for approval.
pub fn hitl_block_reason(app: &Arc<App>, tool: &str, args: Option<&Value>) -> Option<String> {
    let policy = app.part::<Policy>();
    if !["audit", "block"].contains(&policy.hitl_mode.as_str()) {
        return None;
    }
    if let Some(HitlApproved(approved)) =
        ctx::get().filter(|held: &HitlApproved| !held.0.is_empty())
    {
        if approved == pending_hash(tool, args.unwrap_or(&Value::Null)) {
            return None;
        }
    }
    let (tier, in_scope) = call_tier(app, tool, args);
    match tier_verdict(&policy, in_scope) {
        Verdict::Proceed => None,
        Verdict::Observe => {
            crate::info!(
                "HITL audit: {tool} (tier={tier} >= {}) WOULD require approval -- proceeding (audit mode)",
                policy.hitl_threshold
            );
            None
        }
        Verdict::Block => {
            crate::info!("HITL block: refused {tool} (tier={tier}) pending human approval");
            Some(format!(
                "'{tool}' is a {tier}-tier action and HITL block-mode is ON: it needs explicit \
                 human approval before running, so it was NOT executed. Approve it, or set \
                 [ai].hitl_mode to audit/off, to proceed."
            ))
        }
    }
}

fn record_event(app: &Arc<App>, kind: &str, severity: &str, summary: &str, payload: Value) {
    let event = json!({
        "source": "agent-pipe", "kind": kind, "severity": severity,
        "summary": summary, "payload": payload,
    });
    let options = Create {
        now_fields: &["ts"],
        ..Create::default()
    };
    db_fire_post(app, db_create(app, "event", &event, options));
}

fn arbiter_mark(app: &App, policy: &Policy, failed: Option<&str>) {
    let down = app.part::<ArbiterDown>();
    let was_down = down.0.swap(failed.is_some(), Ordering::Relaxed);
    let url = &policy.hitl_arbiter_url;
    match failed {
        None if was_down => crate::warning!("HITL arbiter RECOVERED ({url})"),
        Some(why) if !was_down => {
            let effect = if policy.arbiter_fail_closed {
                "dangerous verbs are REFUSED (fail-closed)"
            } else {
                "dangerous verbs proceed (hitl_arbiter_fail=open)"
            };
            crate::error!("HITL arbiter DEGRADED ({url}): {why} -- {effect}");
        }
        _ => {}
    }
}

/// Asks the external arbiter about a high-risk call; the refusal text, or None to proceed.
pub fn hitl_arbiter_verdict<'a>(
    app: &'a Arc<App>,
    tool: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Option<String>> {
    Box::pin(async move {
        let (tier, in_scope) = call_tier(app, tool, Some(args));
        if !in_scope {
            return None;
        }
        let policy = app.part::<Policy>();
        let audit = |kind: &str, summary: &str, payload: Value| {
            record_event(app, kind, "high", py::head(summary, 200), payload);
        };
        // The refusal when no verdict came; None when the arbiter may be bypassed.
        let no_verdict = |mark: &str, why: &str, kind: &str, summary: &str, payload: Value| {
            arbiter_mark(app, &policy, Some(mark));
            policy.arbiter_fail_closed.then(|| {
                audit(kind, summary, payload);
                format!("'{tool}' blocked: policy arbiter {why} (fail-closed).")
            })
        };
        let ask = json!({"verb": tool, "tier": tier, "args": args});
        let answer = async {
            let reply = http::post(&policy.hitl_arbiter_url, &ask).timeout(5.0);
            // `http` waits the connect and the read limit together for the headers; a late yes must not count.
            let late = |_| http::Error::ReadTimeout("no answer within 5 seconds".into());
            let reply = tokio::time::timeout(Duration::from_secs(5), reply.send());
            let reply = reply.await.map_err(late)??;
            let status = reply.status;
            let body = reply.bytes().await?;
            let verdict: Value = if status == 200 && !body.is_empty() {
                py::loads_bytes(&body).map_err(http::Error::Other)?
            } else {
                Value::Null
            };
            Ok::<_, http::Error>((status, verdict))
        };
        let answer = answer.await;
        match answer {
            Err(why) => {
                crate::warning!("HITL arbiter unreachable for {tool}: {why}");
                // The event says it as the Python does; the log above has the detail.
                let why = match &why {
                    http::Error::ConnectTimeout(_) | http::Error::ReadTimeout(_) => "",
                    http::Error::Connect(_) => "All connection attempts failed",
                    http::Error::Other(why) => why,
                };
                no_verdict(
                    "unreachable",
                    "unreachable",
                    "arbiter_unreachable",
                    &format!("HITL arbiter unreachable block for {tool}: {why}"),
                    json!({"verb": tool, "error": why, "args": args}),
                )
            }
            Ok((200, verdict)) => match verdict["allow"].as_bool() {
                Some(true) => {
                    arbiter_mark(app, &policy, None);
                    None
                }
                Some(false) => {
                    arbiter_mark(app, &policy, None);
                    let mut reason = py::str_or_empty(&verdict["reason"]);
                    if reason.is_empty() {
                        reason = format!("'{tool}' denied by the policy arbiter.");
                    }
                    crate::info!("HITL arbiter: DENY {tool} (tier={tier}): {reason}");
                    audit(
                        "arbiter_deny",
                        &format!("HITL arbiter DENY {tool} (tier={tier}): {reason}"),
                        json!({"verb": tool, "tier": tier, "args": args, "reason": reason}),
                    );
                    Some(reason)
                }
                None => no_verdict(
                    "malformed verdict",
                    "returned malformed verdict",
                    "arbiter_block",
                    &format!("HITL arbiter malformed verdict block for {tool}"),
                    ask,
                ),
            },
            Ok((status, _)) => no_verdict(
                &format!("HTTP {status}"),
                &format!("returned HTTP {status}"),
                "arbiter_block",
                &format!("HITL arbiter HTTP {status} block for {tool}"),
                json!({"verb": tool, "tier": tier, "status_code": status, "args": args}),
            ),
        }
    })
}

/// The rules in one `[agents.<name>]` or `[users.<name>]` entry.
struct Rules {
    denied: BTreeSet<String>,
    allowed: BTreeSet<String>,
    max_permission: String,
    ceiling: Option<usize>,
    catalog_only: bool,
}

impl Rules {
    /// None when a list of names is neither a list nor text.
    fn of(cfg: &Value, tiers: &[String]) -> Option<Rules> {
        let names = |key: &str| match cfg.get(key) {
            Some(Value::Array(rows)) => Some(rows.iter().map(py::str).collect()),
            // Python iterates text by character, so text given for a list names no tool.
            Some(Value::String(text)) => Some(text.chars().map(String::from).collect()),
            Some(Value::Object(rows)) => Some(rows.keys().cloned().collect()),
            Some(other) if py::truthy(other) => None,
            _ => Some(BTreeSet::new()),
        };
        let max_permission = cfg.get("max_permission").map_or_else(String::new, |tier| {
            py::str_or_empty(tier).trim().to_lowercase()
        });
        Some(Rules {
            denied: names("denied_verbs")?,
            allowed: names("allowed_verbs")?,
            ceiling: pdp::resolve_ceiling(&max_permission, tiers),
            max_permission,
            catalog_only: cfg.get("catalog_only") == Some(&Value::Bool(true)),
        })
    }

    fn decide(&self, app: &App, name: &str) -> Decision {
        pdp::decide(Check {
            name,
            in_catalog: app.part::<VerbCatalog>().verbs.get(name).is_some(),
            verb_perm: &verb_permission(app, name),
            denied: &self.denied,
            allowed: &self.allowed,
            ceiling_rank: self.ceiling,
            tiers: &app.part::<Policy>().permission_tiers,
            catalog_only: self.catalog_only,
        })
    }

    fn filter(&self, app: &App, who: &str, mut tools: Vec<Value>) -> Vec<Value> {
        let before = tools.len();
        tools.retain(|tool| {
            let name = py::str_or_empty(&tool["function"]["name"]);
            self.decide(app, &name).allow
        });
        if tools.len() != before {
            crate::info!(
                "{who} surface {before} -> {} (denied={} allowed={} max_perm={})",
                tools.len(),
                self.denied.len(),
                self.allowed.len(),
                if self.max_permission.is_empty() {
                    "-"
                } else {
                    &self.max_permission
                }
            );
        }
        tools
    }
}

fn unreadable(who: &str) -> Vec<Value> {
    crate::error!("{who}: the rules hold a value that is not a list of names; no tool is offered");
    Vec::new()
}

/// The tools of `tools` this agent's registry entry permits.
pub fn agent_rbac_filter(app: &Arc<App>, aname: &str, tools: Vec<Value>) -> Vec<Value> {
    let Some(cfg) = app.part::<AgentRegistry>().get(aname) else {
        return tools;
    };
    let who = format!("agent RBAC: {aname}");
    match Rules::of(&cfg, &app.part::<Policy>().permission_tiers) {
        // On this axis `catalog_only` is applied at dispatch only.
        Some(rules) => Rules {
            catalog_only: false,
            ..rules
        }
        .filter(app, &who, tools),
        None => unreadable(&who),
    }
}

/// The tools of `tools` the current request's person may use.
pub fn user_rbac_filter(app: &Arc<App>, tools: Vec<Value>) -> Vec<Value> {
    let (label, Some(cfg)) = match_user_cfg(app) else {
        return tools;
    };
    let who = format!("user RBAC: {label}");
    match Rules::of(&cfg, &app.part::<Policy>().permission_tiers) {
        Some(rules) => rules.filter(app, &who, tools),
        None => unreadable(&who),
    }
}

/// `str(table.get(key) or "").strip().lower()`
fn lowered(table: &Value, key: &str) -> String {
    py::str_or_empty(&table[key]).trim().to_lowercase()
}

/// The MiOS account behind an address, and whether it is the owner's. The accounts of the chat page are the MiOS
/// accounts, each as `<name>@[owui.accounts].email_domain`; `[identity].email` is the owner's address from before.
fn account_of(app: &App, email: &str) -> Option<(String, bool)> {
    let identity = toml_section(app, "identity");
    let owner = lowered(&identity, "username");
    if email.is_empty() {
        return None;
    }
    if !owner.is_empty() && email == lowered(&identity, "email") {
        return Some((owner, true));
    }
    let domain = lowered(&toml_section(app, "owui")["accounts"], "email_domain");
    let (local, at) = email.rsplit_once('@')?;
    (!local.is_empty() && !domain.is_empty() && at == domain)
        .then(|| (local.to_string(), local == owner))
}

/// The keys of a `[users.<name>]` entry that are rules; its other keys say who the person is.
const RULE_KEYS: [&str; 4] = [
    "allowed_verbs",
    "denied_verbs",
    "max_permission",
    "catalog_only",
];
/// The person's quota, whichever rules apply.
const LIMIT_KEYS: [&str; 2] = ["rpm_limit", "daily_budget"];

/// The current request's person and the rules that apply to them; ("", None) when nobody matches.
pub fn match_user_cfg(app: &Arc<App>) -> (String, Option<Value>) {
    let env = get_client_env();
    let (name, email) = (lowered(&env, "user_name"), lowered(&env, "user_email"));
    if name.is_empty() && email.is_empty() {
        return (String::new(), None);
    }
    let person = match account_of(app, &email) {
        Some((owner, true)) => return (owner, None),
        account => account.map(|(person, _)| person),
    };
    // People choose their own display name, so for a MiOS account only the account and the address count.
    let known = [person.as_ref().unwrap_or(&name), &email];
    let users = toml_section(app, "users");
    let entry = users.as_object().into_iter().flatten().find(|(key, cfg)| {
        let key = key.trim().to_lowercase();
        let address = cfg.get("email").map_or_else(String::new, py::str);
        cfg.is_object()
            && (!key.is_empty() && known.contains(&&key)
                || !email.is_empty() && address.trim().to_lowercase() == email)
    });
    let ruled = |cfg: &Value| RULE_KEYS.iter().any(|key| cfg.get(key).is_some());
    match (person, entry) {
        (Some(person), entry) if !entry.is_some_and(|(_, cfg)| ruled(cfg)) => {
            let mut rules = toml_section(app, "accounts")["new_person"].take();
            if !rules.is_object() || !py::truthy(&rules) {
                // No rules in mios.toml must not mean every right.
                rules = json!({"allowed_verbs": [""], "catalog_only": true});
            }
            for key in LIMIT_KEYS {
                if let Some(limit) = entry.and_then(|(_, cfg)| cfg.get(key)) {
                    rules[key] = limit.clone();
                }
            }
            (person, Some(rules))
        }
        (person, Some((_, cfg))) => {
            let label = person.unwrap_or(if name.is_empty() { email } else { name });
            (label, Some(cfg.clone()))
        }
        (_, None) => (String::new(), None),
    }
}

/// Each person's use against their limits.
#[derive(Default)]
struct Quotas(Mutex<QuotaState>);

#[derive(Default)]
struct QuotaState {
    trackers: HashMap<String, QuotaTracker>,
    /// The windows read at start, until their person's first call.
    stored: HashMap<String, Budget>,
    /// Set once the store answered.
    persist: bool,
}

impl Part for Quotas {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

impl Quotas {
    fn held(&self) -> MutexGuard<'_, QuotaState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Loads the persisted budget windows at start; how many are held. 0 when the store is unreachable.
pub fn quota_preload<'a>(app: &'a Arc<App>) -> BoxFuture<'a, usize> {
    Box::pin(async move {
        let sql = "SELECT principal, window_start, spent FROM quota_ledger";
        let Some(rows) = memory::pg::execute(app, sql, &Value::Null).await else {
            return 0;
        };
        let quotas = app.part::<Quotas>();
        let mut held = quotas.held();
        held.persist = true;
        for row in rows {
            let number = |key: &str| py::float(&row[key]).unwrap_or(0.0);
            let budget = Budget {
                window_start: number("window_start"),
                spent: number("spent"),
            };
            let person = py::str_or_empty(&row["principal"]);
            if !person.is_empty() {
                held.stored.insert(person, budget);
            }
        }
        held.stored.len()
    })
}

fn quota_save(app: &Arc<App>, person: &str, budget: Budget) {
    let app = app.clone();
    let params = json!({"p": person, "w": budget.window_start, "s": budget.spent});
    db_fire(async move {
        let sql = "INSERT INTO quota_ledger (principal, window_start, spent, updated_at) \
                   VALUES (%(p)s, %(w)s, %(s)s, now()) \
                   ON CONFLICT (principal) DO UPDATE SET window_start = EXCLUDED.window_start, \
                   spent = EXCLUDED.spent, updated_at = now()";
        memory::pg::execute(&app, sql, &params).await
    });
}

/// Counts one request for the current person; the refusal text when over their limit.
pub fn dispatch_quota_reason(app: &Arc<App>, verb: &str) -> Option<String> {
    let (person, cfg) = match_user_cfg(app);
    let cfg = cfg?;
    let set = |key: &str| cfg.get(key).filter(|limit| py::truthy(limit));
    // A limit that is no number leaves the person without limits, as an error in this gate does.
    let rpm = set("rpm_limit").map_or(Some(0), py::int)?;
    let budget = set("daily_budget").map_or(Some(0.0), py::float)?;
    if rpm <= 0 && budget <= 0.0 {
        return None;
    }
    let now = py::now();
    let quotas = app.part::<Quotas>();
    let mut held = quotas.held();
    let state = &mut *held;
    let tracker = state.trackers.entry(person.clone()).or_insert_with(|| {
        let mut tracker = QuotaTracker::new(rpm, budget);
        if let Some(stored) = state.stored.remove(&person) {
            tracker.restore(&person, stored, now);
        }
        tracker
    });
    if let Err(why) = tracker.check(&person, now, 0.0) {
        return Some(format!(
            "quota exceeded for user '{person}' ({why}); '{verb}' was NOT executed."
        ));
    }
    if state.persist {
        quota_save(app, &person, tracker.snapshot(&person));
    }
    None
}

/// The refusal text when the dispatching agent's or the person's rules forbid `verb`.
pub fn dispatch_pdp_reason(app: &Arc<App>, verb: &str) -> Option<String> {
    let policy = app.part::<Policy>();
    let agent = ctx::get::<DispatchAgent>().map_or_else(String::new, |held| held.0);
    let agent = agent.trim();
    let (person, person_cfg) = match_user_cfg(app);
    let checks = [
        (!agent.is_empty()).then(|| {
            let cfg = app.part::<AgentRegistry>().get(agent);
            (format!("agent '{agent}'"), cfg.unwrap_or_default())
        }),
        person_cfg
            .filter(py::truthy)
            .map(|cfg| (format!("user '{person}'"), cfg)),
    ];
    for (who, cfg) in checks.into_iter().flatten() {
        // Unreadable rules let the call go on: this gate degrades open.
        let decision = Rules::of(&cfg, &policy.permission_tiers)?.decide(app, verb);
        if !decision.allow {
            return Some(format!(
                "'{verb}' is not permitted for {who} ({}): {}. It was NOT executed.",
                decision.rule, decision.reason
            ));
        }
        if policy.pdp_audit_allow {
            record_event(
                app,
                "pdp_allow",
                "info",
                &format!("PDP allow {verb} for {who}"),
                json!({"verb": verb, "who": who, "rule": decision.rule}),
            );
        }
    }
    None
}

/// A loopback server for the tests of the gates: it answers every request by path and body, and keeps what it was sent.
#[cfg(test)]
pub(super) mod stub {
    use super::*;
    use axum::{http::StatusCode, http::Uri, Router};

    pub type Seen = Arc<Mutex<Vec<String>>>;

    pub async fn serve(
        reply: impl Fn(&str, &str) -> (u16, String) + Clone + Send + Sync + 'static,
    ) -> (String, Seen) {
        let seen = Seen::default();
        let kept = seen.clone();
        let app = Router::new().fallback(move |uri: Uri, body: String| async move {
            let (status, answer) = reply(uri.path(), &body);
            kept.lock().unwrap().push(format!("{} {body}", uri.path()));
            (StatusCode::from_u16(status).unwrap(), answer)
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (at, seen)
    }

    /// A server that gives `answer` only after `seconds`.
    pub async fn late(seconds: f64, answer: String) -> String {
        let app = Router::new().fallback(move || async move {
            tokio::time::sleep(Duration::from_secs_f64(seconds)).await;
            answer
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        at
    }

    /// Waits for a background write that holds every one of `parts`.
    pub async fn sent(seen: &Seen, parts: &[&str]) {
        for _ in 0..200 {
            let found = |held: &String| parts.iter().all(|part| held.contains(part));
            if seen.lock().unwrap().iter().any(found) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("{parts:?} not in {:?}", seen.lock().unwrap());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::grounding::ClientEnv;

    const CATALOG: &str = r#"
        [verbs.web_search]
        section = "t"
        permission = "read"
        [verbs.fetch_page]
        section = "t"
        permission = "read"
        [verbs.create_file]
        section = "t"
        permission = "write"
        [verbs.powershell_run]
        section = "t"
        permission = "interactive"
        [verbs.os_recipe]
        section = "t"
        permission = "interactive"
        [recipes.service-status]
        permission = "read"
        [agents.researcher]
        denied_verbs = ["powershell_run"]
        [agents.readonly]
        max_permission = "read"
        [agents.typo]
        max_permission = "raed"
    "#;
    const PEOPLE: &str = r#"
        [identity]
        username = "user"
        email = "mios@localhost"
        [owui.accounts]
        email_domain = "localhost"
        [accounts.new_person]
        allowed_verbs = ["web_search", "fetch_page"]
        max_permission = "read"
        catalog_only = true
        [users.ana]
        allowed_verbs = ["web_search", "create_file"]
        [users.user]
        denied_verbs = ["create_file"]
        [users.gaboo]
        display = "Gaboo"
        machines = ["*"]
        rpm_limit = 2
        [users.guest]
        denied_verbs = 5
    "#;
    const ALL: [&str; 5] = [
        "web_search",
        "fetch_page",
        "create_file",
        "powershell_run",
        "mcp_browser_navigate",
    ];

    /// An App whose writes go to `db` over HTTP.
    fn app(db: &str, more: &str) -> Arc<App> {
        let env = [("MIOS_PG_BACKEND", "none"), ("MIOS_DB_URL", db)];
        App::for_test(&format!("{more}\n{CATALOG}"), &env)
    }

    const NOWHERE: &str = "http://127.0.0.1:1";

    fn tools() -> Vec<Value> {
        ALL.iter()
            .map(|name| json!({"type": "function", "function": {"name": name}}))
            .collect()
    }

    fn names(tools: Vec<Value>) -> Vec<String> {
        tools
            .iter()
            .map(|tool| py::str(&tool["function"]["name"]))
            .collect()
    }

    fn person(email: &str, name: &str) {
        ctx::set(ClientEnv(json!({"user_email": email, "user_name": name})));
    }

    #[tokio::test]
    async fn each_person_gets_the_rules_of_their_account() {
        let app = app(NOWHERE, PEOPLE);
        ctx::scope(async {
            let offered = |email: &str, name: &str| {
                person(email, name);
                names(user_rbac_filter(&app, tools()))
            };
            // Nobody named: no rules.
            assert_eq!(names(user_rbac_filter(&app, tools())), ALL);
            assert_eq!(offered("user@localhost", "kabu"), ALL);
            assert_eq!(offered("MIOS@localhost ", ""), ALL);
            assert_eq!(dispatch_pdp_reason(&app, "create_file"), None);
            let search = ["web_search", "fetch_page"];
            assert_eq!(offered("bea@localhost", ""), search);
            // A display name gives nobody another person's rules, nor the owner's.
            assert_eq!(offered("bea@localhost", "ana"), search);
            assert_eq!(offered("bea@localhost", "user"), search);
            assert_eq!(offered("gaboo@localhost", ""), search);
            assert_eq!(
                offered("ana@localhost", ""),
                ["web_search", "create_file", "mcp_browser_navigate"]
            );
            assert_eq!(offered("", "somebody"), ALL);
            assert_eq!(offered("ana@elsewhere", "ana").len(), 3);
            // Rules that cannot be read offer no tool.
            assert!(offered("guest@localhost", "").is_empty());
            person("bea@localhost", "");
            assert_eq!(
                dispatch_pdp_reason(&app, "create_file").unwrap(),
                "'create_file' is not permitted for user 'bea' (allowed_verbs): 'create_file' is \
                 not in the caller's allowed_verbs. It was NOT executed."
            );
            assert_eq!(match_user_cfg(&app).0, "bea");
        })
        .await;
        let bare = self::app(
            NOWHERE,
            "[identity]\nusername = \"user\"\n[owui.accounts]\nemail_domain = \"localhost\"",
        );
        ctx::scope(async {
            person("bea@localhost", "");
            assert!(user_rbac_filter(&bare, tools()).is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn agents_keep_to_their_registry_entry() {
        let app = app(NOWHERE, "");
        assert_eq!(
            names(agent_rbac_filter(&app, "researcher", tools())),
            [ALL[0], ALL[1], ALL[2], ALL[4]]
        );
        let read = [ALL[0], ALL[1], ALL[4]];
        assert_eq!(names(agent_rbac_filter(&app, "readonly", tools())), read);
        assert_eq!(names(agent_rbac_filter(&app, "typo", tools())), read);
        assert_eq!(agent_rbac_filter(&app, "ghost", tools()).len(), ALL.len());
        ctx::scope(async {
            assert_eq!(dispatch_pdp_reason(&app, "powershell_run"), None);
            ctx::set(DispatchAgent("readonly".into()));
            assert_eq!(
                dispatch_pdp_reason(&app, "powershell_run").unwrap(),
                "'powershell_run' is not permitted for agent 'readonly' (max_permission): \
                 'powershell_run' (interactive-tier) exceeds the caller's max_permission ceiling. \
                 It was NOT executed."
            );
            assert_eq!(dispatch_pdp_reason(&app, "web_search"), None);
        })
        .await;
    }

    #[tokio::test]
    async fn permitted_calls_are_recorded_when_asked_for() {
        let (db, seen) = stub::serve(|_, _| (200, "[]".into())).await;
        let app = app(&db, "[ai]\npdp_audit_allow = \"on\"");
        ctx::scope(async {
            ctx::set(DispatchAgent("ghost".into()));
            assert_eq!(dispatch_pdp_reason(&app, "web_search"), None);
        })
        .await;
        stub::sent(
            &seen,
            &["pdp_allow", "PDP allow web_search for agent 'ghost'"],
        )
        .await;
    }

    #[tokio::test]
    async fn block_mode_holds_calls_at_the_threshold_until_approved() {
        let app = app(NOWHERE, "[ai]\nhitl_mode = \"Block\"");
        let args = json!({"command": "dir"});
        ctx::scope(async {
            assert_eq!(
                hitl_block_reason(&app, "powershell_run", Some(&args)).unwrap(),
                "'powershell_run' is a interactive-tier action and HITL block-mode is ON: it \
                 needs explicit human approval before running, so it was NOT executed. Approve \
                 it, or set [ai].hitl_mode to audit/off, to proceed."
            );
            assert_eq!(hitl_block_reason(&app, "create_file", None), None);
            assert!(needs_approval(&app, "powershell_run", None));
            assert!(!needs_approval(&app, "web_search", None));
            // A recipe is judged by its own tier.
            let recipe = |name: &str| json!({"name": name});
            let held = |args: &Value| needs_approval(&app, "os_recipe", Some(args));
            assert!(!held(&recipe(" service_status ")));
            assert!(held(&recipe("no-such")));
            // The approval is for exactly this call.
            ctx::set(HitlApproved(pending_hash("powershell_run", &args)));
            assert_eq!(hitl_block_reason(&app, "powershell_run", Some(&args)), None);
            assert!(hitl_block_reason(&app, "powershell_run", None).is_some());
        })
        .await;
        for mode in ["audit", "off", "bogus"] {
            let app = self::app(NOWHERE, &format!("[ai]\nhitl_mode = \"{mode}\""));
            assert_eq!(hitl_block_reason(&app, "powershell_run", None), None);
            assert!(!needs_approval(&app, "powershell_run", None));
        }
    }

    #[tokio::test]
    async fn a_call_runs_only_on_the_arbiters_clear_yes() {
        // The request says what to answer.
        let (at, seen) = stub::serve(|path, body| {
            if path == "/sql" {
                return (200, "[]".into());
            }
            let ask: Value = serde_json::from_str(body).unwrap();
            let status = ask["args"]["status"].as_u64().unwrap_or(200);
            (status as u16, py::str(&ask["args"]["say"]))
        })
        .await;
        let ask = |url: &str, fail: &str, tool: &'static str, args: Value| {
            let ai = format!("[ai]\nhitl_arbiter_url = \"{url}\"\nhitl_arbiter_fail = \"{fail}\"");
            let app = app(&at, &ai);
            async move { hitl_arbiter_verdict(&app, tool, &args).await }
        };
        let run = "powershell_run";
        let say = |text: &str| json!({"say": text});
        assert_eq!(
            ask(&at, "", run, say(r#"{"allow": true}"#)).await,
            None,
            "an explicit yes"
        );
        assert!(seen.lock().unwrap()[0].contains(r#""tier":"interactive""#));
        let no = say(r#"{"allow": false, "reason": "forbidden here"}"#);
        assert_eq!(ask(&at, "open", run, no).await.unwrap(), "forbidden here");
        stub::sent(&seen, &["/sql", "arbiter_deny", "forbidden here"]).await;
        assert_eq!(
            ask(&at, "", run, say(r#"{"allow": false}"#)).await.unwrap(),
            "'powershell_run' denied by the policy arbiter."
        );
        for text in ["", "{}", r#"{"allow": "false"}"#, "[]"] {
            assert_eq!(
                ask(&at, "", run, say(text)).await.unwrap(),
                "'powershell_run' blocked: policy arbiter returned malformed verdict (fail-closed)."
            );
        }
        let broken = json!({"say": r#"{"allow": true}"#, "status": 503});
        assert_eq!(
            ask(&at, "clsoed", run, broken.clone()).await.unwrap(),
            "'powershell_run' blocked: policy arbiter returned HTTP 503 (fail-closed)."
        );
        assert_eq!(ask(&at, "open", run, broken).await, None);
        for (url, args) in [(NOWHERE, json!({})), (&at, say("not json"))] {
            assert_eq!(
                ask(url, "", run, args.clone()).await.unwrap(),
                "'powershell_run' blocked: policy arbiter unreachable (fail-closed)."
            );
            assert_eq!(ask(url, "open", run, args).await, None);
        }
        // A yes that comes after the 5 seconds is none.
        let late = stub::late(6.0, r#"{"allow": true}"#.into()).await;
        assert_eq!(
            ask(&late, "", run, json!({"n": "late"})).await.unwrap(),
            "'powershell_run' blocked: policy arbiter unreachable (fail-closed)."
        );
        // The event names the failure in the Python's words, and never the arbiter's address.
        for why in [
            "All connection attempts failed",
            "Expecting value: line 1 column 1 (char 0)",
            "",
        ] {
            let error = format!(r#""error": "{why}""#);
            stub::sent(&seen, &["arbiter_unreachable", &error]).await;
        }
        // Below the threshold it is not asked.
        assert_eq!(ask(NOWHERE, "", "web_search", json!({})).await, None);
    }

    #[tokio::test]
    async fn limits_count_per_person_and_a_stored_window_still_binds() {
        let app = app(
            NOWHERE,
            &format!("{PEOPLE}\n[users.rich]\ndenied_verbs = []\ndaily_budget = 10.0"),
        );
        let stored = Budget {
            window_start: py::now() - 60.0,
            spent: 11.0,
        };
        app.part::<Quotas>()
            .held()
            .stored
            .insert("rich".into(), stored);
        ctx::scope(async {
            person("gaboo@localhost", "");
            assert_eq!(dispatch_quota_reason(&app, "web_search"), None);
            assert_eq!(dispatch_quota_reason(&app, "web_search"), None);
            assert_eq!(
                dispatch_quota_reason(&app, "web_search").unwrap(),
                "quota exceeded for user 'gaboo' (rate limit: 2/2 req per 60s); 'web_search' was \
                 NOT executed."
            );
            person("ana@localhost", "");
            assert_eq!(dispatch_quota_reason(&app, "web_search"), None);
            person("rich@localhost", "");
            assert_eq!(
                dispatch_quota_reason(&app, "web_search").unwrap(),
                "quota exceeded for user 'rich' (budget exceeded: 11.0000+0.0000 > 10.0); \
                 'web_search' was NOT executed."
            );
        })
        .await;
    }
}
