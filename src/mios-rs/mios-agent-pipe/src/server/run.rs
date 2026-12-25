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
    memory::{knowledge, memory},
    observability::audit,
    portal_status, psi, py,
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
    future::{ready, BoxFuture},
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

// ---- start -----------------------------------------------------------------------------------

/// The agent-pipe process: serves until SIGTERM or SIGINT and returns the exit status. It takes no arguments.
/// Call it before the process has other threads: it removes systemd's variables from the environment.
pub fn main(_args: Vec<String>) -> i32 {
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
    let inner = application(app, routes(), |router| gates(app, router));
    let router = if person {
        portal_person::person_gate(inner)
    } else {
        auth::tailnet_sign_in(app, auth::local_callers(inner))
    };
    let mut options = Options::of(app);
    options.guard = person.then(|| portal_person::guard_protocol(app));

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
    drop(tasks);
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
    use axum::http::Uri;
    use axum::{
        extract::{ws, WebSocketUpgrade},
        routing::{any, post, put},
    };
    use futures_util::{SinkExt, StreamExt};
    use serde_json::Value;
    use std::{
        collections::{BTreeMap, BTreeSet},
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::{
            atomic::{AtomicBool, Ordering},
            Mutex,
        },
    };
    use tokio::{
        io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
        net::{TcpStream, UnixStream},
        time::Instant,
    };
    use tokio_tungstenite::{client_async, tungstenite::Message};

    fn app() -> Arc<App> {
        App::for_test("", &[])
    }

    /// The routes of `toolsearch`, whose router is not ported yet: every other one must be there.
    const UNPORTED: [(&str, &str); 2] = [("GET", "/v1/tool-search"), ("GET", "/v1/app-search")];

    type Routed = Router<Arc<App>>;

    /// The routers that are ported, and whether that is all of them.
    fn ported_routers() -> (Vec<(&'static str, Routed)>, bool) {
        let built = ROUTERS.iter().filter_map(|(name, router)| {
            let built = std::panic::catch_unwind(router);
            assert!(
                built.is_ok() || *name == "toolsearch",
                "{name} has no router"
            );
            Some((*name, built.ok()?))
        });
        let built: Vec<_> = built.collect();
        let whole = built.len() == ROUTERS.len();
        (built, whole)
    }

    // ---- the framework's own answers ----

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
        documentation()
            .route("/health", get(|| async { "ok" }))
            .route("/v1/models", get(|| async { "models" }))
            .route("/v1/dispatch", post(|| async { "done" }))
            .route("/sw.js", get(|| async { "" }))
            .route(
                "/portal/dock-pins",
                get(|| async { "" }).merge(put(|| async { "" })),
            )
            .route("/portal/proxy/{port}/{*path}", any(|| async { "proxied" }))
            .route("/v1/events/ws", get(stub_socket))
    }

    async fn ask(router: &Router, request: Request) -> (u16, HeaderMap, String) {
        let response = router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (
            parts.status.as_u16(),
            parts.headers,
            String::from_utf8(body.to_vec()).unwrap(),
        )
    }

    fn request(method: &str, path: &str) -> Request {
        let scope = Scope {
            scheme: "https".into(),
            ..Scope::default()
        };
        Request::builder()
            .method(method)
            .uri(path)
            .header("host", "localhost")
            .extension(scope)
            .body(Body::empty())
            .unwrap()
    }

    #[tokio::test]
    async fn answers_what_the_python_framework_answers_by_itself() {
        let router = application(&app(), stub_routes(), |router| router);
        const NOT_FOUND: &str = r#"{"detail":"Not Found"}"#;
        const REFUSED: &str = r#"{"detail":"Method Not Allowed"}"#;
        // Taken from the Python application, except that it names only the first of two routes in Allow.
        for (method, path, status, name, value, body) in [
            (
                "GET",
                "/nope",
                404,
                "content-type",
                "application/json",
                NOT_FOUND,
            ),
            (
                "GET",
                "/health/",
                307,
                "location",
                "https://localhost/health",
                "",
            ),
            (
                "GET",
                "/portal/dock-pins/?a=1",
                307,
                "location",
                "https://localhost/portal/dock-pins?a=1",
                "",
            ),
            (
                "GET",
                "/health/?q=a|%20^",
                307,
                "location",
                "https://localhost/health?q=a%7C%20%5E",
                "",
            ),
            (
                "GET",
                "/health/?",
                307,
                "location",
                "https://localhost/health",
                "",
            ),
            (
                "POST",
                "/v1/dispatch/?",
                307,
                "location",
                "https://localhost/v1/dispatch",
                "",
            ),
            (
                "GET",
                "/v1//models",
                404,
                "content-type",
                "application/json",
                NOT_FOUND,
            ),
            ("DELETE", "/v1/models", 405, "allow", "GET", REFUSED),
            ("OPTIONS", "/v1/models", 405, "allow", "GET", REFUSED),
            ("GET", "/v1/dispatch", 405, "allow", "POST", REFUSED),
            (
                "DELETE",
                "/portal/dock-pins",
                405,
                "allow",
                "GET, PUT",
                REFUSED,
            ),
            (
                "GET",
                "/v1/events/ws",
                404,
                "content-type",
                "application/json",
                NOT_FOUND,
            ),
            (
                "GET",
                "/v1/events/ws/",
                404,
                "content-type",
                "application/json",
                NOT_FOUND,
            ),
            (
                "GET",
                "/v1/models",
                200,
                "content-type",
                "text/plain; charset=utf-8",
                "models",
            ),
        ] {
            let (got, headers, text) = ask(&router, request(method, path)).await;
            assert_eq!((got, text.as_str()), (status, body), "{method} {path}");
            assert_eq!(headers[name], value, "{method} {path}");
        }
        for (path, status) in [
            ("/v1/models", 405),
            ("/docs", 200),
            ("/portal/proxy/80/x", 200),
        ] {
            assert_eq!(
                ask(&router, request("HEAD", path)).await.0,
                status,
                "{path}"
            );
        }
        let (_, headers, _) = ask(&router, request("HEAD", "/portal/dock-pins")).await;
        assert_eq!(headers["allow"], "GET, PUT");
        let (_, headers, _) = ask(&router, request("PUT", "/openapi.json")).await;
        assert_eq!(headers["allow"], "GET, HEAD");
        let (_, headers, text) = ask(&router, request("GET", "/openapi.json")).await;
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(
            serde_json::from_str::<Value>(&text).unwrap()["info"]["title"],
            "MiOS Agent Pipe"
        );
    }

    #[test]
    fn the_gates_and_routes_see_a_respelled() {
        for (sent, seen) in [
            ("/%6cogin?a=%6c", "/login?a=%6c"),
            ("/v1/%61gents%2F", "/v1/agents/"),
            ("/%2541%3f%%4", "/%2541%3F%25%254"),
            ("/a%2e%2E/%+1/%ff", "/a../%25+1/%EF%BF%BD"),
            ("/a%2e%2E/%+1/%é", "/a../%25+1/%25%C3%A9"),
            ("/v1/trace/%ff%fe", "/v1/trace/%EF%BF%BD%EF%BF%BD"),
            (
                "http://127.0.0.1:1/health?x=1",
                "/http://127.0.0.1:1/health?x=1",
            ),
        ] {
            let uri: Uri = sent.parse().unwrap();
            assert_eq!(respelled(&uri).unwrap().unwrap(), seen, "{sent}");
        }
        for kept in ["/login?a=%6c", "*", "/"] {
            assert_eq!(respelled(&kept.parse().unwrap()).unwrap(), None, "{kept}");
        }
    }

    #[tokio::test]
    async fn an_upgrade_header_opens_only_websocket_routes() {
        let closed = |router: Router| {
            router.layer(from_fn(|_: Request, _: Next| async {
                StatusCode::UNAUTHORIZED
            }))
        };
        let router = application(&app(), stub_routes(), closed);
        let upgrade = |path: &str| {
            let mut request = request("GET", path);
            let headers = request.headers_mut();
            headers.insert(
                "connection",
                HeaderValue::from_static("keep-alive, Upgrade"),
            );
            headers.insert("upgrade", HeaderValue::from_static("WebSocket"));
            request
        };
        assert_eq!(ask(&router, request("GET", "/v1/models")).await.0, 401);
        for path in [
            "/v1/models",
            "/v1/dispatch",
            "/nope",
            "/portal/proxy/80",
            "/openapi.json",
        ] {
            assert_eq!(ask(&router, upgrade(path)).await.0, 403, "{path}");
        }
        assert_eq!(ask(&router, upgrade("/portal/proxy/80/x")).await.0, 200);
        // It reached the handler, which misses the rest of the handshake.
        assert_eq!(ask(&router, upgrade("/v1/events/ws")).await.0, 400);
    }

    /// The refusals of the real gates name who refused first.
    #[tokio::test]
    async fn the_gates_ask_in_the_python_order() {
        let app = App::for_test(
            "[security]\napi_require_auth = true\n[ports]\nagent_pipe = 1\npgvector = 2",
            &[],
        );
        let router = application(&app, stub_routes(), |router| gates(&app, router));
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
            request
                .headers_mut()
                .insert("host", HeaderValue::from_static(host));
            request.extensions_mut().insert(scope);
            let (_, _, text) = ask(&router, request).await;
            let answer: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(answer["error"]["type"], kind, "{host}");
        }
    }

    // ---- the routes ----

    /// What the Python application serves: its generated description, and what that leaves out.
    fn python_routes() -> BTreeSet<(String, String)> {
        let described: Value = serde_json::from_str(include_str!("run/openapi.json")).unwrap();
        let mut all = BTreeSet::new();
        for (path, methods) in described["paths"].as_object().unwrap() {
            for method in methods.as_object().unwrap().keys() {
                all.insert((method.to_uppercase(), path.clone()));
            }
        }
        for path in ["/openapi.json", "/docs", "/docs/oauth2-redirect", "/redoc"] {
            all.insert(("GET".into(), path.into()));
        }
        for path in ["/portal/term/{port}", "/v1/events/ws"] {
            all.insert(("GET".into(), path.into()));
        }
        all
    }

    /// Method and path of every route in a router. Names of path parameters do not matter.
    async fn routes_of(router: Router<Arc<App>>) -> Vec<(String, String)> {
        let quoted = regex::Regex::new(r#"RouteId\(\d+\): "([^"]+)""#).unwrap();
        let text = format!("{router:?}");
        let text = text.split("fallback_router").next().unwrap();
        let paths: BTreeSet<String> = quoted
            .captures_iter(text)
            .map(|found| found[1].to_owned())
            .collect();
        assert!(!paths.is_empty(), "no routes in {text}");
        let router: Router = router.with_state(app());
        let parameter = regex::Regex::new(r"\{[^}]+\}").unwrap();
        let mut all = Vec::new();
        for path in paths {
            // A websocket is opened with GET, whatever methods its handler is registered for.
            if is_websocket_only(&path) {
                all.push(("GET".to_owned(), path));
                continue;
            }
            let sample = parameter.replace_all(&path, "1");
            let answer = router
                .clone()
                .oneshot(request("XPROBE", &sample))
                .await
                .unwrap();
            assert_eq!(answer.status(), 405, "{path} takes any method: name them");
            for method in answer.headers()["allow"].to_str().unwrap().split(',') {
                all.push((method.trim().to_owned(), path.clone()));
            }
        }
        all
    }

    fn unnamed(path: &str) -> String {
        regex::Regex::new(r"\{[^}]+\}")
            .unwrap()
            .replace_all(path, "{}")
            .into_owned()
    }

    #[tokio::test]
    async fn every_python_route_is_served_exactly_once() {
        let python: BTreeSet<_> = python_routes()
            .into_iter()
            .map(|(m, p)| (m, unnamed(&p)))
            .collect();
        assert_eq!(python.len(), 155);
        let mut served: BTreeMap<(String, String), &str> = BTreeMap::new();
        let (routers, whole) = ported_routers();
        for (name, router) in routers {
            for (method, path) in routes_of(router).await {
                // axum answers HEAD on every GET route; `refuse_head` refuses it where Python does.
                if method == "HEAD" && !is_proxied(&path) {
                    continue;
                }
                // Python's {path:path} may be empty, which takes a second route here.
                if path.starts_with("/portal/proxy/") && path.ends_with("}/") {
                    continue;
                }
                let route = (method, unnamed(&path));
                assert!(
                    python.contains(&route),
                    "{name} serves {route:?}, which the Python does not"
                );
                if let Some(other) = served.insert(route.clone(), name) {
                    panic!("{route:?} is served by {other} and {name}");
                }
            }
        }
        let missing: BTreeSet<_> = python
            .iter()
            .filter(|route| !served.contains_key(*route))
            .map(|(method, path)| (method.as_str(), path.as_str()))
            .collect();
        let expected = if whole { &[][..] } else { &UNPORTED[..] };
        assert_eq!(missing, expected.iter().copied().collect());
    }

    /// Every route of the server as Python's router answers it with the final slash added or taken away.
    #[tokio::test]
    async fn every_route_redirects_from_its_other_spelling() {
        // Merging also refuses two routers that overlap.
        let (routers, whole) = ported_routers();
        let all = routers
            .into_iter()
            .fold(Router::new(), |all, (_, router)| all.merge(router));
        let router = application(&app(), all, |router| router);
        let parameter = regex::Regex::new(r"\{[^}]+\}").unwrap();
        for (method, path) in python_routes() {
            if !whole && UNPORTED.contains(&(method.as_str(), path.as_str())) {
                continue;
            }
            let path = parameter.replace_all(&path, "1");
            let other = format!("{path}/");
            // "//" is no other spelling of "/", and a proxied path keeps its slash.
            if path == "/" || is_proxied(&other) {
                continue;
            }
            let (status, headers, text) = ask(&router, request("GET", &other)).await;
            if is_websocket_only(&path) {
                assert_eq!(
                    (status, text.as_str()),
                    (404, r#"{"detail":"Not Found"}"#),
                    "{other}"
                );
                continue;
            }
            assert_eq!(status, 307, "{other}");
            assert_eq!(headers["location"], format!("https://localhost{path}"));
        }
        for (method, path, status, text) in [
            ("GET", "//", 404, r#"{"detail":"Not Found"}"#),
            ("GET", "/passport/nope", 404, r#"{"detail":"Not Found"}"#),
            (
                "GET",
                "/passport/verify",
                405,
                r#"{"detail":"Method Not Allowed"}"#,
            ),
            (
                "POST",
                "/passport/public-key",
                405,
                r#"{"detail":"Method Not Allowed"}"#,
            ),
        ] {
            let (got, _, body) = ask(&router, request(method, path)).await;
            assert_eq!((got, body.as_str()), (status, text), "{method} {path}");
        }

        // Host, address reached and scheme, and where the Python sends them.
        for (host, server, scheme, want) in [
            (None, None, "http", ""),
            (
                None,
                Some("127.0.0.1:8700"),
                "http",
                "http://127.0.0.1:8700",
            ),
            (None, Some("127.0.0.1:443"), "https", "https://127.0.0.1"),
            (None, Some("[::1]:80"), "http", "http://[::1]"),
            (None, Some("[::1]:443"), "http", "http://[::1]:443"),
            (Some("A.b:08700"), None, "http", "http://A.b:08700"),
            (Some("[fd7a::1]:1"), None, "http", "http://[fd7a::1]:1"),
            (
                Some("10.0.0.1/x"),
                Some("127.0.0.1:1"),
                "http",
                "http://127.0.0.1:1",
            ),
            (
                Some("x@10.0.0.1"),
                Some("127.0.0.1:1"),
                "http",
                "http://127.0.0.1:1",
            ),
            (
                Some("10.0.0.1:65536"),
                Some("127.0.0.1:1"),
                "http",
                "http://127.0.0.1:1",
            ),
            (
                Some("10.0.0.1:"),
                Some("127.0.0.1:1"),
                "http",
                "http://127.0.0.1:1",
            ),
            (Some("[1::2::3]"), None, "http", ""),
            (Some(""), None, "http", ""),
        ] {
            let mut request = request("GET", "/portal/desktop/?a=1");
            let headers = request.headers_mut();
            headers.remove("host");
            if let Some(host) = host {
                headers.insert("host", host.parse().unwrap());
            }
            let scope = request.extensions_mut().get_mut::<Scope>().unwrap();
            scope.server = server.map(|here| here.parse().unwrap());
            scope.scheme = scheme.into();
            let (status, headers, _) = ask(&router, request).await;
            let want = format!("{want}/portal/desktop?a=1");
            assert_eq!(
                (status, headers["location"].to_str().unwrap()),
                (307, &*want),
                "{host:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_handler_learns_the_client_the_gates_found() {
        let who = |client: Option<axum::Extension<ConnectInfo<SocketAddr>>>| async move {
            client.map_or("nobody".into(), |client| client.0 .0.ip().to_string())
        };
        let router = application(&app(), Router::new().route("/who", get(who)), |router| {
            router
        });
        for (client, seen) in [
            ("100.64.0.9", "100.64.0.9"),
            ("fd7a::1", "fd7a::1"),
            ("", "nobody"),
        ] {
            let mut request = request("GET", "/who");
            request.extensions_mut().get_mut::<Scope>().unwrap().client = client.into();
            assert_eq!(ask(&router, request).await.2, seen);
        }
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
            timeout(Duration::from_secs(10), self.served)
                .await
                .unwrap()
                .unwrap();
            assert!(!self.socket.exists());
            began.elapsed()
        }

        async fn websocket(&self) -> tokio_tungstenite::WebSocketStream<TcpStream> {
            let stream = TcpStream::connect(self.address).await.unwrap();
            client_async(format!("ws://{}/ws", self.address), stream)
                .await
                .unwrap()
                .0
        }
    }

    #[tokio::test]
    async fn an_encoded_path_is_the_plain_one_for_gates_and_routes() {
        let app = App::for_test(
            "[security]\napi_require_auth = true\nallowlist_hosts = [\"localhost\"]\n[ports]\nagent_pipe = 1\npgvector = 2",
            &[],
        );
        let gated = application(&app, stub_routes(), |router| gates(&app, router));
        let open = application(&app, stub_routes(), |router| router);
        for (path, behind_gates, without) in [
            ("/v1%2fmodels", 200, 200),
            ("/%76%31/model%73?a=%41", 200, 200),
            ("/%761%2fnothing", 401, 404),
            ("/healt%68", 200, 200),
            ("/healt%68/", 307, 307),
            ("/healt%2568", 404, 404),
        ] {
            let get = || {
                let mut request = request("GET", path);
                if let Some(plain) = respelled(request.uri()).unwrap() {
                    *request.uri_mut() = plain;
                }
                request
            };
            assert_eq!(ask(&gated, get()).await.0, behind_gates, "{path}");
            assert_eq!(ask(&open, get()).await.0, without, "{path}");
        }
    }

    async fn exchange(mut stream: impl AsyncRead + AsyncWrite + Unpin, text: &str) -> String {
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut answer = String::new();
        timeout(Duration::from_secs(10), stream.read_to_string(&mut answer))
            .await
            .unwrap()
            .unwrap();
        answer
    }

    /// The close code a websocket ends with.
    async fn ending(socket: &mut tokio_tungstenite::WebSocketStream<TcpStream>) -> u16 {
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

    #[tokio::test]
    async fn requests_carry_what_the_socket_says() {
        let who = |request: Request| async move {
            let (parts, _) = request.into_parts();
            let scope = auth::scope(&parts);
            Json(
                json!({"unix": scope.is_unix_socket, "tailnet": scope.tailnet, "client": scope.client,
                "port": scope.server.map(|s| s.port()), "peer": scope.peer.is_some(),
                "uid": scope.peercred.map(|p| p.1), "pid": scope.peercred.map(|p| p.0)}),
            )
        };
        let size = |body: axum::body::Bytes| async move { body.len().to_string() };
        let router = Router::new()
            .route(
                "/at/{*path}",
                get(|request: Request| async move {
                    let sent = request.extensions().get::<Scope>();
                    let sent = sent.and_then(|scope| scope.sent_uri.as_ref());
                    let sent = sent.map(|uri| format!(" sent {uri}"));
                    format!("{}{}", request.uri(), sent.unwrap_or_default())
                }),
            )
            .route("/who", get(who))
            .route("/size", post(size))
            .route(
                "/broken",
                get(|| async {
                    if true {
                        panic!("broken")
                    }
                }),
            )
            .layer(DefaultBodyLimit::disable());
        let running = Running::new(router, |_| {}).await;
        let mode = std::fs::metadata(&running.socket)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o666);
        let ask =
            |path: &str| format!("GET {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
        let body = |answer: String| answer.split_once("\r\n\r\n").unwrap().1.to_owned();

        let tcp = || TcpStream::connect(running.address);
        for (path, seen) in [
            (
                "/at%2Fa%20%e9/%252e?%2F",
                "/at/a%20%EF%BF%BD/%252e?%2F sent /at%2Fa%20%e9/%252e?%2F",
            ),
            ("/at/a`b?q=\"c\"<%0a", "/at/a%60b?q=%22c%22%3C%0a"),
            ("/at/\u{e9}", "Invalid HTTP request received."),
        ] {
            let answer = exchange(tcp().await.unwrap(), &ask(path)).await;
            assert_eq!(body(answer), seen);
        }
        let seen: Value =
            serde_json::from_str(&body(exchange(tcp().await.unwrap(), &ask("/who")).await))
                .unwrap();
        assert_eq!(
            seen,
            json!({"unix": false, "tailnet": false, "client": "127.0.0.1",
            "port": running.address.port(), "peer": true, "uid": null, "pid": null})
        );
        let unix = UnixStream::connect(&running.socket).await.unwrap();
        let seen: Value = serde_json::from_str(&body(exchange(unix, &ask("/who")).await)).unwrap();
        // SAFETY: getuid only returns a number.
        let uid = unsafe { libc::getuid() };
        assert_eq!(
            seen,
            json!({"unix": true, "tailnet": false, "client": "", "port": null, "peer": false,
            "uid": uid, "pid": std::process::id()})
        );

        let failed = exchange(tcp().await.unwrap(), &ask("/broken")).await;
        assert!(failed.starts_with("HTTP/1.1 500 ") && failed.ends_with("Internal Server Error"));
        let large = "x".repeat(3 << 20);
        let sent = format!("POST /size HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{large}", large.len());
        assert_eq!(
            body(exchange(tcp().await.unwrap(), &sent).await),
            large.len().to_string()
        );
        for hosts in ["", "Host: a\r\nHost: b\r\n"] {
            let answer = exchange(
                tcp().await.unwrap(),
                &format!("GET /who HTTP/1.1\r\n{hosts}\r\n"),
            )
            .await;
            assert!(answer.starts_with("HTTP/1.1 400 "), "{answer}");
        }
        // A refusal of the request line reaches no handler; a whole address names no route.
        for (target, status) in [
            ("/who?a=\u{e9}", 400),
            ("http://x/who", 404),
            ("/who?a={\"b\":\"<c>\"}", 200),
            ("/%77ho", 200),
            ("/who#", 404),
        ] {
            let answer = exchange(tcp().await.unwrap(), &ask(target)).await;
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status} ")),
                "{answer}"
            );
        }
        for (before, headers, status) in [
            ("\r\n", "", 400),
            ("", "Transfer-Encoding: gzip, chunked\r\n", 400),
            ("", "Transfer-Encoding: Chunked\r\n", 200),
        ] {
            let text = format!(
                "{before}GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{headers}\r\n0\r\n\r\n"
            );
            let answer = exchange(tcp().await.unwrap(), &text).await;
            assert!(
                answer.starts_with(&format!("HTTP/1.1 {status} ")),
                "{answer}"
            );
        }
        let many = format!(
            "GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{}Cookie: {}\r\n\r\n",
            "X-Many: 1\r\n".repeat(150),
            "x".repeat(20_000)
        );
        let answer = exchange(tcp().await.unwrap(), &many).await;
        assert!(answer.starts_with("HTTP/1.1 200 "), "{answer}");
        let many: String = (0..400).map(|i| format!("X-{i}: a\r\n")).collect();
        let many = format!("GET /who HTTP/1.1\r\nHost: x\r\nConnection: close\r\n{many}\r\n");
        assert!(exchange(tcp().await.unwrap(), &many)
            .await
            .starts_with("HTTP/1.1 200 "));
        let long = format!(
            "GET /who HTTP/1.1\r\nHost: x\r\nX-Long: {}\r\n\r\n",
            "x".repeat(HEAD_BYTES)
        );
        assert!(exchange(tcp().await.unwrap(), &long)
            .await
            .starts_with("HTTP/1.1 431 "));
        running.stop().await;
    }

    /// A websocket passes no gate, so only a whole handshake may count as one.
    #[tokio::test]
    async fn half_a_websocket_reaches_no_handler() {
        let routes = stub_routes();
        let router = application(&app(), routes, |router| {
            router.layer(from_fn(|_: Request, _: Next| async {
                StatusCode::UNAUTHORIZED
            }))
        });
        let running = Running::new(router, |_| {}).await;
        const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\n";
        const KEY: &str = "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n";
        const VERSION: &str = "Sec-WebSocket-Version: 13\r\n";
        for (method, headers, status) in [
            ("GET", [UPGRADE, KEY, VERSION], 200),
            ("POST", [UPGRADE, KEY, VERSION], 400),
            ("DELETE", [UPGRADE, "", ""], 400),
            ("GET", [UPGRADE, "", VERSION], 400),
            ("GET", [UPGRADE, "Sec-WebSocket-Key: abc\r\n", VERSION], 400),
            ("GET", [UPGRADE, KEY, ""], 400),
            (
                "GET",
                [
                    "Connection: Upgrade\r\nUpgrade: h2c, websocket\r\n",
                    KEY,
                    VERSION,
                ],
                401,
            ),
            ("GET", ["Upgrade: h2c\r\n", UPGRADE, KEY], 426),
            // The last of two headers counts.
            (
                "GET",
                [
                    "Connection: Upgrade\r\nConnection: keep-alive\r\nUpgrade: websocket\r\n",
                    KEY,
                    VERSION,
                ],
                401,
            ),
        ] {
            let mut stream = TcpStream::connect(running.address).await.unwrap();
            let headers = headers.concat();
            let text = format!("{method} /portal/proxy/80/x HTTP/1.1\r\nHost: x\r\n{headers}\r\n");
            stream.write_all(text.as_bytes()).await.unwrap();
            let mut answer = [0; 12];
            stream.read_exact(&mut answer).await.unwrap();
            let expected = format!("HTTP/1.1 {status}");
            assert_eq!(answer, expected.as_bytes(), "{method} {headers}");
        }
        // axum, which reads the first, opens it all the same.
        let mut stream = TcpStream::connect(running.address).await.unwrap();
        let text = format!(
            "GET /v1/events/ws HTTP/1.1\r\nHost: x\r\nConnection: keep-alive\r\n{UPGRADE}{KEY}{VERSION}\r\n"
        );
        stream.write_all(text.as_bytes()).await.unwrap();
        let mut answer = [0; 12];
        stream.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"HTTP/1.1 101");
        drop(stream);
        // A whole one to a path without a websocket: refused as the Python's websocket library does.
        let text = format!("GET /health HTTP/1.1\r\nHost: x\r\n{UPGRADE}{KEY}{VERSION}\r\n");
        let stream = TcpStream::connect(running.address).await.unwrap();
        let answer = exchange(stream, &text).await;
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        for header in ["connection: close", "content-type: text/plain"] {
            assert!(answer.lines().any(|line| line == header), "{answer}");
        }
        running.stop().await;
    }

    /// The client waits for the end of the connection it wanted to turn into a websocket.
    #[tokio::test]
    async fn a_refused_websocket_ends_its_connection() {
        let router = application(&app(), stub_routes(), |router| router);
        let running = Running::new(router, |_| {}).await;
        let stream = TcpStream::connect(running.address).await.unwrap();
        let text = "GET /health HTTP/1.1\r\nHost: x\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\
                    Sec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n";
        let answer = timeout(KEEP_ALIVE / 2, exchange(stream, text))
            .await
            .unwrap();
        assert!(answer.starts_with("HTTP/1.1 403 "), "{answer}");
        assert!(
            answer.contains("connection: close") && answer.contains("content-type: text/plain")
        );
        running.stop().await;
    }

    #[tokio::test]
    async fn a_guarded_server_reads_nothing_from_strangers() {
        let router = Router::new().route("/", get(|| async { "in" }));
        // SAFETY: getuid only returns a number.
        let uid = unsafe { libc::getuid() };
        for (allowed, expected) in [(uid, true), (uid + 1, false)] {
            let running = Running::new(router.clone(), |options| {
                options.guard = Some(PeerGuard {
                    allowed_uids: [allowed].into(),
                });
            })
            .await;
            let mut unix = UnixStream::connect(&running.socket).await.unwrap();
            let _ = unix
                .write_all(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n")
                .await;
            let mut answer = Vec::new();
            let _ = unix.read_to_end(&mut answer).await;
            assert_eq!(answer.ends_with(b"in"), expected);
            let mut tcp = TcpStream::connect(running.address).await.unwrap();
            assert!(matches!(tcp.read(&mut [0; 1]).await, Ok(0) | Err(_)));
            running.stop().await;
        }
    }

    #[tokio::test]
    async fn a_handler_outlives_its_client_unless_its_work_ends_with_it() {
        let done: [Arc<AtomicBool>; 2] = Default::default();
        let slow = |flag: &Arc<AtomicBool>, ends: bool| {
            let flag = flag.clone();
            get(move || async move {
                let _ends = ends.then(ctx::ends_with_client);
                sleep(Duration::from_millis(300)).await;
                flag.store(true, Ordering::SeqCst);
            })
        };
        let router = Router::new()
            .route("/work", slow(&done[0], false))
            .route("/turn", slow(&done[1], true));
        let running = Running::new(router, |_| {}).await;
        for path in ["/work", "/turn"] {
            let mut stream = TcpStream::connect(running.address).await.unwrap();
            let text = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
            stream.write_all(text.as_bytes()).await.unwrap();
            sleep(Duration::from_millis(100)).await;
        }
        running.stop().await; // waits for the work nobody listens to any more
        assert!(done[0].load(Ordering::SeqCst) && !done[1].load(Ordering::SeqCst));
    }

    /// The bytes and the end of the connection lie there together, so the first read of the server finds both.
    #[tokio::test]
    async fn a_whole_request_is_served_when_its_client_left_right_behind_it() {
        let bodies: Arc<Mutex<Vec<String>>> = Arc::default();
        let kept = bodies.clone();
        let keep = post(move |body: String| async move { kept.lock().unwrap().push(body) });
        let running = Running::new(Router::new().route("/work", keep), |_| {}).await;
        for body in ["one", "two"] {
            let mut stream = std::net::TcpStream::connect(running.address).unwrap();
            let text = format!("POST /work HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\n{body}");
            std::io::Write::write_all(&mut stream, text.as_bytes()).unwrap();
        }
        // One of them leaves its body unfinished: that is no request.
        let mut stream = std::net::TcpStream::connect(running.address).unwrap();
        let text = b"POST /work HTTP/1.1\r\nHost: x\r\nContent-Length: 9\r\n\r\nhalf";
        std::io::Write::write_all(&mut stream, text).unwrap();
        drop(stream);
        sleep(Duration::from_millis(300)).await;
        running.stop().await;
        let mut bodies = bodies.lock().unwrap().clone();
        bodies.sort();
        assert_eq!(bodies, ["one", "two"]);
    }

    #[tokio::test]
    async fn stopping_waits_for_open_requests_and_not_longer_than_the_grace() {
        let router = Router::new()
            .route("/quick", get(|| async { "" }))
            .route(
                "/slow",
                get(|| async {
                    sleep(Duration::from_millis(400)).await;
                    "whole"
                }),
            )
            .route(
                "/stuck",
                get(|| async { std::future::pending::<()>().await }),
            )
            .route("/ws", get(stub_socket));
        let running = Running::new(router.clone(), |_| {}).await;
        let idle = TcpStream::connect(running.address).await.unwrap();
        let mut kept = TcpStream::connect(running.address).await.unwrap();
        kept.write_all(b"GET /quick HTTP/1.1\r\nHost: x\r\n\r\n")
            .await
            .unwrap();
        assert!(kept.read(&mut [0; 512]).await.unwrap() > 0);
        let mut socket = running.websocket().await;
        let ending = tokio::spawn(async move { ending(&mut socket).await });
        let slow = TcpStream::connect(running.address).await.unwrap();
        let slow = tokio::spawn(exchange(slow, "GET /slow HTTP/1.1\r\nHost: x\r\n\r\n"));
        sleep(Duration::from_millis(100)).await;
        let address = running.address;
        let took = running.stop().await;
        assert!(
            took >= Duration::from_millis(200) && took < KEEP_ALIVE,
            "{took:?}"
        );
        assert!(slow.await.unwrap().ends_with("whole"));
        assert_eq!(ending.await.unwrap(), 1012);
        assert!(TcpStream::connect(address).await.is_err());
        drop(idle);

        let running =
            Running::new(router, |options| options.grace = Duration::from_millis(300)).await;
        let stuck = TcpStream::connect(running.address).await.unwrap();
        let stuck = tokio::spawn(exchange(stuck, "GET /stuck HTTP/1.1\r\nHost: x\r\n\r\n"));
        sleep(Duration::from_millis(100)).await;
        let took = running.stop().await;
        assert!(
            took >= Duration::from_millis(300) && took < Duration::from_secs(2),
            "{took:?}"
        );
        let answer = stuck.await.unwrap();
        assert!(
            answer.is_empty() || answer.starts_with("HTTP/1.1 500 "),
            "{answer}"
        );
    }

    #[tokio::test]
    async fn websockets_are_pinged_and_closed_when_silent_or_cut() {
        let cut: Arc<Mutex<Option<Scope>>> = Arc::default();
        let kept = cut.clone();
        let router = Router::new().route("/ws", get(stub_socket)).layer(from_fn(
            move |request: Request, next: Next| {
                *kept.lock().unwrap() = request.extensions().get::<Scope>().cloned();
                next.run(request)
            },
        ));
        let every = Duration::from_millis(50);
        let running = Running::new(router, |options| options.ping = (every, 4 * every)).await;

        // Large messages in many writes: a ping in the middle of a frame would break the stream.
        let mut socket = running.websocket().await;
        let large = "x".repeat(4 << 20);
        let (mut pings, mut echoes) = (0, 0);
        socket.send(Message::text(large.clone())).await.unwrap();
        while pings < 12 || echoes < 5 {
            match timeout(Duration::from_secs(10), socket.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap()
            {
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
        timeout(Duration::from_secs(5), sender.closed())
            .await
            .unwrap();

        // A browser that is gone without a word: nothing answers the pings.
        let mut socket = running.websocket().await.into_inner();
        let began = Instant::now();
        let mut bytes = Vec::new();
        timeout(Duration::from_secs(5), socket.read_to_end(&mut bytes))
            .await
            .unwrap()
            .unwrap();
        let end = b"\x88\x18\x03\xf3keepalive ping timeout";
        assert!(bytes.ends_with(end), "{bytes:?}");
        assert!(began.elapsed() >= 4 * every);
        running.stop().await;
    }

    /// Asks the model "worker", then "writer" for the answer; the worker replies once it may.
    #[tokio::test]
    async fn a_swarm_ends_with_its_client_only_when_told_to() {
        use crate::routing::{
            agentreg::AgentRegistry,
            swarm::{respond_agent_dag, SwarmTurn},
        };
        struct Ended(Arc<AtomicBool>);
        impl Drop for Ended {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        for (cancel, asks) in [("0", &["worker", "writer"][..]), ("1", &["worker"][..])] {
            let asked = Arc::new(Mutex::new(Vec::new()));
            let go = Arc::new(tokio::sync::Semaphore::new(0));
            let model = {
                let (asked, go) = (asked.clone(), go.clone());
                move |axum::Json(body): axum::Json<Value>| async move {
                    let name = body["model"].as_str().unwrap().to_owned();
                    asked.lock().unwrap().push(name.clone());
                    if name == "worker" {
                        go.acquire().await.unwrap().forget();
                    }
                    axum::Json(json!({"choices": [{"index": 0, "finish_reason": "stop",
                        "message": {"role": "assistant", "content": "It is 40 m long."}}]}))
                }
            };
            let models = Router::new().route("/v1/chat/completions", post(model));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/v1", listener.local_addr().unwrap());
            tokio::spawn(async move { axum::serve(listener, models).await });

            let app = App::for_test(
                "[ports]\nagent_pipe = 1\nllm_light = 1\npgvector = 1\nllm_heavy = 1\nhermes = 1\n\
                 open_webui = 1\nsearxng = 1\nopencode_gateway = 1\nprefilter = 1\n\
                 [run_template]\nenable = false\n",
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
            let turn = {
                let ended = ended.clone();
                move || async move {
                    let _ended = Ended(ended);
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
                }
            };
            let router = Router::new().route("/v1/chat/completions", post(turn));
            let running = Running::new(router, |_| {}).await;
            let until = |done: Box<dyn Fn() -> bool>| async move {
                timeout(Duration::from_secs(10), async {
                    while !done() {
                        sleep(Duration::from_millis(5)).await;
                    }
                })
                .await
            };

            let mut client = TcpStream::connect(running.address).await.unwrap();
            let sent =
                b"POST /v1/chat/completions HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n";
            client.write_all(sent).await.unwrap();
            let begun = asked.clone();
            until(Box::new(move || !begun.lock().unwrap().is_empty()))
                .await
                .unwrap();
            drop(client);
            if cancel == "1" {
                let ended = ended.clone();
                until(Box::new(move || ended.load(Ordering::SeqCst)))
                    .await
                    .unwrap();
            } else {
                sleep(Duration::from_millis(300)).await;
                assert!(!ended.load(Ordering::SeqCst));
            }
            go.add_permits(1);
            // Waits for every turn that is still at work.
            running.stop().await;
            assert_eq!(*asked.lock().unwrap(), asks, "cancel {cancel}");
        }
    }

    #[test]
    fn limits_come_from_the_configuration() {
        let of = |text: &str| {
            let options = Options::of(&App::for_test(text, &[]));
            (
                options.ping.0.as_secs(),
                options.ping.1.as_secs(),
                options.grace.as_secs_f64(),
            )
        };
        assert_eq!(of(""), (20, 20, 20.0));
        assert_eq!(
            of("[agent_pipe]\nshutdown_grace_s = 2.5\n[portal.terminal]\nws_ping_interval_s = 7\nws_ping_timeout_s = 9"),
            (7, 9, 2.5)
        );
        assert_eq!(
            of("[agent_pipe]\nshutdown_grace_s = -1\n[portal.terminal]\nws_ping_interval_s = 0\nws_ping_timeout_s = \"9\""),
            (20, 20, 20.0)
        );
    }
}
