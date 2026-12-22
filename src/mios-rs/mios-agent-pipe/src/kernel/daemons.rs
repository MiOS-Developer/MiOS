// AI-hint: The background loops: membership watch, peer gossip, peer reputation persistence, self-improvement, cache file and memory clean-up.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/kernel/daemons.py, src/mios-rs/mios-agent-pipe/src/lifecycle/selfimprove.rs, src/mios-rs/mios-agent-pipe/src/context/kvgc.rs
//! Each `*_loop` runs until its task is cancelled; the caller decides from the configuration whether to start it.
use crate::{
    app::App,
    context::kvgc,
    federation::a2a_client::A2aPeers,
    http,
    identity::reputation::PeerReputation,
    kernel::{
        config::{toml_section, Config, Setting},
        gossip::{merge_peer_set, select_gossip_peers, Peer},
    },
    kvfork,
    lifecycle::selfimprove,
    memory::pg,
    py,
    routing::agent_call::KvResident,
    server::{registries, settings::Settings},
};
use axum::{extract::State, routing::get, Json};
use futures_util::future::BoxFuture;
use serde_json::{json, Value};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// The kind of the event rows that hold a self-improvement proposal.
const PROPOSAL_EVENT_KIND: &str = "self_improve_proposal";
const PROPOSALS_LIST_LIMIT: i64 = 100;

async fn sleep_s(seconds: i64) {
    tokio::time::sleep(Duration::from_secs(seconds.unsigned_abs())).await;
}

/// `int(value or default)`
fn int_or(value: &Value, default: i64) -> Option<i64> {
    if py::truthy(value) {
        py::int(value)
    } else {
        Some(default)
    }
}

/// `[section].interval_min` in seconds, None when it is off or not a number.
fn interval_s(app: &App, section: &str) -> Option<i64> {
    py::int(&toml_section(app, section)["interval_min"])
        .filter(|minutes| *minutes > 0)
        .map(|minutes| minutes.saturating_mul(60))
}

// ---- membership ------------------------------------------------------------------------------

/// The peer registries and the layered mios.toml, each with the time it was last changed (None: not there).
struct Watched(Vec<(PathBuf, Option<SystemTime>)>);

impl Watched {
    async fn of(app: &App) -> Watched {
        let mut seen = Vec::new();
        for path in app.part::<Settings>().membership_watch_paths.clone() {
            let time = changed_at(&path).await;
            seen.push((path, time));
        }
        Watched(seen)
    }

    /// The names of the files that changed since the last look.
    async fn changed(&mut self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for (path, seen) in &mut self.0 {
            let now = changed_at(path).await;
            if *seen != now {
                *seen = now;
                names.extend(path.file_name().map(|n| n.to_string_lossy().into_owned()));
            }
        }
        names
    }
}

async fn changed_at(path: &Path) -> Option<SystemTime> {
    tokio::fs::metadata(path).await.ok()?.modified().ok()
}

/// Reloads the peers and tool servers when a watched configuration file changes.
pub fn membership_watch_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let interval = app.part::<Settings>().membership_watch_interval_s;
        let mut watched = Watched::of(app).await;
        crate::info!(
            "membership watch: ON (interval={interval}s, {} paths)",
            watched.0.len()
        );
        loop {
            sleep_s(interval.max(5)).await;
            let names = Vec::from_iter(watched.changed().await);
            if !names.is_empty() {
                let reason = format!("mtime:{}", names.join(","));
                registries::reload_membership(app, &reason).await;
            }
        }
    })
}

// ---- gossip ----------------------------------------------------------------------------------

/// Returns at once when `[gossip].interval_min` is not positive.
pub fn gossip_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let Some(interval) = interval_s(app, "gossip") else {
            return;
        };
        let table = toml_section(app, "gossip");
        let trust = &table["min_trust"];
        let trust = if py::truthy(trust) {
            py::float(trust)
        } else {
            Some(0.0)
        };
        let (Some(fanout), Some(min_trust)) = (int_or(&table["fanout"], 3), trust) else {
            crate::warning!("gossip: off, because [gossip] fanout or min_trust is not a number");
            return;
        };
        crate::info!(
            "gossip: peer-discovery loop every {} min (fanout={fanout}, min_trust={min_trust:.2})",
            interval / 60
        );
        let mut round = 0;
        loop {
            sleep_s(interval).await;
            round += 1;
            gossip_round(app, round, fanout, min_trust).await;
        }
    })
}

/// Asks some of the known peers for the peers they know, and adds the new ones to the table.
async fn gossip_round(app: &Arc<App>, round: u64, fanout: i64, min_trust: f64) {
    let table = app.part::<A2aPeers>();
    let reputation = app.part::<PeerReputation>();
    let mut local: Vec<Peer> = table
        .lock()
        .peers
        .iter()
        .map(|(id, peer)| Peer {
            id: id.clone(),
            endpoint: py::str_or_empty(&peer["url"]),
            heartbeat: int_or(&peer["heartbeat"], 1).unwrap_or(1),
        })
        .collect();
    let ids: Vec<String> = local.iter().map(|peer| peer.id.clone()).collect();
    let mut added = 0;
    for id in select_gossip_peers(&ids, fanout, round) {
        // An earlier answer of this round may have moved the peer.
        let Some(peer) = local.iter().find(|peer| peer.id == id) else {
            continue;
        };
        // One bad peer never breaks the round.
        if let Some(rumors) = peers_known_to(peer.endpoint.trim_end_matches('/')).await {
            added += merge_peer_set(&mut local, &rumors, min_trust, &|id| reputation.score(id));
        }
    }
    if added == 0 {
        return;
    }
    let mut table = table.lock();
    for peer in local {
        if !peer.endpoint.is_empty() && !table.peers.contains_key(&peer.id) {
            let state =
                json!({"url": peer.endpoint, "status": "discovered", "heartbeat": peer.heartbeat});
            table.peers.insert(peer.id, state);
        }
    }
    drop(table);
    crate::info!("gossip round {round}: merged {added} peer rumor(s)");
}

/// None when the peer does not answer with a list of peers in the right form.
async fn peers_known_to(url: &str) -> Option<Vec<Peer>> {
    if url.is_empty() {
        return None;
    }
    let reply = http::get(format!("{url}/v1/peers"))
        .timeout(5.0)
        .send()
        .await
        .ok()?;
    if reply.status != 200 {
        return None;
    }
    let body = reply.json().await.ok()?;
    let peers = body.as_object()?.get("peers").filter(|p| py::truthy(p));
    let Some(peers) = peers else {
        return Some(Vec::new());
    };
    let mut known = Vec::new();
    for peer in peers.as_array()? {
        let peer = peer.as_object()?;
        let field = |name: &str| peer.get(name).unwrap_or(&Value::Null);
        if py::truthy(field("id")) {
            known.push(Peer {
                id: py::str(field("id")),
                endpoint: py::str_or_empty(field("endpoint")),
                heartbeat: int_or(field("heartbeat"), 1)?,
            });
        }
    }
    Some(known)
}

// ---- reputation ------------------------------------------------------------------------------

/// Loads the saved peer counters; without a database the server starts with none.
pub fn reputation_restore<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !app.part::<Config>().pg_primary {
            return;
        }
        let sql = "SELECT peer_id, ok, bad, streak_bad FROM peer_reputation";
        let rows = pg::execute(app, sql, &Value::Null).await;
        if let Some(rows) = rows.filter(|rows| !rows.is_empty()) {
            app.part::<PeerReputation>().restore(&rows);
            crate::info!("peer reputation restored from pg: {} peer(s)", rows.len());
        }
    })
}

/// Saves the peer counters once; the caller repeats it.
pub fn reputation_flush<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        if !app.part::<Config>().pg_primary {
            return;
        }
        for row in app.part::<PeerReputation>().rows() {
            // A row that is not written now is written the next time.
            let _ = pg::execute(
                app,
                "INSERT INTO peer_reputation (peer_id, ok, bad, streak_bad, ts) \
                 VALUES (%(peer_id)s, %(ok)s, %(bad)s, %(streak_bad)s, now()) \
                 ON CONFLICT (peer_id) DO UPDATE SET ok = EXCLUDED.ok, \
                 bad = EXCLUDED.bad, streak_bad = EXCLUDED.streak_bad, ts = now()",
                &row,
            )
            .await;
        }
    })
}

// ---- self-improvement ------------------------------------------------------------------------

/// What recent tool calls and the peers' reputation say should be improved.
async fn selfimprove_report(app: &Arc<App>) -> Value {
    fn read<T: Setting>(table: &Value, key: &str, default: T) -> Result<T, String> {
        let bad = || format!("[selfimprove].{key} is not a number");
        table
            .get(key)
            .map_or(Ok(default), |value| T::cast(value).ok_or_else(bad))
    }
    let findings = async {
        let table = toml_section(app, "selfimprove");
        let rows = pg::execute(
            app,
            "SELECT tool, success, exit_code, latency_ms, tainted \
             FROM tool_call ORDER BY ts DESC LIMIT %(k)s",
            &json!({"k": read(&table, "sample_size", 500)?}),
        )
        .await;
        selfimprove::analyze(
            &Value::Array(rows.unwrap_or_default()),
            &app.part::<PeerReputation>().snapshot(),
            read(&table, "min_samples", 5)?,
            read(&table, "fail_threshold", 0.3)?,
            read(&table, "slow_ms", 10000.0)?,
        )
    };
    findings.await.unwrap_or_else(|why| {
        crate::warning!("self-improve report unavailable: {why}");
        json!({"findings": [], "tools_analyzed": 0, "samples": 0, "error": "unavailable"})
    })
}

async fn selfimprove_proposals(app: &Arc<App>) -> Value {
    let rows = pg::execute(
        app,
        "SELECT id, severity, summary, payload, ts FROM event \
         WHERE kind = %(kind)s ORDER BY ts DESC LIMIT %(lim)s",
        &json!({"kind": PROPOSAL_EVENT_KIND, "lim": PROPOSALS_LIST_LIMIT}),
    )
    .await
    .unwrap_or_default();
    let count = rows.len();
    json!({"proposals": rows, "count": count})
}

/// Returns at once when `[selfimprove].interval_min` is not positive.
pub fn selfimprove_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let Some(interval) = interval_s(app, "selfimprove") else {
            return;
        };
        crate::info!(
            "self-improve: proactive surfacing loop every {} min",
            interval / 60
        );
        let mut seen = HashSet::new();
        loop {
            sleep_s(interval).await;
            let new = surface(&selfimprove_report(app).await, &mut seen);
            if new > 0 {
                crate::info!("self-improve: surfaced {new} new finding(s)");
            }
        }
    })
}

/// Logs each important finding the first time it appears, and counts those.
fn surface(report: &Value, seen: &mut HashSet<(String, String)>) -> usize {
    let mut new = 0;
    for finding in report["findings"].as_array().into_iter().flatten() {
        let text = |key: &str| py::str(&finding[key]);
        let severity = text("severity");
        if matches!(severity.as_str(), "high" | "medium")
            && seen.insert((text("kind"), text("subject")))
        {
            new += 1;
            crate::warning!(
                "self-improve [{severity}] {}: {} -- {}",
                text("subject"),
                text("detail"),
                text("suggestion")
            );
        }
    }
    new
}

// ---- saved model-cache files -----------------------------------------------------------------

/// Deletes old saved model-cache files.
pub fn kv_gc_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let interval = app.part::<Settings>().kv_gc_interval_s as i64;
        loop {
            sleep_s(interval.max(60)).await;
            let app = app.clone();
            // It only deletes files; one that fails is tried again in the next sweep.
            let _ = tokio::task::spawn_blocking(move || kv_gc_sweep_once(&app)).await;
        }
    })
}

fn kv_gc_sweep_once(app: &App) {
    let settings = app.part::<Settings>();
    let folder = Path::new(&settings.kv_slots_dir);
    // An empty name does not open.
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let path_of = |name: &str| folder.join(name).to_string_lossy().into_owned();
    let files: Vec<Value> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !(name.starts_with(kvfork::FILE_PREFIX) && name.ends_with(kvfork::FILE_SUFFIX)) {
                return None;
            }
            let found = std::fs::metadata(entry.path()).ok()?;
            let changed = found.modified().ok()?.duration_since(UNIX_EPOCH);
            let mtime = changed.map_or(0.0, |since| since.as_secs_f64());
            Some(json!({"path": path_of(&name), "mtime": mtime, "size": found.len()}))
        })
        .collect();
    let protect = app
        .part::<KvResident>()
        .conversations()
        .iter()
        .map(|conversation| path_of(&kvfork::kv_filename(conversation)))
        .collect();
    let plan = kvgc::plan_gc(
        &files,
        settings.kv_gc_ttl_s,
        settings.kv_gc_max_bytes,
        py::now(),
        &protect,
    );
    for path in &plan.evict {
        let _ = std::fs::remove_file(path);
    }
    if !plan.evict.is_empty() {
        crate::info!(
            "kv-gc: removed {} KV file(s), freed ~{} bytes",
            plan.evict.len(),
            plan.freed_bytes
        );
    }
}

// ---- memory ----------------------------------------------------------------------------------

/// Merges knowledge rows that answer the same question.
pub fn consolidate_memory_loop<'a>(app: &'a Arc<App>) -> BoxFuture<'a, ()> {
    Box::pin(async move {
        let config = app.part::<Config>();
        loop {
            sleep_s(config.memory_consolidate_interval_s.max(60)).await;
            if config.memory_consolidate_enabled && config.pg_primary {
                consolidate_memory_sweep_once(app, config.memory_consolidate_max_groups).await;
            }
        }
    })
}

/// One statement per group keeps each merge apart; a single one over all groups would fail as a whole on one bad row.
async fn consolidate_memory_sweep_once(app: &Arc<App>, max_groups: i64) {
    let questions = pg::execute(
        app,
        "SELECT lower(btrim(q)) AS nq, count(*) AS n \
         FROM knowledge WHERE pinned IS NOT TRUE \
         GROUP BY lower(btrim(q)) HAVING count(*) > 1 \
         ORDER BY count(*) DESC LIMIT %(lim)s",
        &json!({"lim": max_groups.max(1)}),
    )
    .await
    .unwrap_or_default();
    let (mut groups, mut merged) = (0, 0);
    for row in &questions {
        let question = py::str_or_empty(&row["nq"]);
        if !question.is_empty() {
            groups += 1;
            merged += consolidate_group(app, &question).await;
        }
    }
    if merged > 0 {
        crate::info!(
            "consolidate: merged {merged} duplicate knowledge row(s) across {groups} group(s)"
        );
    }
}

/// Merges the rows of one question into the newest, and returns how many were removed.
async fn consolidate_group(app: &Arc<App>, question: &str) -> usize {
    let rows = pg::execute(
        app,
        "SELECT id, access_count, recall_hits, last_access, pinned \
         FROM knowledge WHERE lower(btrim(q)) = %(nq)s \
         ORDER BY ts DESC, id DESC",
        &json!({"nq": question}),
    )
    .await
    .unwrap_or_default();
    // Somebody asked for a pinned row to survive, so its group stays whole.
    if rows.iter().any(|row| py::truthy(&row["pinned"])) {
        return 0;
    }
    let ids: Vec<i64> = rows.iter().filter_map(|row| row["id"].as_i64()).collect();
    let Some((keep, losers)) = ids.split_first().filter(|(_, losers)| !losers.is_empty()) else {
        return 0;
    };
    let sum = |key: &str| -> i64 { rows.iter().filter_map(|row| row[key].as_i64()).sum() };
    let kept = pg::execute(
        app,
        "UPDATE knowledge SET access_count = %(a)s, recall_hits = %(r)s, \
         last_access = GREATEST(coalesce(last_access, ts), \
           (SELECT max(coalesce(last_access, ts)) FROM knowledge \
            WHERE lower(btrim(q)) = %(nq)s)) \
         WHERE id = %(id)s",
        &json!({"a": sum("access_count"), "r": sum("recall_hits"), "nq": question, "id": keep}),
    )
    .await;
    // Without the counts in the row that stays, the others must not go.
    if kept.is_none() {
        return 0;
    }
    let removed = pg::execute(
        app,
        "DELETE FROM knowledge WHERE id = ANY(%(ids)s)",
        &json!({"ids": losers}),
    )
    .await;
    removed.map_or(0, |_| losers.len())
}

// ---- routes ----------------------------------------------------------------------------------

fn named(object: &str, body: Value) -> Json<Value> {
    let mut reply = json!({ "object": object });
    if let (Some(reply), Value::Object(body)) = (reply.as_object_mut(), body) {
        reply.extend(body);
    }
    Json(reply)
}

/// `GET /v1/self-improve/report` and `GET /v1/self-improve/proposals`.
pub fn router() -> axum::Router<Arc<App>> {
    axum::Router::new()
        .route(
            "/v1/self-improve/report",
            get(|State(app): State<Arc<App>>| async move {
                named("mios.self_improve.report", selfimprove_report(&app).await)
            }),
        )
        .route(
            "/v1/self-improve/proposals",
            get(|State(app): State<Arc<App>>| async move {
                named(
                    "mios.self_improve.proposals",
                    selfimprove_proposals(&app).await,
                )
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};

    async fn serve(answers: Vec<(&'static str, &'static str)>) -> String {
        let mut routes = axum::Router::new();
        for (path, body) in answers {
            routes = routes.route(path, get(move || async move { body }));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await });
        at
    }

    #[tokio::test]
    async fn a_gossip_round_adds_the_peers_of_peers() {
        let at = serve(vec![
            (
                "/good/v1/peers",
                r#"{"peers": [{"id": "fresh", "endpoint": "http://fresh", "heartbeat": 2},
                    {"id": 7, "endpoint": "http://seven", "heartbeat": null}, {"id": ""},
                    {"id": "nowhere"}, {"id": "known", "endpoint": "http://moved", "heartbeat": 9}]}"#,
            ),
            ("/list/v1/peers", "[]"),
            (
                "/half/v1/peers",
                r#"{"peers": [{"id": "lost", "endpoint": "http://lost"}, {"id": "x", "heartbeat": "y"}]}"#,
            ),
        ])
        .await;
        let app = App::for_test("", &[]);
        let table = app.part::<A2aPeers>();
        for (id, path) in [
            ("known", "/good/"),
            ("list", "/list"),
            ("half", "/half"),
            ("gone", "/gone"),
        ] {
            let state = json!({"url": format!("{at}{path}"), "status": "ready"});
            table.lock().peers.insert(id.into(), state);
        }
        table.lock().peers.insert("no-url".into(), json!({}));
        let before = table.lock().peers.clone();
        gossip_round(&app, 1, 10, 0.6).await;
        assert_eq!(
            table.lock().peers,
            before,
            "nobody new is trusted that much"
        );
        gossip_round(&app, 2, 10, 0.0).await;
        let mut after = before;
        let new = |url: &str, heartbeat: i64| json!({"url": url, "status": "discovered", "heartbeat": heartbeat});
        after.insert("fresh".into(), new("http://fresh", 2));
        after.insert("7".into(), new("http://seven", 1));
        assert_eq!(table.lock().peers, after);
    }

    #[tokio::test]
    async fn a_changed_added_or_removed_file_is_noticed_once() {
        let home = tempfile::tempdir().unwrap();
        let app = App::for_test("", &[("HOME", home.path().to_str().unwrap())]);
        let folder = home.path().join(".config/mios");
        fs::create_dir_all(folder.join("ai/v1")).unwrap();
        fs::write(folder.join("mios.toml"), "").unwrap();
        let mut watched = Watched::of(&app).await;
        assert!(watched.changed().await.is_empty());
        File::open(folder.join("mios.toml"))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        fs::write(folder.join("ai/v1/a2a-peers.json"), "{}").unwrap();
        assert_eq!(
            Vec::from_iter(watched.changed().await),
            ["a2a-peers.json", "mios.toml"]
        );
        assert!(watched.changed().await.is_empty());
        fs::remove_file(folder.join("mios.toml")).unwrap();
        assert_eq!(Vec::from_iter(watched.changed().await), ["mios.toml"]);
    }

    #[test]
    fn only_old_cache_files_of_no_live_conversation_are_deleted() {
        let folder = tempfile::tempdir().unwrap();
        let app = App::for_test(
            "[dispatch]\nkv_gc_ttl_s = 1000.0\nkv_gc_max_bytes = 0",
            &[("MIOS_KV_SLOTS_DIR", folder.path().to_str().unwrap())],
        );
        let make = |name: &str, old: bool| {
            let path = folder.path().join(name);
            let file = File::create(&path).unwrap();
            if old {
                file.set_modified(UNIX_EPOCH + Duration::from_secs(1))
                    .unwrap();
            }
            path
        };
        let stale = make(&kvfork::kv_filename("a"), true);
        let kept = [
            make(&kvfork::kv_filename("b"), false),
            make("other.tmp", true),
            make("mios-kv-c.txt", true),
        ];
        kv_gc_sweep_once(&app);
        assert!(!stale.exists());
        assert!(kept.iter().all(|path| path.exists()));
        // Neither a folder that is missing nor none at all is an error.
        kv_gc_sweep_once(&App::for_test("", &[("MIOS_KV_SLOTS_DIR", "/none/such")]));
        kv_gc_sweep_once(&App::for_test("", &[]));
    }

    #[test]
    fn a_finding_is_surfaced_once_and_only_when_important() {
        let finding = |severity: &str, subject: &str| json!({"severity": severity, "kind": "k", "subject": subject, "detail": "d", "suggestion": "fix"});
        let report = json!({"findings": [finding("high", "a"), finding("low", "b"), finding("medium", "c")]});
        let mut seen = HashSet::new();
        assert_eq!(surface(&report, &mut seen), 2);
        assert_eq!(surface(&report, &mut seen), 0);
        assert!(seen.contains(&("k".into(), "a".into())));
        assert_eq!(surface(&json!({"error": "unavailable"}), &mut seen), 0);
    }

    #[tokio::test]
    async fn loops_that_are_not_configured_end_at_once() {
        for toml in [
            "",
            "[gossip]\ninterval_min = 0\n[selfimprove]\ninterval_min = \"x\"",
        ] {
            let app = App::for_test(toml, &[]);
            gossip_loop(&app).await;
            selfimprove_loop(&app).await;
        }
        // Unreadable limits stop it as well, before the first round.
        gossip_loop(&App::for_test(
            "[gossip]\ninterval_min = 1\nfanout = \"x\"",
            &[],
        ))
        .await;
    }

    async fn fetch(app: &Arc<App>, path: &str) -> String {
        use tower::ServiceExt;
        let request = axum::http::Request::get(path)
            .body(axum::body::Body::empty())
            .unwrap();
        let reply = router()
            .with_state(app.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
        let body = axum::body::to_bytes(reply.into_body(), 1 << 20)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn a_report_that_cannot_be_made_says_so() {
        let app = App::for_test("[selfimprove]\nsample_size = \"many\"", &[]);
        assert_eq!(
            fetch(&app, "/v1/self-improve/report").await,
            r#"{"object":"mios.self_improve.report","findings":[],"tools_analyzed":0,"samples":0,"error":"unavailable"}"#
        );
    }

    /// Replaces the tables it uses, so give it a database of its own.
    #[tokio::test]
    #[ignore = "needs an empty PostgreSQL named by MIOS_PGVECTOR_HOST, _USER, _DB and MIOS_PORTS_PGVECTOR"]
    async fn the_database_parts_work_together() {
        let env: Vec<(String, String)> = std::env::vars()
            .filter(|(name, _)| name.contains("PGVECTOR"))
            .collect();
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (&**k, &**v)).collect();
        let app = App::for_test("[pgvector]\nenable = true", &env);
        let run = |sql: &'static str| {
            let app = app.clone();
            async move { pg::execute(&app, sql, &Value::Null).await.expect(sql) }
        };
        for sql in [
            "DROP TABLE IF EXISTS knowledge, event, tool_call, peer_reputation",
            "CREATE TABLE knowledge (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, q text NOT NULL, \
             access_count integer DEFAULT 0, recall_hits integer DEFAULT 0, pinned boolean DEFAULT false, \
             last_access timestamptz, ts timestamptz)",
            "CREATE TABLE event (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, kind text, severity text, \
             summary text, payload jsonb, ts timestamptz)",
            "CREATE TABLE tool_call (tool text, success boolean, exit_code integer, latency_ms integer, \
             tainted boolean, ts timestamptz DEFAULT now())",
            "CREATE TABLE peer_reputation (peer_id text PRIMARY KEY, ok integer, bad integer, streak_bad integer, \
             ts timestamptz)",
            "INSERT INTO knowledge (q, access_count, recall_hits, pinned, last_access, ts) VALUES \
             ('A?', 1, 10, false, '2026-03-01', '2026-01-01'), (' a? ', 2, NULL, NULL, NULL, '2026-01-02'), \
             ('p', 1, 1, true, NULL, '2026-01-01'), ('p', 1, 1, false, NULL, '2026-01-02'), \
             ('p', 1, 1, false, NULL, '2026-01-03'), ('single', 1, 1, false, NULL, '2026-01-01'), \
             ('', 1, 1, false, NULL, '2026-01-01'), ('', 1, 1, false, NULL, '2026-01-02')",
            "INSERT INTO event (kind, severity, summary, payload, ts) VALUES \
             ('self_improve_proposal', 'info', 's', '{\"status\": \"pending_review\"}', '2026-01-01+00'), \
             ('other', 'info', 't', '{}', '2026-01-02+00')",
            "INSERT INTO tool_call (tool, success, latency_ms) \
             SELECT 'broken', false, 5 FROM generate_series(1, 5)",
        ] {
            run(sql).await;
        }
        consolidate_memory_sweep_once(&app, 200).await;
        let rows = run(
            "SELECT id, access_count, recall_hits, last_access = '2026-03-01' AS moved \
             FROM knowledge ORDER BY id",
        )
        .await;
        assert_eq!(
            rows[0],
            json!({"id": 2, "access_count": 3, "recall_hits": 10, "moved": true})
        );
        let ids: Vec<i64> = rows.iter().filter_map(|row| row["id"].as_i64()).collect();
        assert_eq!(ids, [2, 3, 4, 5, 6, 7, 8]);

        let reputation = app.part::<PeerReputation>();
        reputation.record("peer", false);
        reputation_flush(&app).await;
        reputation.record("peer", false);
        reputation_flush(&app).await;
        let saved = reputation.rows();
        reputation.restore(&[]);
        reputation_restore(&app).await;
        assert_eq!(reputation.rows(), saved);
        assert_eq!(saved[0]["streak_bad"], 2);

        let report: Value =
            serde_json::from_str(&fetch(&app, "/v1/self-improve/report").await).unwrap();
        assert_eq!(report["samples"], 5);
        assert_eq!(report["findings"][0]["subject"], "broken");
        let proposals: Value =
            serde_json::from_str(&fetch(&app, "/v1/self-improve/proposals").await).unwrap();
        assert_eq!(proposals["count"], 1);
        let first = &proposals["proposals"][0];
        assert_eq!(first["payload"], json!({"status": "pending_review"}));
        assert!(first["ts"].as_str().unwrap().starts_with("2026-01-01"));
    }
}
