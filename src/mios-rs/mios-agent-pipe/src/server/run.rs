// AI-hint: Starts, serves and stops agent-pipe: start-up checks, every route behind its gates, the background tasks, systemd's sockets, websocket keep-alive and the bounded drain on stop.
// AI-related: usr/lib/mios/agent-pipe/server.py, usr/lib/systemd/system/mios-agent-pipe.service, usr/lib/systemd/system/mios-agent-pipe.socket, usr/lib/systemd/system/mios-portal-person@.service, src/mios-rs/mios-agent-pipe/src/auth.rs
mod head;
mod sockets;
mod wire;

use crate::{
    access::{authn, hitlflow, policy},
    account_identity, agent_apps_launch,
    app::App,
    auth::{self, Scope},
    context::{promptver::PromptRegistry, tokenize::Tokenizer},
    ctx, devices, dispatch, dock_catalog, dock_pins,
    federation::{a2a, a2a_client, http_caps},
    host_guard,
    kernel::{
        clusterhealth,
        config::{self, env_str, toml_section, Config},
        daemons,
    },
    memory::{knowledge, memory, pg},
    observability::audit,
    pg_events, portal_status, psi, py, reputation,
    routing::{
        agentreg::AgentRegistry,
        applet_webresearch, audio, chat, cua, dci,
        gateway_queue::McpClientPool,
        planner,
        portal::{self, Portal, PortalServices},
        portal_app, portal_glass, portal_home,
        portal_person::{self, PeerGuard},
        refine,
        routing::RoutingDomains,
        swarm, toolsearch,
        verbcatalog::{RecipeCatalog, VerbCatalog},
    },
    server::{
        enrich::{self, AllowlistHosts},
        ops,
        registries::{AgentCatalog, DispatchCfg, RoutingPhrases, VerbSets},
        settings::Settings,
    },
    shared_login,
    transport::mcp_gateway,
};
use axum::{
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Request},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Version},
    middleware::{from_fn, from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use futures_util::{
    future::{join_all, ready, BoxFuture},
    FutureExt,
};
use head::{is_plainly_framed, refuse_handshake, respelled, Heads};
use regex::Regex;
use serde_json::json;
use sockets::{is_unix, listen, systemd_sockets, Listener};
use std::{
    convert::Infallible,
    future::Future,
    io,
    net::{Ipv6Addr, Shutdown, SocketAddr},
    os::fd::{AsFd, OwnedFd},
    panic::AssertUnwindSafe,
    path::Path,
    pin::pin,
    sync::{Arc, LazyLock},
    time::Duration,
};
use tokio::{
    signal::unix::{signal, SignalKind},
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout},
};
use tower::{service_fn, ServiceExt};
use wire::{Io, Stream, Wire};

/// The longest request head: the cookies of every service on this host come along.
const HEAD_BYTES: usize = 64 * 1024;
/// More headers than any client sends. The parser reserves room for all of them.
const HEADERS: usize = 1024;
/// The stack of each thread, as large as the main one's usual limit. Only what is used takes memory.
const THREAD_STACK: usize = 8 << 20;
/// How long an open connection may wait for its next whole request head.
const KEEP_ALIVE: Duration = Duration::from_secs(5);
/// As long as the driver of the Python service waited for a cancelled statement.
const LAST_STATEMENTS: Duration = Duration::from_secs(5);

// ---- start -----------------------------------------------------------------------------------

/// The agent-pipe process: serves until SIGTERM or SIGINT and returns the exit status. It takes no arguments.
/// Call it before the process has other threads: it removes systemd's variables from the environment.
pub fn main(_args: Vec<String>) -> i32 {
    // A panic may quote what a caller sent, so it goes to the log, which redacts.
    std::panic::set_hook(Box::new(|panic| crate::error!("{panic}")));
    match process() {
        Ok(status) => status,
        Err(why) => {
            crate::error!("{why}");
            1
        }
    }
}

fn process() -> Result<i32, String> {
    let inherited = systemd_sockets()?;
    let app = App::from_process();
    if let Some(key) = &inherited.login_key {
        shared_login::take_key(&app, key.as_fd())?;
    }
    drop(inherited.login_key);
    let person = portal_person::person_mode(&app);
    if person && (inherited.listeners.is_empty() || !inherited.listeners.iter().all(is_unix)) {
        crate::error!("a person's Portal serves only the unix socket systemd hands it");
        return Ok(2);
    }
    prepare(&app)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        // Parsers descend once per nested bracket; an overflow here would end the whole server.
        .thread_stack_size(THREAD_STACK)
        .build()
        .map_err(|e| format!("cannot start: {e}"))?;
    let served = runtime.block_on(run(&app, inherited.listeners, person));
    // Work still on a blocking thread cannot be cancelled; it does not hold up the exit.
    runtime.shutdown_timeout(Duration::from_secs(1));
    served.map(|()| 0)
}

/// Everything the Python works out while it is imported: an Err keeps the server from starting. The slow builds
/// (database, file scans, key derivation, systemctl) happen here, before there is a runtime to hold up.
fn prepare(app: &Arc<App>) -> Result<(), String> {
    app.part::<Config>().check()?;
    app.part::<Settings>().check()?;
    psi::throttle_status(app)?;
    app.part::<VerbCatalog>().check()?;
    app.part::<RecipeCatalog>().check()?;
    app.part::<AgentRegistry>().check()?;
    app.part::<Portal>().check()?;
    memory::check_provider(app);
    app.part::<Tokenizer>();
    app.part::<RoutingDomains>();
    app.part::<RoutingPhrases>();
    app.part::<DispatchCfg>();
    app.part::<VerbSets>();
    app.part::<AgentCatalog>();
    app.part::<AllowlistHosts>();
    app.part::<PortalServices>();
    app.part::<portal_status::Script>();
    Ok(())
}

async fn run(app: &Arc<App>, inherited: Vec<OwnedFd>, person: bool) -> Result<(), String> {
    let unreadable = |e: io::Error| format!("cannot wait for signals: {e}");
    let mut terminate = signal(SignalKind::terminate()).map_err(unreadable)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(unreadable)?;

    let settings = app.part::<Settings>();
    let config = app.part::<Config>();
    let host = authn::bind_host(
        settings.api_require_auth,
        &env_str(app, "MIOS_BIND_HOST", ""),
    );
    let socket = env_str(app, "MIOS_AGENT_PIPE_SOCKET", "/run/mios-agent-pipe.socket");
    crate::info!(
        "starting on {host}:{} (uds={socket}) -> backend={} model={} router_enabled={} router_model={}",
        config.port,
        config.backend,
        config.backend_model,
        config.router_enabled,
        config.router_model
    );
    let (router, options) = guarded(app, person);

    let (listeners, own_socket) = if inherited.is_empty() {
        listen(&host, config.port, Path::new(&socket)).await?
    } else {
        crate::info!("using {} systemd listeners", inherited.len());
        let adopted: io::Result<Vec<_>> = inherited.into_iter().map(Listener::adopt).collect();
        (
            adopted.map_err(|e| format!("invalid systemd listener: {e}"))?,
            None,
        )
    };
    let tasks = start(app).await?;
    let (halt, halted) = oneshot::channel();
    let serving = serve(router, listeners, options, halted);
    let forced = async {
        tokio::select! { _ = terminate.recv() => {}, _ = interrupt.recv() => {} }
        let _ = halt.send(());
        // A second interrupt does not wait for the open requests.
        interrupt.recv().await;
    };
    tokio::select! { () = serving => {}, () = forced => {} }
    drop(own_socket);
    stop_tasks(app, tasks).await;
    Ok(())
}

// ---- background tasks ------------------------------------------------------------------------

/// The first half of the Python's `lifespan`. Dropping a task cancels it.
async fn start(app: &Arc<App>) -> Result<Vec<ctx::Owned<()>>, String> {
    let settings = app.part::<Settings>();
    let config = app.part::<Config>();
    // First, because it is the one step that can refuse the start.
    psi::start(app).await?;
    let pressure = app.part::<psi::PsiSampler>();
    crate::info!(
        "Linux PSI monitor started (available={}, level={})",
        pressure.available(),
        pressure.current_level()
    );
    let mut tasks = Vec::new();
    // A background task of its own App handle.
    macro_rules! spawn {
        (|$app:ident| $work:expr) => {{
            let $app = app.clone();
            tasks.push(ctx::spawn_owned(async move { $work }));
        }};
    }

    spawn!(|app| {
        toolsearch::ensure_verb_embeddings(&app).await;
        toolsearch::refresh_app_inventory(&app, true).await;
    });
    if settings.audit_chain_enable {
        audit::seed_from_db(app).await;
        audit::seed_session_from_db(app).await;
    }
    if settings.kv_gc_enable && !settings.kv_slots_dir.is_empty() {
        spawn!(|app| daemons::kv_gc_loop(&app).await);
        crate::info!(
            "kv-gc loop on (interval={}s ttl={}s max={} bytes dir={})",
            settings.kv_gc_interval_s,
            settings.kv_gc_ttl_s,
            settings.kv_gc_max_bytes,
            settings.kv_slots_dir
        );
    }
    if settings.knowledge_evict_enable || settings.knowledge_evict_dryrun {
        spawn!(|app| knowledge::knowledge_evict_loop(&app).await);
        crate::info!(
            "knowledge-evict loop on (enable={} dry_run={} interval={}s ttl={}d max_rows={} batch={})",
            settings.knowledge_evict_enable,
            settings.knowledge_evict_dryrun,
            settings.knowledge_evict_interval_s,
            settings.knowledge_evict_ttl_days,
            settings.knowledge_evict_max_rows,
            settings.knowledge_evict_batch
        );
    }
    if settings.agent_memory_recall_enabled {
        spawn!(|app| daemons::consolidate_memory_loop(&app).await);
    }
    let restored = policy::quota_preload(app).await;
    if restored > 0 {
        crate::info!("quota ledger: {restored} principal budget(s) restored");
    }
    register_prompts(app, &settings);
    log_offline_posture(app);
    spawn!(|app| mcp_gateway::mcp_client_startup(&app).await);
    if settings.membership_watch_enable {
        spawn!(|app| daemons::membership_watch_loop(&app).await);
    }
    spawn!(|app| daemons::gossip_loop(&app).await);
    daemons::reputation_restore(app).await;
    reputation::restore(app).await;
    if config.pg_primary {
        spawn!(|app| pg_events::listen(&app).await);
        crate::info!("pgvector document-mutation coordination listener started");
    }
    if let (true, Ok(every)) = (
        config.pg_primary && settings.reputation_flush_s > 0.0,
        Duration::try_from_secs_f64(settings.reputation_flush_s),
    ) {
        spawn!(|app| loop {
            sleep(every).await;
            daemons::reputation_flush(&app).await;
        });
    }
    spawn!(|app| daemons::selfimprove_loop(&app).await);
    spawn!(
        |app| if let Err(why) = a2a_client::a2a_client_startup(&app).await {
            crate::warning!("a2a client: no peers: {why}");
        }
    );
    app.part::<McpClientPool>().startup(app).await;
    Ok(tasks)
}

/// The second half. The tasks go first, so that none starts another tool server while they are closed.
async fn stop_tasks(app: &Arc<App>, tasks: Vec<ctx::Owned<()>>) {
    tasks.iter().for_each(ctx::Owned::cancel);
    // A task lets go of its statement when it ends, which is a moment later.
    let ended = async {
        join_all(tasks).await;
        pg::cancels_sent(app).await;
    };
    let _ = timeout(LAST_STATEMENTS, ended).await;
    psi::stop(app).await;
    app.part::<McpClientPool>().shutdown().await;
    mcp_gateway::mcp_client_shutdown(app).await;
}

fn register_prompts(app: &Arc<App>, settings: &Settings) {
    let registry = app.part::<PromptRegistry>();
    registry.register("router", config::ROUTER_SYSTEM);
    registry.register("refine", &refine::refine_system(app));
    registry.register("polish", settings.polish_system);
    registry.register("planner", &planner::planner_system(app));
    registry.register("reflect", settings.reflect_system);
    registry.register("swarm", &swarm::swarm_system(app));
    registry.register("dci_critic", dci::dci_critic_system());
    for (name, prompt) in dci::dci_personas() {
        registry.register(&format!("dci_{name}"), prompt);
    }
    registry.register("local_state", settings.local_state_system);
}

fn log_offline_posture(app: &Arc<App>) {
    let posture = enrich::offline_posture(app);
    if posture["offline"] == true {
        crate::info!(
            "offline-guard: OK -- all {} inference endpoints are local/tailnet (offline computation intact)",
            posture["checks"].as_array().map_or(0, Vec::len)
        );
        return;
    }
    for check in posture["external_endpoints"]
        .as_array()
        .into_iter()
        .flatten()
    {
        crate::warning!(
            "offline-guard: VIOLATION -- {} -> {} is EXTERNAL (cloud compute breaks MiOS offline-first law)",
            py::str(&check["role"]),
            py::str(&check["endpoint"])
        );
    }
}

// ---- the application -------------------------------------------------------------------------

type Routes = fn() -> Router<Arc<App>>;

/// Every router of the server, by the module that owns it. `portal` brings `portal_config` along.
const ROUTERS: [(&str, Routes); 26] = [
    ("documentation", documentation),
    ("ops", ops::router),
    ("dispatch", dispatch::router),
    ("applet_webresearch", applet_webresearch::router),
    ("a2a", a2a::router),
    ("mcp_gateway", mcp_gateway::router),
    ("daemons", daemons::router),
    ("toolsearch", toolsearch::router),
    ("portal", portal::router),
    ("portal_status", portal_status::router),
    ("portal_home", portal_home::router),
    ("portal_app", portal_app::router),
    ("portal_glass", portal_glass::router),
    ("http_caps", http_caps::router),
    ("audit", audit::router),
    ("cua", cua::router),
    ("hitlflow", hitlflow::router),
    ("auth", auth::router),
    ("devices", devices::router),
    ("dock_pins", dock_pins::router),
    ("account_identity", account_identity::router),
    ("dock_catalog", dock_catalog::router),
    ("agent_apps_launch", agent_apps_launch::router),
    ("chat", chat::router),
    ("clusterhealth", clusterhealth::router),
    ("audio", audio::router),
];

fn routes() -> Router<Arc<App>> {
    ROUTERS
        .iter()
        .fold(Router::new(), |all, (_, router)| all.merge(router()))
}

/// The API description the Python generated from its handlers, and its three viewer pages.
fn documentation() -> Router<Arc<App>> {
    let page = |kind: &'static str, text: &'static str| {
        get(move || async move { ([(header::CONTENT_TYPE, kind)], text) })
    };
    const HTML: &str = "text/html; charset=utf-8";
    Router::new()
        .route(
            "/openapi.json",
            page("application/json", include_str!("run/openapi.json")),
        )
        .route("/docs", page(HTML, include_str!("run/docs.html")))
        .route(
            "/docs/oauth2-redirect",
            page(HTML, include_str!("run/oauth2-redirect.html")),
        )
        .route("/redoc", page(HTML, include_str!("run/redoc.html")))
}

/// The gates of HTTP requests, innermost first: a shed request costs nothing else, and a unix-socket caller is known
/// before a credential is asked for.
fn gates(app: &Arc<App>, router: Router) -> Router {
    router
        .layer(from_fn_with_state(app.clone(), auth::usage_completeness_mw))
        .layer(from_fn_with_state(app.clone(), auth::inbound_auth_mw))
        .layer(from_fn_with_state(app.clone(), auth::peercred_auth_mw))
        .layer(from_fn_with_state(app.clone(), host_guard::host_guard_mw))
        .layer(from_fn_with_state(app.clone(), ops::psi_shed_load_mw))
}

/// The whole server, for the owner or as one `person`'s Portal: every route behind all of its gates, and how to serve
/// it, with who may connect at all.
fn guarded(app: &Arc<App>, person: bool) -> (Router, Options) {
    let inner = application(app, routes(), |router| gates(app, router));
    let mut options = Options::of(app);
    if person {
        options.guard = Some(portal_person::guard_protocol(app));
        (portal_person::person_gate(inner), options)
    } else {
        let router = auth::tailnet_sign_in(app, auth::local_callers(inner));
        (router, options)
    }
}

/// The routes, with the answers the Python framework gives by itself. As there, a websocket passes none of the HTTP
/// gates; it reaches only the websocket routes, which check the caller themselves.
fn application(
    app: &Arc<App>,
    routes: Router<Arc<App>>,
    gates: impl FnOnce(Router) -> Router,
) -> Router {
    let known = routes
        .clone()
        .route_layer(from_fn(|_: Request, _: Next| async {
            StatusCode::NO_CONTENT
        }))
        .with_state(app.clone());
    let websockets = routes
        .clone()
        .route_layer(from_fn(websocket_routes_only))
        .method_not_allowed_fallback(|| async { StatusCode::FORBIDDEN })
        .fallback(|| async { StatusCode::FORBIDDEN })
        .with_state(app.clone());
    let http = routes
        .route_layer(from_fn(http_routes_only))
        .layer(from_fn(name_client))
        .method_not_allowed_fallback(|| async { method_not_allowed() })
        .fallback(move |request: Request| not_found(known.clone(), request))
        .layer(DefaultBodyLimit::disable())
        .with_state(app.clone());
    // axum writes Allow outside the layers of the router that refuses, so this needs one around it.
    let http = Router::new()
        .fallback_service(http)
        .layer(from_fn(head_rules));
    let http = gates(http);
    Router::new().fallback_service(service_fn(move |request: Request| {
        let router = if is_websocket(request.headers()) {
            websockets.clone()
        } else {
            http.clone()
        };
        router.oneshot(request)
    }))
}

/// Whether the request asks for a websocket. The last of each header counts, and "websocket" must be the only upgrade it
/// offers. Whatever treats websockets apart asks here: two readings of one request would let it past a gate.
pub(crate) fn is_websocket(headers: &HeaderMap) -> bool {
    let last = |name| {
        let value = headers.get_all(name).iter().next_back();
        value.and_then(|value| value.to_str().ok()).unwrap_or("")
    };
    last(header::UPGRADE).eq_ignore_ascii_case("websocket")
        && last(header::CONNECTION)
            .split(',')
            .any(|token| token.trim().eq_ignore_ascii_case("upgrade"))
}

/// `/portal/proxy/PORT/PATH`, the one path that is an HTTP route of every method and a websocket.
fn is_proxied(path: &str) -> bool {
    path.strip_prefix("/portal/proxy/")
        .is_some_and(|rest| rest.contains('/'))
}

fn is_websocket_only(path: &str) -> bool {
    path == "/v1/events/ws" || path.starts_with("/portal/term/")
}

async fn websocket_routes_only(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if is_websocket_only(path) || is_proxied(path) {
        next.run(request).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn http_routes_only(request: Request, next: Next) -> Response {
    let path = request.uri().path();
    if is_websocket_only(path) {
        return nothing_here();
    }
    next.run(request).await
}

/// HEAD is no part of GET, except for the documentation and what is passed on to another service. Under a method no route
/// has, the router refuses it and names every method of the path.
async fn head_rules(mut request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let served =
        is_proxied(path) || matches!(path, "/openapi.json" | "/redoc") || path.starts_with("/docs");
    if request.method() == Method::HEAD && !served {
        *request.method_mut() = Method::TRACE;
    }
    tidy_allow(next.run(request).await, served)
}

/// Tells the handlers who asks, as the gates found it: a proxy may have named the caller.
async fn name_client(mut request: Request, next: Next) -> Response {
    let scope = request.extensions().get::<Scope>();
    if let Some(client) = scope.and_then(|scope| authn::ip_address(&scope.client)) {
        let client = ConnectInfo(SocketAddr::new(client, 0));
        request.extensions_mut().insert(client);
    }
    next.run(request).await
}

/// Marks this server's own refusal, whose Allow header axum writes afterwards.
#[derive(Clone)]
struct OwnRefusal;

fn method_not_allowed() -> Response {
    let mut response = (
        StatusCode::METHOD_NOT_ALLOWED,
        Json(json!({"detail": "Method Not Allowed"})),
    )
        .into_response();
    response.extensions_mut().insert(OwnRefusal);
    response
}

/// axum writes "GET,HEAD" for every GET route; where HEAD is refused it is not offered.
fn tidy_allow(mut response: Response, head: bool) -> Response {
    if response.extensions().get::<OwnRefusal>().is_none() {
        return response;
    }
    let allowed: Option<HeaderValue> = response
        .headers()
        .get(header::ALLOW)
        .and_then(|methods| methods.to_str().ok())
        .map(|methods| {
            methods
                .split(',')
                .map(str::trim)
                .filter(|method| head || *method != "HEAD")
                .collect::<Vec<_>>()
                .join(", ")
        })
        .and_then(|methods| methods.parse().ok());
    if let Some(allowed) = allowed {
        response.headers_mut().insert(header::ALLOW, allowed);
    }
    response
}

fn nothing_here() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not Found"}))).into_response()
}

/// Whether a Host header is a host and a port, and nothing that would lead a redirect elsewhere.
pub(super) fn is_host(text: &str) -> bool {
    static HOST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?xi)^ (?: [a-z0-9._~%!$&'()*+,;=-]+
                | \[ (?: ([a-f0-9]*:[a-f0-9.:]+) | (?-i:v)[a-f0-9]+\.[a-z0-9._~!$&'()*+,;=:-]+ ) \] )
            (?: :0*([0-9]*) )? $",
        )
        .expect("a valid pattern")
    });
    HOST.captures(text).is_some_and(|found| {
        found
            .get(1)
            .is_none_or(|ip| ip.as_str().parse::<Ipv6Addr>().is_ok())
            && !text.ends_with(':')
            && found
                .get(2)
                .is_none_or(|port| port.is_empty() || port.as_str().parse::<u16>().is_ok())
    })
}

/// A path that has a route with or without a final slash redirects there; `known` answers 404 only without one.
async fn not_found(known: Router, request: Request) -> Response {
    let (parts, _) = request.into_parts();
    let path = parts.uri.path();
    let other = match path.strip_suffix('/') {
        Some(_) => path.trim_end_matches('/').to_owned(),
        None => format!("{path}/"),
    };
    if other.is_empty() || is_websocket_only(&other) {
        return nothing_here();
    }
    let Ok(probe) = Request::get(&other).body(Body::empty()) else {
        return nothing_here();
    };
    let Ok(found) = known.oneshot(probe).await;
    if found.status() == StatusCode::NOT_FOUND {
        return nothing_here();
    }
    let query = parts
        .uri
        .query()
        .filter(|query| !query.is_empty())
        .map(|query| format!("?{query}"))
        .unwrap_or_default();
    let place = format!("{}{other}{query}", ops::base_url(&parts));
    let location = crate::auth::quote(&place, ":/%#?=@[]!$&'()*+,;");
    (
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response()
}

// ---- serving ---------------------------------------------------------------------------------

struct Options {
    /// Between two websocket pings, and how long a browser has to answer one.
    ping: (Duration, Duration),
    /// How long open requests have to finish on stop.
    grace: Duration,
    /// Who may connect at all; None lets the gates decide.
    guard: Option<PeerGuard>,
}

impl Options {
    fn of(app: &Arc<App>) -> Options {
        let portal = toml_section(app, "portal");
        let seconds = |key: &str| {
            let set = portal["terminal"][key].as_u64().filter(|s| *s > 0);
            Duration::from_secs(set.unwrap_or(20))
        };
        let grace = toml_section(app, "agent_pipe")
            .get("shutdown_grace_s")
            .and_then(py::float)
            .filter(|s| *s > 0.0)
            .and_then(|s| Duration::try_from_secs_f64(s).ok());
        Options {
            ping: (seconds("ws_ping_interval_s"), seconds("ws_ping_timeout_s")),
            grace: grace.unwrap_or(Duration::from_secs(20)),
            guard: None,
        }
    }
}

/// What every connection shares. `serve` knows that all work is done when the last copy is gone.
struct Serving {
    router: Router,
    options: Options,
    /// True once the server stops: finish what is open, take nothing new.
    halted: watch::Receiver<bool>,
    /// True once it has waited long enough.
    killed: watch::Receiver<bool>,
    _busy: mpsc::Sender<()>,
}

impl Serving {
    /// A task the stop waits for, and ends when its time is over.
    fn spawn<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl Future<Output = T> + Send + 'static,
    ) -> tokio::task::JoinHandle<Option<T>> {
        let serving = self.clone();
        tokio::spawn(async move {
            let mut killed = serving.killed.clone();
            tokio::select! {
                _ = killed.wait_for(|over| *over) => None,
                done = work => Some(done),
            }
        })
    }
}

/// Serves until `stop` answers, then drains: no new connections, idle ones close, websockets end with 1012 and open
/// requests get `options.grace`.
async fn serve(
    router: Router,
    listeners: Vec<Listener>,
    options: Options,
    stop: oneshot::Receiver<()>,
) {
    let (halt, halted) = watch::channel(false);
    let (kill, killed) = watch::channel(false);
    let (busy, mut idle) = mpsc::channel(1);
    let grace = options.grace;
    let serving = Arc::new(Serving {
        router,
        options,
        halted,
        killed,
        _busy: busy,
    });
    for listener in listeners {
        tokio::spawn(accept(listener, serving.clone()));
    }
    drop(serving);
    let _ = stop.await;
    crate::info!("Shutting down");
    let _ = halt.send(true);
    if timeout(grace, idle.recv()).await.is_err() {
        crate::error!("Cancelling the requests still running, timeout graceful shutdown exceeded");
        let _ = kill.send(true);
        idle.recv().await;
    }
}

async fn accept(listener: Listener, serving: Arc<Serving>) {
    let mut halted = serving.halted.clone();
    loop {
        let accepted = tokio::select! {
            _ = halted.wait_for(|stop| *stop) => return,
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((stream, scope)) => {
                let refused = match (&serving.options.guard, &stream) {
                    (None, _) => false,
                    (Some(guard), Stream::Unix(stream)) => !guard.admits(stream),
                    (Some(_), Stream::Tcp(_)) => true,
                };
                if !refused {
                    serving.spawn(connection(stream, scope, serving.clone()));
                }
            }
            // The caller left before it was accepted.
            Err(why) if why.kind() == io::ErrorKind::ConnectionAborted => {}
            Err(why) => {
                crate::error!("cannot accept a connection: {why}");
                sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn connection(stream: Stream, mut scope: Scope, serving: Arc<Serving>) {
    let (cut, is_cut) = watch::channel(false);
    let cut = Arc::new(cut);
    scope.cut = Some(cut.clone());
    let (open, mut gone) = oneshot::channel::<Infallible>();
    let wire = Arc::new(Wire::new(stream));
    let io = Io {
        wire: wire.clone(),
        cut: is_cut,
        heads: Heads::default(),
        _open: open,
    };
    // `Io` has the only receiver but this one, which ends with this task: right after `Io` itself.
    let mut is_cut = cut.subscribe();
    let service = hyper::service::service_fn(|request| {
        answer(&serving, scope.clone(), wire.clone(), request).map(Ok::<_, Infallible>)
    });
    let mut halted = serving.halted.clone();
    {
        let mut http = pin!(hyper::server::conn::http1::Builder::new()
            .timer(hyper_util::rt::TokioTimer::new())
            .header_read_timeout(KEEP_ALIVE)
            .max_header_size(HEAD_BYTES)
            .max_headers(HEADERS)
            .serve_connection(hyper_util::rt::TokioIo::new(io), service)
            .with_upgrades());
        let mut stopping = false;
        loop {
            tokio::select! {
                _ = &mut http => break,
                _ = is_cut.wait_for(|cut| *cut) => return wire.shut(Shutdown::Both),
                _ = halted.wait_for(|stop| *stop), if !stopping => {
                    stopping = true;
                    http.as_mut().graceful_shutdown();
                }
            }
        }
    }
    if !wire.is_websocket() {
        return;
    }
    let (code, reason) = tokio::select! {
        _ = &mut gone => return,
        _ = is_cut.wait_for(|cut| *cut) => (1008u16, ""),
        _ = halted.wait_for(|stop| *stop) => (1012, ""),
        () = wire.silent(serving.options.ping) => (1011, "keepalive ping timeout"),
    };
    wire.close(code, reason).await;
    // The handler sees its connection end and finishes.
    let _ = gone.await;
}

/// Begins the request before it returns: when the client left right behind its request, the HTTP library drops what this
/// gives without ever polling it.
fn answer(
    serving: &Arc<Serving>,
    mut scope: Scope,
    wire: Arc<Wire>,
    request: hyper::Request<hyper::body::Incoming>,
) -> BoxFuture<'static, Response> {
    let websocket = is_websocket(request.headers());
    let request = match accepted(request, &mut scope, websocket) {
        Ok(request) => request,
        Err(refusal) => return ready(*refusal).boxed(),
    };
    let abandon = ctx::Abandon::new();
    let router = serving.router.clone();
    let work = ctx::scope({
        let abandon = abandon.clone();
        async move {
            ctx::set(abandon);
            router.oneshot(request).await
        }
    });
    let work = AssertUnwindSafe(work).catch_unwind();
    let answered = if websocket {
        work.map(Result::ok).boxed()
    } else {
        // The handler finishes what it began, also for a client that left, unless it is in work that ends with it.
        let (client, left) = oneshot::channel::<Infallible>();
        let run = serving.spawn(async move {
            tokio::select! {
                done = work => done.ok(),
                () = async { let _ = left.await; abandon.wanted().await } => None,
            }
        });
        async move {
            let _client = client;
            run.await.ok().flatten().flatten()
        }
        .boxed()
    };
    async move {
        let Some(Ok(mut response)) = answered.await else {
            crate::error!("a request handler failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response();
        };
        if response.status() == StatusCode::SWITCHING_PROTOCOLS {
            wire.upgraded();
        } else if websocket {
            let headers = response.headers_mut();
            headers.insert(header::CONNECTION, HeaderValue::from_static("close"));
            headers
                .entry(header::CONTENT_TYPE)
                .or_insert(HeaderValue::from_static("text/plain"));
        }
        response
    }
    .boxed()
}

/// The request as the gates and routes get it, or the refusal of one that the Python does not take.
fn accepted(
    request: hyper::Request<hyper::body::Incoming>,
    scope: &mut Scope,
    websocket: bool,
) -> Result<Request, Box<Response>> {
    let refused = || {
        let close = [(header::CONNECTION, "close")];
        let why = "Invalid HTTP request received.";
        Box::new((StatusCode::BAD_REQUEST, close, why).into_response())
    };
    let mut hosts = request.headers().get_all(header::HOST).iter();
    if hosts.next().is_none() && request.version() == Version::HTTP_11
        || hosts.next().is_some()
        || !is_plainly_framed(request.headers())
    {
        return Err(refused());
    }
    let (path, query) = (request.uri().path(), request.uri().query());
    if !path.is_ascii() || !query.unwrap_or_default().is_ascii() {
        return Err(refused());
    }
    if let Some(refusal) = websocket.then(|| refuse_handshake(&request)).flatten() {
        return Err(Box::new(refusal));
    }
    let mut request = request.map(Body::new);
    // Before any gate, so that none sees another path than the routes do.
    match respelled(request.uri()) {
        Ok(None) => {}
        Ok(Some(uri)) => scope.sent_uri = Some(std::mem::replace(request.uri_mut(), uri)),
        Err(_) => return Err(refused()),
    }
    if websocket {
        scope.scheme = "ws".into();
        // axum reads the first of several headers.
        let upgrade = HeaderValue::from_static("Upgrade");
        request.headers_mut().insert(header::CONNECTION, upgrade);
    }
    request.extensions_mut().insert(scope.clone());
    Ok(request)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        routing::{
            agentreg::AgentRegistry,
            swarm::{respond_agent_dag, SwarmTurn},
        },
        scheduler::{sched::tests::rows, vram::dispatch_priority},
        vram_scheduler::{admit, DispatchKnobs},
    };
    use axum::{
        extract::{ws, WebSocketUpgrade},
        routing::{any, post, put},
    };
    use futures_util::{SinkExt, StreamExt};
    use regex::Regex;
    use serde_json::Value;
    use std::{
        collections::{BTreeMap, BTreeSet},
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, Ordering::SeqCst},
            Mutex,
        },
    };
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        net::{TcpStream, UnixStream},
        time::Instant,
    };
    use tokio_tungstenite::{client_async, tungstenite::Message, WebSocketStream};

    const NOT_FOUND: &str = r#"{"detail":"Not Found"}"#;
    const REFUSED: &str = r#"{"detail":"Method Not Allowed"}"#;

    fn ms(time: u64) -> Duration {
        Duration::from_millis(time)
    }

    async fn stub_socket(upgrade: WebSocketUpgrade) -> Response {
        upgrade.on_upgrade(|mut socket| async move {
            while let Some(Ok(message)) = socket.recv().await {
                if matches!(message, ws::Message::Text(_)) && socket.send(message).await.is_err() {
                    return;
                }
            }
        })
    }

    fn stub_routes() -> Router<Arc<App>> {
        let pins = get(|| async { "" }).merge(put(|| async { "" }));
        documentation()
            .route("/health", get(|| async { "ok" }))
            .route("/v1/models", get(|| async { "models" }))
            .route("/v1/dispatch", post(|| async { "done" }))
            .route("/sw.js", get(|| async { "" }))
            .route("/portal/dock-pins", pins)
            .route("/portal/proxy/{port}/{*path}", any(|| async { "proxied" }))
            .route("/v1/events/ws", get(stub_socket))
    }

    /// Stands in for the HTTP gates and lets nothing through.
    fn shut(router: Router) -> Router {
        router.layer(from_fn(|_: Request, _: Next| async {
            StatusCode::UNAUTHORIZED
        }))
    }

    async fn ask(router: &Router, request: Request) -> (u16, HeaderMap, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        (parts.status.as_u16(), parts.headers, text)
    }

    /// As `answer` hands it on: the path is decoded. UPGRADE is a GET that asks for a websocket.
    fn request(method: &str, path: &str) -> Request {
        let scope = Scope {
            scheme: "https".into(),
            ..Scope::default()
        };
        let uri = path.parse().unwrap();
        let uri = respelled(&uri).unwrap().unwrap_or(uri);
        let request = Request::builder().uri(uri).header("host", "localhost");
        let request = match method {
            "UPGRADE" => request
                .header("connection", "keep-alive, Upgrade")
                .header("upgrade", "WebSocket"),
            _ => request.method(method),
        };
        request.extension(scope).body(Body::empty()).unwrap()
    }

    /// Method and path of every route in a router.
    async fn routes_of(router: Router<Arc<App>>) -> Vec<(String, String)> {
        let quoted = Regex::new(r#"RouteId\(\d+\): "([^"]+)""#).unwrap();
        let text = format!("{router:?}");
        let text = text.split("fallback_router").next().unwrap();
        let paths = quoted.captures_iter(text).map(|found| found[1].to_owned());
        let paths: BTreeSet<String> = paths.collect();
        assert!(!paths.is_empty(), "no routes in {text}");
        let router: Router = router.with_state(App::for_test("", &[]));
        let mut all = Vec::new();
        for path in paths {
            // A websocket is opened with GET, whatever methods its handler is registered for.
            if is_websocket_only(&path) {
                all.push(("GET".to_owned(), path));
                continue;
            }
            let (status, headers, _) = ask(&router, request("XPROBE", &filled(&path, "1"))).await;
            assert_eq!(status, 405, "{path} takes any method: name them");
            for method in headers["allow"].to_str().unwrap().split(',') {
                all.push((method.trim().to_owned(), path.clone()));
            }
        }
        all
    }

    /// The path with this in place of every parameter.
    fn filled(path: &str, with: &str) -> String {
        let parameter = Regex::new(r"\{[^}]+\}").unwrap();
        parameter.replace_all(path, with).into_owned()
    }

    /// What the Python application serves: its generated description, and what that leaves out.
    fn python_routes() -> BTreeSet<(String, String)> {
        let described: Value = serde_json::from_str(include_str!("run/openapi.json")).unwrap();
        let mut all = BTreeSet::new();
        for (path, methods) in described["paths"].as_object().unwrap() {
            for method in methods.as_object().unwrap().keys() {
                all.insert((method.to_uppercase(), path.clone()));
            }
        }
        for path in
            "/openapi.json /docs /docs/oauth2-redirect /redoc /portal/term/{port} /v1/events/ws"
                .split(' ')
        {
            all.insert(("GET".into(), path.into()));
        }
        all
    }

    #[tokio::test]
    async fn every_route_and_gate_answers_as_in_the_python() {
        // The server starts with the configuration of the image, and not with a wrong one.
        let shipped = "/../../../usr/share/mios/mios.toml";
        let shipped = env!("CARGO_MANIFEST_DIR").to_owned() + shipped;
        let app = App::for_test(&std::fs::read_to_string(shipped).unwrap(), &[]);
        assert_eq!(prepare(&app), Ok(()), "the shipped mios.toml");
        for (toml, why) in [
            ("", "error: ports.agent_pipe is missing or not a valid TCP port\n  --> mios.toml [ports].agent_pipe\n  help: set [ports].agent_pipe in mios.toml or export MIOS_PORTS_AGENT_PIPE"),
            (
                "[ports]\nagent_pipe = 1\npgvector = 2\n[psi]\nthrottle_status = 'x'",
                "[psi].throttle_status is not a whole number",
            ),
        ] {
            assert_eq!(
                prepare(&App::for_test(toml, &[])),
                Err(why.into()),
                "{toml}"
            );
        }

        // Each route of the Python has one router here, and no router has another.
        let python = python_routes();
        assert_eq!(python.len(), 156);
        let mut missing: BTreeSet<_> = python
            .iter()
            .map(|(method, path)| (method.clone(), filled(path, "{}")))
            .collect();
        let mut served = BTreeMap::new();
        for (name, router) in ROUTERS {
            for (method, path) in routes_of(router()).await {
                // axum answers HEAD on every GET route; `head_rules` refuses it where the Python does.
                // Python's {path:path} may be empty, which takes a second route here.
                if method == "HEAD" && !is_proxied(&path)
                    || path.starts_with("/portal/proxy/") && path.ends_with("}/")
                {
                    continue;
                }
                let route = (method, filled(&path, "{}"));
                let other = served.insert(route.clone(), name);
                assert_eq!(other, None, "{name} serves {route:?} too");
                assert!(
                    missing.remove(&route),
                    "{route:?} of {name} is not in the Python"
                );
            }
        }
        assert_eq!(missing, BTreeSet::new());

        let gated = App::for_test(
            "[security]\napi_require_auth = true\nallowlist_hosts = ['localhost']\n[ports]\nagent_pipe = 1\npgvector = 2",
            &[],
        );
        let routers = [
            ("real", application(&app, routes(), |router| router)),
            ("open", application(&app, stub_routes(), |router| router)),
            ("shut", application(&app, stub_routes(), shut)),
            (
                "gated",
                application(&gated, stub_routes(), |router| gates(&gated, router)),
            ),
        ];
        let router = |name| &routers.iter().find(|(known, _)| *known == name).unwrap().1;

        // Every route with its final slash added or taken away.
        for (_, path) in &python {
            let path = filled(path, "1");
            let other = format!("{path}/");
            // "//" is no other spelling of "/", and a proxied path keeps its slash.
            if path == "/" || is_proxied(&other) {
                continue;
            }
            let (status, headers, text) = ask(router("real"), request("GET", &other)).await;
            if is_websocket_only(&path) {
                assert_eq!((status, &*text), (404, NOT_FOUND), "{other}");
            } else {
                assert_eq!(status, 307, "{other}");
                assert_eq!(headers["location"], format!("https://localhost{path}"));
            }
        }

        // Taken from the Python application, except that it names only the first of two routes in Allow.
        // BAR is "|", and "?" a body that does not matter.
        for row in rows(
            "real  | GET     | //                       | 404 | content-type | application/json | NOT_FOUND
             real  | GET     | /passport/nope           | 404 | content-type | application/json | NOT_FOUND
             real  | GET     | /passport/verify         | 405 | allow        | POST             | REFUSED
             real  | POST    | /passport/public-key     | 405 | allow        | GET              | REFUSED
             open  | GET     | /nope                    | 404 | content-type | application/json | NOT_FOUND
             open  | GET     | /v1//models              | 404 | content-type | application/json | NOT_FOUND
             open  | GET     | /v1/events/ws            | 404 | content-type | application/json | NOT_FOUND
             open  | GET     | /v1/events/ws/           | 404 | content-type | application/json | NOT_FOUND
             open  | GET     | /health/                 | 307 | location     | https://localhost/health |
             open  | GET     | /portal/dock-pins/?a=1   | 307 | location     | https://localhost/portal/dock-pins?a=1 |
             open  | GET     | /health/?q=aBAR%20^      | 307 | location     | https://localhost/health?q=a%7C%20%5E |
             open  | GET     | /health/?                | 307 | location     | https://localhost/health |
             open  | POST    | /v1/dispatch/?           | 307 | location     | https://localhost/v1/dispatch |
             open  | DELETE  | /v1/models               | 405 | allow        | GET              | REFUSED
             open  | OPTIONS | /v1/models               | 405 | allow        | GET              | REFUSED
             open  | HEAD    | /v1/models               | 405 | allow        | GET              | ?
             open  | GET     | /v1/dispatch             | 405 | allow        | POST             | REFUSED
             open  | DELETE  | /portal/dock-pins        | 405 | allow        | GET, PUT         | REFUSED
             open  | HEAD    | /portal/dock-pins        | 405 | allow        | GET, PUT         | ?
             open  | PUT     | /openapi.json            | 405 | allow        | GET, HEAD        | REFUSED
             open  | GET     | /v1/models               | 200 | content-type | text/plain; charset=utf-8 | models
             open  | HEAD    | /docs                    | 200 | content-type | text/html; charset=utf-8  | ?
             open  | HEAD    | /portal/proxy/80/x       | 200 | content-type | text/plain; charset=utf-8 | ?
             open  | GET     | /v1%2fmodels             | 200 |              |                  | models
             open  | GET     | /%76%31/model%73?a=%41   | 200 |              |                  | models
             open  | GET     | /%761%2fnothing          | 404 |              |                  | NOT_FOUND
             open  | GET     | /healt%68                | 200 |              |                  | ok
             open  | GET     | /healt%68/               | 307 | location     | https://localhost/health |
             open  | GET     | /healt%2568              | 404 |              |                  | NOT_FOUND
             gated | GET     | /v1%2fmodels             | 200 |              |                  | models
             gated | GET     | /%76%31/model%73?a=%41   | 200 |              |                  | models
             gated | GET     | /%761%2fnothing          | 401 |              |                  | ?
             gated | GET     | /healt%68                | 200 |              |                  | ok
             gated | GET     | /healt%68/               | 307 | location     | https://localhost/health |
             gated | GET     | /healt%2568              | 404 |              |                  | NOT_FOUND
             shut  | GET     | /v1/models               | 401 |              |                  |
             shut  | UPGRADE | /v1/models               | 403 |              |                  |
             shut  | UPGRADE | /v1/dispatch             | 403 |              |                  |
             shut  | UPGRADE | /nope                    | 403 |              |                  |
             shut  | UPGRADE | /portal/proxy/80         | 403 |              |                  |
             shut  | UPGRADE | /openapi.json            | 403 |              |                  |
             shut  | UPGRADE | /portal/proxy/80/x       | 200 |              |                  | proxied
             shut  | UPGRADE | /v1/events/ws            | 400 |              |                  | ?",
        ) {
            let [name, method, path, status, header, value, body] = row;
            let request = request(method, &path.replace("BAR", "|"));
            let (got, headers, text) = ask(router(name), request).await;
            assert_eq!(got.to_string(), status, "{row:?}");
            if !header.is_empty() {
                assert_eq!(headers[header], value, "{row:?}");
            }
            match body {
                "?" => {}
                "NOT_FOUND" => assert_eq!(text, NOT_FOUND, "{row:?}"),
                "REFUSED" => assert_eq!(text, REFUSED, "{row:?}"),
                _ => assert_eq!(text, body, "{row:?}"),
            }
        }
        let (_, headers, text) = ask(router("open"), request("GET", "/openapi.json")).await;
        assert_eq!(headers["content-type"], "application/json");
        let described: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(described["info"]["title"], "MiOS Agent Pipe");

        // Host ("-" for none), the address reached and the scheme, and where the Python sends them.
        for row in rows(
            "-             |                | http  |
             -             | 127.0.0.1:8700 | http  | http://127.0.0.1:8700
             -             | 127.0.0.1:443  | https | https://127.0.0.1
             -             | [::1]:80       | http  | http://[::1]
             -             | [::1]:443      | http  | http://[::1]:443
             A.b:08700     |                | http  | http://A.b:08700
             [fd7a::1]:1   |                | http  | http://[fd7a::1]:1
             10.0.0.1/x    | 127.0.0.1:1    | http  | http://127.0.0.1:1
             x@10.0.0.1    | 127.0.0.1:1    | http  | http://127.0.0.1:1
             10.0.0.1:65536 | 127.0.0.1:1   | http  | http://127.0.0.1:1
             10.0.0.1:     | 127.0.0.1:1    | http  | http://127.0.0.1:1
             [1::2::3]     |                | http  |
                           |                | http  |",
        ) {
            let [host, server, scheme, want] = row;
            let mut request = request("GET", "/portal/desktop/?a=1");
            request.headers_mut().insert("host", host.parse().unwrap());
            if host == "-" {
                request.headers_mut().remove("host");
            }
            let scope = request.extensions_mut().get_mut::<Scope>().unwrap();
            scope.server = server.parse().ok();
            scope.scheme = scheme.into();
            let (status, headers, _) = ask(router("real"), request).await;
            assert_eq!(status, 307, "{row:?}");
            assert_eq!(
                headers["location"],
                format!("{want}/portal/desktop?a=1"),
                "{row:?}"
            );
        }

        // The refusals of the real gates name who refused first.
        let strange = Scope {
            is_unix_socket: true,
            peercred: Some((1, 4242, 4242)),
            ..Scope::default()
        };
        for (host, scope, kind) in [
            ("evil.example", Scope::default(), "host_guard"),
            ("evil.example", strange, "peercred_auth_error"),
            ("127.0.0.1", Scope::default(), "invalid_request_error"),
        ] {
            let mut request = request("GET", "/v1/dispatch");
            request.headers_mut().insert("host", host.parse().unwrap());
            request.extensions_mut().insert(scope);
            let (_, _, text) = ask(router("gated"), request).await;
            let answer: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(answer["error"]["type"], kind, "{host}");
        }

        // A handler learns the client the gates found.
        let who = |client: Option<axum::Extension<ConnectInfo<SocketAddr>>>| async move {
            client.map_or("nobody".into(), |client| client.0 .0.ip().to_string())
        };
        let who = application(&app, Router::new().route("/who", get(who)), |router| router);
        for (client, seen) in [
            ("100.64.0.9", "100.64.0.9"),
            ("fd7a::1", "fd7a::1"),
            ("", "nobody"),
        ] {
            let mut request = request("GET", "/who");
            request.extensions_mut().get_mut::<Scope>().unwrap().client = client.into();
            assert_eq!(ask(&who, request).await.2, seen);
        }

        only_the_sign_in_pages_answer_a_stranger(&python).await;
    }

    /// The image's configuration with these values changed.
    fn shipped_with(changes: &str, env: &[(&str, &str)]) -> Arc<App> {
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped = std::fs::read_to_string(shipped).unwrap();
        let mut table: toml::Table = shipped.parse().unwrap();
        fn change(table: &mut toml::Table, changes: toml::Table) {
            for (name, changed) in changes {
                match (table.get_mut(&name), changed) {
                    (Some(toml::Value::Table(old)), toml::Value::Table(new)) => change(old, new),
                    (_, changed) => drop(table.insert(name, changed)),
                }
            }
        }
        change(&mut table, changes.parse().unwrap());
        App::for_test(&table.to_string(), env)
    }

    /// The assembled server, asked from other machines.
    async fn only_the_sign_in_pages_answer_a_stranger(python: &BTreeSet<(String, String)>) {
        let folder = tempfile::tempdir().unwrap();
        let tailscaled = authn::tests::tailscaled(folder.path());
        let silent = folder.path().join("silent.sock");
        let unasked = std::os::unix::net::UnixListener::bind(&silent).unwrap();
        unasked.set_nonblocking(true).unwrap();
        let keys = folder.path().join("keys.json");
        let known =
            json!({"keys": {"planted-caller-key": {"principal": "ci-runner", "scope": "full"}}});
        std::fs::write(&keys, known.to_string()).unwrap();
        let server = |accept: &[&str], tailscaled: &str| {
            let changes = format!(
                "[psi]\nenable = false\n[security]\noffbox_accept = {accept:?}\ntailscaled_socket = {tailscaled:?}\n\
                 tailnet_allow_users = ['owner@example.com']\ntailnet_allow_tags = ['tag:mios-admin']"
            );
            let keys = [("MIOS_CALLER_KEYS_PATH", keys.to_str().unwrap())];
            let (router, options) = guarded(&shipped_with(&changes, &keys), false);
            assert_eq!(
                options.guard, None,
                "the gates decide who the owner's Portal answers"
            );
            router
        };
        let both = ["caller_key", "whois"];
        let servers = [
            ("both", server(&both, &tailscaled)),
            ("whois", server(&both[1..], &tailscaled)),
            ("key", server(&both[..1], &tailscaled)),
            ("silent", server(&both, silent.to_str().unwrap())),
        ];
        // On the tailnet's listener: "proxy" is a program here that is not tailscaled, else the caller's own address.
        let from = |client: &str, method: &str, path: &str| {
            let mut request = request(method, path);
            let headers = request.headers_mut();
            headers.insert("host", HeaderValue::from_static("portal.tail0000.ts.net"));
            if client == "proxy" {
                headers.insert("x-forwarded-for", HeaderValue::from_static("100.64.0.9"));
            }
            let (here, peer) = match client {
                "proxy" => ("127.0.0.1:8730", "127.0.0.1:1".to_owned()),
                _ => ("100.64.0.1:8730", format!("{client}:40000")),
            };
            let scope = request.extensions_mut().get_mut::<Scope>().unwrap();
            (scope.server, scope.peer) = (here.parse().ok(), peer.parse().ok());
            scope.cut = Some(Arc::new(watch::channel(false).0));
            request
        };

        for path in
            "/portal/term/{port} /portal/terminal/{port} /v1/dispatch /v1/mcp/dispatch /skills/run"
                .split(' ')
        {
            let known = python.iter().any(|(_, other)| other == path);
            assert!(known, "{path} is among the routes asked");
        }
        let mut open = BTreeSet::new();
        for (method, path) in python {
            let path = filled(path, "1");
            if auth::SIGN_IN_PATHS.contains(&&*path) {
                open.insert(path);
                continue;
            }
            // Whatever the server accepts from other machines.
            for (accepts, server) in &servers[..3] {
                for client in ["proxy", "100.64.0.10"] {
                    if !is_websocket_only(&path) {
                        let (status, _, text) = ask(server, from(client, method, &path)).await;
                        let refused = r#"{"error":"sign in to the MiOS Portal first"}"#;
                        let got = (status, &*text);
                        assert_eq!(got, (401, refused), "{accepts}, {client}: {method} {path}");
                    }
                    let status = ask(server, from(client, "UPGRADE", &path)).await.0;
                    assert_eq!(status, 403, "{accepts}, {client}: websocket {path}");
                }
            }
        }
        assert_eq!(open, auth::SIGN_IN_PATHS.map(String::from).into());

        // What the server accepts, who asks, for what, with which header, and the status.
        for row in rows(
            "both   | proxy        | GET     | /dci/schema      | authorization: Bearer planted-caller-key | 200
             both   | proxy        | GET     | /dci/schema      | authorization: Bearer not-a-caller-key   | 401
             both   | proxy        | UPGRADE | /portal/term/1   | authorization: Bearer not-a-caller-key   | 403
             both   | proxy        | POST    | /v1/mcp/dispatch | authorization: Bearer not-a-caller-key   | 401
             whois  | proxy        | GET     | /dci/schema      | authorization: Bearer planted-caller-key | 401
             key    | proxy        | GET     | /dci/schema      | authorization: Bearer planted-caller-key | 200
             silent | proxy        | GET     | /dci/schema      | tailscale-user-login: owner@example.com  | 401
             both   | 100.64.0.9   | GET     | /dci/schema      |                                          | 200
             both   | 100.64.0.10  | GET     | /dci/schema      |                                          | 401
             both   | 100.64.0.11  | GET     | /dci/schema      |                                          | 200
             both   | 100.64.0.12  | GET     | /dci/schema      |                                          | 401
             both   | 100.64.0.99  | GET     | /dci/schema      |                                          | 401
             both   | 100.64.0.10  | GET     | /dci/schema      | tailscale-user-login: owner@example.com  | 401
             both   | 100.64.0.9   | GET     | /dci/schema      | origin: https://evil.example             | 401
             both   | 100.64.0.9   | GET     | /dci/schema      | host: rebound.example                    | 401
             whois  | 100.64.0.9   | GET     | /dci/schema      |                                          | 200
             key    | 100.64.0.9   | GET     | /dci/schema      |                                          | 401",
        ) {
            let [name, client, method, path, header, status] = row;
            let mut request = from(client, method, path);
            if let Some((name, value)) = header.split_once(": ") {
                let name = header::HeaderName::try_from(name).unwrap();
                request.headers_mut().insert(name, value.parse().unwrap());
            }
            let router = &servers.iter().find(|(known, _)| *known == name).unwrap().1;
            let (got, _, text) = ask(router, request).await;
            assert_eq!(got.to_string(), status, "{row:?}: {text}");
        }
        let asked = unasked.accept().map(|_| "asked").map_err(|e| e.kind());
        assert_eq!(asked, Err(io::ErrorKind::WouldBlock), "a name in a header");
    }

    // ---- serving ----

    struct Running {
        address: SocketAddr,
        socket: PathBuf,
        stop: Option<oneshot::Sender<()>>,
        served: tokio::task::JoinHandle<()>,
        _dir: tempfile::TempDir,
    }

    impl Running {
        async fn new(router: Router, change: impl FnOnce(&mut Options)) -> Running {
            let mut options = Options {
                ping: (Duration::from_secs(20), Duration::from_secs(20)),
                grace: Duration::from_secs(20),
                guard: None,
            };
            change(&mut options);
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("run/agent-pipe.sock");
            let (listeners, own) = listen("127.0.0.1", 0, &socket).await.unwrap();
            let Listener::Tcp(tcp) = &listeners[0] else {
                panic!("TCP comes first")
            };
            let address = tcp.local_addr().unwrap();
            let (stop, stopped) = oneshot::channel();
            let served = tokio::spawn(async move {
                serve(router, listeners, options, stopped).await;
                drop(own);
            });
            Running {
                address,
                socket,
                stop: Some(stop),
                served,
                _dir: dir,
            }
        }

        async fn stop(mut self) -> Duration {
            let began = Instant::now();
            self.stop.take().unwrap().send(()).unwrap();
            let served = timeout(Duration::from_secs(10), self.served).await;
            served.unwrap().unwrap();
            assert!(!self.socket.exists());
            began.elapsed()
        }

        async fn connect(&self, text: &str) -> TcpStream {
            let mut stream = TcpStream::connect(self.address).await.unwrap();
            stream.write_all(text.as_bytes()).await.unwrap();
            stream
        }

        async fn websocket(&self) -> WebSocketStream<TcpStream> {
            let stream = self.connect("").await;
            let url = format!("ws://{}/ws", self.address);
            client_async(url, stream).await.unwrap().0
        }
    }

    /// Everything the server sends after `text`, until it ends the connection.
    async fn exchange(mut stream: impl AsyncRead + AsyncWrite + Unpin, text: &str) -> String {
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut answer = String::new();
        let whole = timeout(Duration::from_secs(10), stream.read_to_string(&mut answer)).await;
        whole.unwrap().unwrap();
        answer
    }

    /// The close code a websocket ends with.
    async fn ending(socket: &mut WebSocketStream<TcpStream>) -> u16 {
        loop {
            match timeout(Duration::from_secs(10), socket.next())
                .await
                .unwrap()
            {
                Some(Ok(Message::Close(Some(frame)))) => return frame.code.into(),
                Some(Ok(_)) => {}
                other => panic!("no close frame: {other:?}"),
            }
        }
    }

    async fn until(done: impl Fn() -> bool) {
        let waited = timeout(Duration::from_secs(10), async {
            while !done() {
                sleep(ms(5)).await;
            }
        });
        waited.await.unwrap();
    }

    #[tokio::test]
    async fn connections_are_read_kept_and_ended_as_in_the_python() {
        let who = |request: Request| async move {
            let (parts, _) = request.into_parts();
            let scope = auth::scope(&parts);
            Json(
                json!({"unix": scope.is_unix_socket, "tailnet": scope.tailnet, "client": scope.client,
                "port": scope.server.map(|s| s.port()), "peer": scope.peer.is_some(),
                "uid": scope.peercred.map(|p| p.1), "gid": scope.peercred.map(|p| p.2), "pid": scope.peercred.map(|p| p.0)}),
            )
        };
        let at = |request: Request| async move {
            let sent = request.extensions().get::<Scope>();
            let sent = sent.and_then(|scope| scope.sent_uri.as_ref());
            let sent = sent.map(|uri| format!(" sent {uri}"));
            format!("{}{}", request.uri(), sent.unwrap_or_default())
        };
        let size = |body: axum::body::Bytes| async move { body.len().to_string() };
        let broken = || async {
            if true {
                panic!("broken")
            }
        };
        let router = Router::new()
            .route("/at/{*path}", get(at))
            .route("/who", get(who))
            .route("/size", post(size))
            .route("/broken", get(broken))
            .layer(DefaultBodyLimit::disable());
        let plain = Running::new(router, |_| {}).await;
        // A websocket passes no gate, so only a whole handshake may count as one.
        let app = App::for_test("", &[]);
        let shut = Running::new(application(&app, stub_routes(), shut), |_| {}).await;

        let mode = std::fs::metadata(&plain.socket).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o666);

        // SAFETY: both only return a number.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let tcp = json!({"unix": false, "tailnet": false, "client": "127.0.0.1",
            "port": plain.address.port(), "peer": true, "uid": null, "gid": null, "pid": null});
        let unix = json!({"unix": true, "tailnet": false, "client": "", "port": null, "peer": false,
            "uid": uid, "gid": gid, "pid": std::process::id()});
        // A header for each word: one of these, or as it stands with "_" for a space.
        let word = |word: &str| match word {
            "HOST" => "Host: x\r\n".into(),
            "CLOSE" => "Host: x\r\nConnection: close\r\n".into(),
            "UPGRADE" => "Connection: Upgrade\r\nUpgrade: websocket\r\n".into(),
            "KEY" => "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n".into(),
            "VERSION" => "Sec-WebSocket-Version: 13\r\n".into(),
            "MANY" => "X-Many: 1\r\n".repeat(150) + "Cookie: " + &"x".repeat(20_000) + "\r\n",
            "NAMED" => (0..400).map(|i| format!("X-{i}: a\r\n")).collect(),
            "LONG" => format!("X-Long: {}\r\n", "x".repeat(HEAD_BYTES)),
            header => header.replace('_', " ") + "\r\n",
        };
        // Where, the request, its headers, the status and the body; without a body the connection may stay open.
        // Of two Connection headers the last counts for the gates; axum, which reads the first, opens the websocket all the same.
        for row in rows(
            r#"plain | GET /at%2Fa%20%e9/%252e?%2F | CLOSE | 200 | /at/a%20%EF%BF%BD/%252e?%2F sent /at%2Fa%20%e9/%252e?%2F
               plain | GET /at/a`b?q="c"<%0a    | CLOSE                | 200 | /at/a%60b?q=%22c%22%3C%0a
               plain | GET /at/é                | CLOSE                | 400 | Invalid HTTP request received.
               plain | GET /broken              | CLOSE                | 500 | Internal Server Error
               plain | POST /size               | CLOSE Content-Length:_3145728 | 200 | 3145728
               plain | GET /who                 | CLOSE                | 200 | TCP
               unix  | GET /who                 | CLOSE                | 200 | UNIX
               plain | GET /who                 |                      | 400 |
               plain | GET /who                 | Host:_a Host:_b      | 400 |
               plain | GET /who?a=é             | CLOSE                | 400 |
               plain | GET http://x/who         | CLOSE                | 404 |
               plain | GET /who?a={"b":"<c>"}   | CLOSE                | 200 |
               plain | GET /%77ho               | CLOSE                | 200 |
               plain | GET /who#                | CLOSE                | 404 |
               plain | EMPTY LINE, GET /who     | CLOSE                | 400 |
               plain | GET /who                 | CLOSE Transfer-Encoding:_gzip,_chunked | 400 |
               plain | GET /who                 | CLOSE Transfer-Encoding:_Chunked       | 200 |
               plain | GET /who                 | CLOSE MANY           | 200 |
               plain | GET /who                 | CLOSE NAMED          | 200 |
               plain | GET /who                 | HOST LONG            | 431 |
               shut  | GET /portal/proxy/80/x   | HOST UPGRADE KEY VERSION | 200 |
               shut  | POST /portal/proxy/80/x  | HOST UPGRADE KEY VERSION | 400 |
               shut  | DELETE /portal/proxy/80/x | HOST UPGRADE        | 400 |
               shut  | GET /portal/proxy/80/x   | HOST UPGRADE VERSION | 400 |
               shut  | GET /portal/proxy/80/x   | HOST UPGRADE Sec-WebSocket-Key:_abc VERSION | 400 |
               shut  | GET /portal/proxy/80/x   | HOST UPGRADE KEY     | 400 |
               shut  | GET /portal/proxy/80/x   | HOST Connection:_Upgrade Upgrade:_h2c,_websocket KEY VERSION | 401 |
               shut  | GET /portal/proxy/80/x   | HOST Upgrade:_h2c UPGRADE KEY | 426 |
               shut  | GET /portal/proxy/80/x   | HOST Connection:_Upgrade Connection:_keep-alive Upgrade:_websocket KEY VERSION | 401 |
               shut  | GET /v1/events/ws        | HOST Connection:_keep-alive UPGRADE KEY VERSION | 101 |"#,
        ) {
            let [server, line, words, status, body] = row;
            let headers: String = words.split_whitespace().map(word).collect();
            let line = line.replace("EMPTY LINE, ", "\r\n");
            let sent = if line.starts_with("POST /size") {
                "x".repeat(3 << 20)
            } else if line.starts_with('\r') || words.contains("Transfer") {
                "0\r\n\r\n".into()
            } else {
                String::new()
            };
            let text = format!("{line} HTTP/1.1\r\n{headers}\r\n{sent}");
            let start = format!("HTTP/1.1 {status}");
            if body.is_empty() {
                let server = if server == "shut" { &shut } else { &plain };
                let mut answer = [0; 12];
                let mut stream = server.connect(&text).await;
                stream.read_exact(&mut answer).await.unwrap();
                assert_eq!(String::from_utf8_lossy(&answer), start, "{row:?}");
                continue;
            }
            let answer = match server {
                "unix" => exchange(UnixStream::connect(&plain.socket).await.unwrap(), &text).await,
                _ => exchange(plain.connect("").await, &text).await,
            };
            let (head, got) = answer.split_once("\r\n\r\n").unwrap();
            assert_eq!(&head[..12], start, "{row:?}");
            let want = body.replace("TCP", &tcp.to_string());
            assert_eq!(got, want.replace("UNIX", &unix.to_string()), "{row:?}");
        }
        // A whole handshake to a path without a websocket is refused, and the client waits for the end of the connection.
        let headers = ["HOST", "UPGRADE", "KEY", "VERSION"].map(word).concat();
        let text = format!("GET /health HTTP/1.1\r\n{headers}\r\n");
        let answer = timeout(KEEP_ALIVE / 2, exchange(shut.connect("").await, &text)).await;
        let answer = answer.unwrap();
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        for header in ["connection: close", "content-type: text/plain"] {
            assert!(answer.lines().any(|line| line == header), "{answer}");
        }
        plain.stop().await;
        shut.stop().await;

        // Listeners that systemd opened serve alike.
        let dir = tempfile::tempdir().unwrap();
        let passed = (
            std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
            std::os::unix::net::UnixListener::bind(dir.path().join("s")).unwrap(),
        );
        let address = passed.0.local_addr().unwrap();
        let adopted = [passed.0.into(), passed.1.into()].map(|fd| Listener::adopt(fd).unwrap());
        let (stop, stopped) = oneshot::channel();
        let options = Options::of(&App::for_test("", &[]));
        let router = Router::new().route("/who", get(who));
        let served = tokio::spawn(serve(router, adopted.into(), options, stopped));
        let text = "GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let mut tcp = tcp;
        tcp["port"] = address.port().into();
        let by_tcp = exchange(TcpStream::connect(address).await.unwrap(), text).await;
        let by_unix = UnixStream::connect(dir.path().join("s")).await.unwrap();
        let by_unix = exchange(by_unix, text).await;
        for (what, answer, want) in [("TCP", by_tcp, tcp), ("unix", by_unix, unix)] {
            assert!(
                answer.starts_with("HTTP/1.1 200 "),
                "adopted {what}: {answer}"
            );
            let (_, got) = answer.split_once("\r\n\r\n").unwrap();
            assert_eq!(got, want.to_string(), "adopted {what}");
        }
        stop.send(()).unwrap();
        timeout(Duration::from_secs(10), served)
            .await
            .unwrap()
            .unwrap();

        // A guarded server reads nothing from strangers.
        for (allowed, expected) in [(uid, true), (uid + 1, false)] {
            let guard = PeerGuard {
                allowed_uids: [allowed].into(),
            };
            let router = Router::new().route("/", get(|| async { "in" }));
            let running = Running::new(router, |options| options.guard = Some(guard)).await;
            let mut unix = UnixStream::connect(&running.socket).await.unwrap();
            let _ = unix
                .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .await;
            let mut answer = Vec::new();
            let _ = unix.read_to_end(&mut answer).await;
            assert_eq!(answer.ends_with(b"\r\n\r\nin"), expected);
            assert_eq!(answer.is_empty(), !expected);
            let mut tcp = running.connect("").await;
            assert!(matches!(tcp.read(&mut [0; 1]).await, Ok(0) | Err(_)));
            running.stop().await;
        }

        // A person's whole Portal on its unix socket.
        let accounts = std::fs::read_to_string("/etc/passwd").unwrap();
        let mut accounts = accounts
            .lines()
            .map(|line| line.split(':').collect::<Vec<_>>());
        let own = accounts.find(|account| account[2] == uid.to_string());
        let name = own.unwrap()[0].to_owned();
        let changes =
            "psi.enable = false\ndesktop.portal.person = {enable = true, front_user = 'daemon'}";
        let app = shipped_with(changes, &[("MIOS_PORTAL_PERSON", "1")]);
        let (router, served) = guarded(&app, true);
        let guard = served.guard.expect("a person's Portal asks who connects");
        let allowed = [uid, portal_person::uid_of("daemon").unwrap()].into();
        assert_eq!(guard.allowed_uids, allowed, "the person and front_user");
        let running = Running::new(router, |options| options.guard = Some(guard)).await;
        let session = format!(r#"{{"signed_in": true, "user": "{name}", "admin": false}}"#);
        for (path, kind, part) in [
            ("/portal/session", "application/json", &*session),
            ("/", "text/html; charset=utf-8", "<html"),
        ] {
            let unix = UnixStream::connect(&running.socket).await.unwrap();
            let text = format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
            let answer = exchange(unix, &text).await;
            assert!(answer.starts_with("HTTP/1.1 200 "), "{path}: {answer}");
            let kind = format!("content-type: {kind}");
            assert!(answer.lines().any(|line| line == kind), "{path}: {answer}");
            let (_, body) = answer.split_once("\r\n\r\n").unwrap();
            let whole = path == "/" && body.contains(part) || body == part;
            assert!(whole, "{path}: {body}");
        }
        running.stop().await;

        // ---- how long work and connections last ----

        // Seconds between pings, for their answer, and of grace.
        for (toml, want) in [
            ("", (20.0, 20.0, 20.0)),
            (
                "agent_pipe.shutdown_grace_s = 2.5\nportal.terminal = {ws_ping_interval_s = 7, ws_ping_timeout_s = 9}",
                (7.0, 9.0, 2.5),
            ),
            (
                "agent_pipe.shutdown_grace_s = -1\nportal.terminal = {ws_ping_interval_s = 0, ws_ping_timeout_s = '9'}",
                (20.0, 20.0, 20.0),
            ),
        ] {
            let Options { ping, grace, .. } = Options::of(&App::for_test(toml, &[]));
            let got = (ping.0.as_secs_f64(), ping.1.as_secs_f64(), grace.as_secs_f64());
            assert_eq!(got, want, "{toml}");
        }

        // The settings of the scheduler reach the calls.
        let settings =
            "[dispatch]\nadmit_enable = true\nadmit_max_wait = 0.05\nadmit_load_ceil = LOAD\nnodes_research_only = true\n\
            vram_reclaim_idle = false\nlane_priority = 'gpu:9,cpu:6,igpu:2'\n";
        // Whether the pressure is critical, the highest load, and whether a call waits. No load is known, which
        // counts as 0.
        for (critical, load, waits) in [
            (false, "-1", true),
            (false, "1e9", false),
            (true, "1e9", true),
        ] {
            let toml = settings.replace("LOAD", load);
            let app = App::for_test(&toml, &[]);
            let knobs = app.part::<DispatchKnobs>();
            assert!(knobs.nodes_research_only && !knobs.vram_reclaim_idle);
            for (lane, priority) in [("gpu", 9.0), ("cpu", 6.0), ("igpu", 2.0)] {
                assert_eq!(
                    dispatch_priority(&app, &json!({"lane": lane})),
                    priority,
                    "{lane}"
                );
            }
            if critical {
                app.part::<psi::PsiSampler>().hold_critical();
            }
            let began = Instant::now();
            let admitted = admit(&app, "http://localhost:8500", "test-model", 5.0, 0, false).await;
            assert_eq!(admitted, Ok(()));
            let took = began.elapsed();
            assert_eq!(took >= ms(50), waits, "{critical} {load}: {took:?}");
        }

        // A whole request is served even when its client left right behind it; one with an unfinished body is none.
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = bodies.clone();
        let keep = post(move |body: String| async move { kept.lock().unwrap().push(body) });
        let running = Running::new(Router::new().route("/work", keep), |_| {}).await;
        for (length, body) in [(3, "one"), (3, "two"), (9, "half")] {
            // Not tokio's, so that nothing else runs between the request and the end of the connection.
            let mut stream = std::net::TcpStream::connect(running.address).unwrap();
            let text =
                format!("POST /work HTTP/1.1\r\nHost: x\r\nContent-Length: {length}\r\n\r\n{body}");
            std::io::Write::write_all(&mut stream, text.as_bytes()).unwrap();
        }
        sleep(ms(300)).await;
        running.stop().await;
        let mut served = bodies.lock().unwrap().clone();
        served.sort();
        assert_eq!(served, ["one", "two"], "requests whose client left");

        // A handler outlives its client, unless its work ends with it.
        let done: [Arc<AtomicBool>; 2] = Default::default();
        let slow = |flag: &Arc<AtomicBool>, ends: bool| {
            let flag = flag.clone();
            get(move || async move {
                let _ends = ends.then(ctx::ends_with_client);
                sleep(ms(300)).await;
                flag.store(true, SeqCst);
            })
        };
        let router = Router::new()
            .route("/work", slow(&done[0], false))
            .route("/turn", slow(&done[1], true));
        let running = Running::new(router, |_| {}).await;
        for path in ["/work", "/turn"] {
            let text = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
            let _left = running.connect(&text).await;
            sleep(ms(100)).await;
        }
        running.stop().await; // waits for the work nobody listens to any more
        assert_eq!(done.map(|flag| flag.load(SeqCst)), [true, false]);

        // Stopping waits for open requests, but not for idle connections.
        let whole = || async {
            sleep(ms(400)).await;
            "whole"
        };
        let stuck = || async { std::future::pending::<()>().await };
        let router = Router::new()
            .route("/quick", get(|| async { "" }))
            .route("/slow", get(whole))
            .route("/stuck", get(stuck))
            .route("/ws", get(stub_socket));
        let running = Running::new(router.clone(), |_| {}).await;
        let _idle = running.connect("").await;
        let mut kept = running
            .connect("GET /quick HTTP/1.1\r\nHost: x\r\n\r\n")
            .await;
        assert!(kept.read(&mut [0; 512]).await.unwrap() > 0);
        let mut socket = running.websocket().await;
        let ended = tokio::spawn(async move { ending(&mut socket).await });
        let slow = running
            .connect("GET /slow HTTP/1.1\r\nHost: x\r\n\r\n")
            .await;
        let slow = tokio::spawn(exchange(slow, ""));
        sleep(ms(100)).await;
        let address = running.address;
        let took = running.stop().await;
        assert!(took >= ms(200) && took < KEEP_ALIVE, "{took:?}");
        assert!(slow.await.unwrap().ends_with("\r\n\r\nwhole"));
        assert_eq!(ended.await.unwrap(), 1012);
        assert!(TcpStream::connect(address).await.is_err());

        // And not longer than the grace.
        let running = Running::new(router, |options| options.grace = ms(300)).await;
        let stuck = running
            .connect("GET /stuck HTTP/1.1\r\nHost: x\r\n\r\n")
            .await;
        let stuck = tokio::spawn(exchange(stuck, ""));
        sleep(ms(100)).await;
        let took = running.stop().await;
        assert!(took >= ms(300) && took < ms(2000), "{took:?}");
        let answer = stuck.await.unwrap();
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 500 "),
            "{answer}"
        );

        // Websockets are pinged, and closed when they are silent or cut.
        let cut: Arc<Mutex<Option<Scope>>> = Arc::default();
        let kept = cut.clone();
        let router = Router::new().route("/ws", get(stub_socket)).layer(from_fn(
            move |request: Request, next: Next| {
                *kept.lock().unwrap() = request.extensions().get::<Scope>().cloned();
                next.run(request)
            },
        ));
        let running = Running::new(router, |options| options.ping = (ms(50), ms(200))).await;
        // Large messages in many writes: a ping in the middle of a frame would break the stream.
        let mut socket = running.websocket().await;
        let large = "x".repeat(4 << 20);
        let (mut pings, mut echoes) = (0, 0);
        socket.send(Message::text(large.clone())).await.unwrap();
        while pings < 12 || echoes < 5 {
            let next = timeout(Duration::from_secs(10), socket.next()).await;
            match next.unwrap().unwrap().unwrap() {
                Message::Ping(_) => pings += 1,
                Message::Text(text) => {
                    assert_eq!(text.len(), large.len());
                    echoes += 1;
                    if echoes < 5 {
                        socket.send(Message::text(large.clone())).await.unwrap();
                    }
                }
                other => panic!("{other:?}"),
            }
        }
        let scope = cut.lock().unwrap().take().unwrap();
        assert_eq!(scope.scheme, "ws");
        let sender = scope.cut.unwrap();
        sender.send(true).unwrap();
        assert_eq!(ending(&mut socket).await, 1008);
        let closed = timeout(Duration::from_secs(5), sender.closed()).await;
        closed.unwrap();
        // A browser that is gone without a word: nothing answers the pings.
        let mut socket = running.websocket().await.into_inner();
        let began = Instant::now();
        let mut bytes = Vec::new();
        let all = timeout(Duration::from_secs(5), socket.read_to_end(&mut bytes)).await;
        all.unwrap().unwrap();
        let end = b"\x88\x18\x03\xf3keepalive ping timeout";
        assert!(bytes.ends_with(end), "{bytes:?}");
        assert!(began.elapsed() >= ms(200));
        running.stop().await;

        // A swarm ends with its client only when told to: it asks the model "worker", which replies once it may, then
        // "writer" for the answer.
        struct Ended(Arc<AtomicBool>);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.store(true, SeqCst);
            }
        }
        for (cancel, asks) in [("0", &["worker", "writer"][..]), ("1", &["worker"])] {
            let asked = Arc::new(Mutex::new(Vec::new()));
            let go = Arc::new(tokio::sync::Semaphore::new(0));
            let (seen, may) = (asked.clone(), go.clone());
            let model = move |Json(body): Json<Value>| async move {
                let name = body["model"].as_str().unwrap().to_owned();
                seen.lock().unwrap().push(name.clone());
                if name == "worker" {
                    may.acquire().await.unwrap().forget();
                }
                Json(json!({"choices": [{"index": 0, "finish_reason": "stop",
                    "message": {"role": "assistant", "content": "It is 40 m long."}}]}))
            };
            let models = Router::new().route("/v1/chat/completions", post(model));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, models).await });

            let app = App::for_test(
                "ports = {agent_pipe = 1, llm_light = 1, pgvector = 1, llm_heavy = 1, hermes = 1, open_webui = 1, \
                 searxng = 1, opencode_gateway = 1, prefilter = 1}\nrun_template.enable = false",
                &[
                    ("MIOS_POLISH_ENDPOINT", &url),
                    ("MIOS_POLISH_MODEL", "writer"),
                    ("MIOS_POLISH_ENABLE", "true"),
                    ("MIOS_VERITY_ENABLE", "0"),
                    ("MIOS_SKILLS_EPISODIC_ENABLED", "false"),
                    ("MIOS_REQUEST_CANCEL_ENABLE", cancel),
                ],
            );
            let helper = json!({"endpoint": url, "model": "worker", "lane": "gpu"});
            app.part::<AgentRegistry>().insert("helper", helper);
            let ended = Arc::new(AtomicBool::new(false));
            let ends = ended.clone();
            let turn = move || async move {
                let _ended = Ended(ends);
                let dag = json!({"summary": "s", "nodes": [
                    {"id": "t1", "agent": "helper", "prompt": "Measure it", "title": "length"}]});
                let turn = SwarmTurn {
                    streaming: false,
                    chat_id: "c".into(),
                    model: "m".into(),
                    session_id: None,
                    last_user_text: "How long?".into(),
                    persona_system: String::new(),
                    chat_template_kwargs: None,
                };
                respond_agent_dag(&app, dag, Some(json!({"web": false})), turn).await
            };
            let router = Router::new().route("/v1/chat/completions", post(turn));
            let running = Running::new(router, |_| {}).await;
            let text = "POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n";
            let client = running.connect(text).await;
            until(|| !asked.lock().unwrap().is_empty()).await;
            drop(client);
            if cancel == "1" {
                until(|| ended.load(SeqCst)).await;
            } else {
                sleep(ms(300)).await;
                assert!(!ended.load(SeqCst));
            }
            go.add_permits(1);
            // Waits for every turn that is still at work.
            running.stop().await;
            assert_eq!(*asked.lock().unwrap(), asks, "cancel {cancel}");
        }
    }

    /// Apart from the others because it needs a real PostgreSQL.
    #[tokio::test]
    #[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
    async fn a_statement_that_waits_for_a_lock_ends_with_the_server() {
        let database = pg::testing::Database::empty("last_statement").await;
        for sql in ["CREATE TABLE held (id int)", "BEGIN; LOCK TABLE held"] {
            database.client.batch_execute(sql).await.unwrap();
        }
        let app = database.app("", &[]);
        let (stop, stopping) = tokio::sync::oneshot::channel();
        // A runtime of its own that does nothing once the tasks are stopped, as at the end of the process.
        let stopped = tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let idle = ctx::spawn_owned(std::future::pending());
                let own = app.clone();
                let waiting = ctx::spawn_owned(async move {
                    pg::execute(&own, "SELECT id FROM held", &json!({})).await;
                });
                stopping.await.unwrap();
                let started = Instant::now();
                stop_tasks(&app, vec![idle, waiting]).await;
                started.elapsed()
            })
        });
        let waiting =
            "SELECT count(*) FROM pg_locks WHERE relation = 'held'::regclass AND NOT granted";
        database.until(waiting, 1).await;
        stop.send(()).unwrap();
        let took = stopped.await.unwrap();
        assert!(took < LAST_STATEMENTS, "{took:?}");
        database.until(waiting, 0).await;
    }
}
