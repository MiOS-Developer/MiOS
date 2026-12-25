// AI-hint: The two gates around the server: a sign-in for other machines, held for as long as a request is open, and the kernel's word for accounts of this one.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, src/mios-rs/mios-agent-pipe/src/access/authn.rs, src/mios-rs/mios-runtime/src/shared/mios_callers.rs
use super::*;
use crate::{
    access::authn::{self, ip_address, loopback},
    ctx, devices, dock_pins,
    routing::{portal_home, portal_person::Forward},
};
use axum::{body::HttpBody, http::StatusCode, middleware::from_fn, response::IntoResponse};
use futures_util::FutureExt;
use mios_runtime::shared::mios_callers::{Refusal, Seal};
use std::{
    future::Future,
    net::{IpAddr, Ipv4Addr},
    pin::Pin,
    task::{Context, Poll},
};

/// How often an open request is checked again. With ANSWER_S it ends within 5 seconds of its session.
const RECHECK_S: u64 = 3;
/// How long an open request goes on while nobody can say: a database that restarts signs nobody out.
const NO_ANSWER_GRACE_S: u64 = 60;
/// Counts that a page of another machine's Portal reads with the person's session here.
const MESH_READS: [&str; 1] = ["/portal/home/stats"];
/// On the login page.
const WITHOUT_PASSWORD: &str = r#"<button class="other" formaction="/portal/device" formnovalidate>Sign in without a password</button>"#;

// ---- holding an open request to its permission -------------------------------------------------

/// Asks again whether a request may go on; None when nobody can say.
pub(super) type Still = Arc<dyn Fn() -> BoxFuture<'static, Option<bool>> + Send + Sync>;

#[derive(Clone, Copy)]
pub(super) struct Hold {
    pub(super) recheck: Duration,
    pub(super) answer: Duration,
    /// How long no answer counts as a yes.
    pub(super) grace: Duration,
}

/// Returns once `still` says no.
pub(super) async fn until_lost(still: Still, hold: Hold) {
    let mut unanswered = None;
    loop {
        tokio::time::sleep(hold.recheck).await;
        let answer = tokio::time::timeout(hold.answer, still()).await;
        match answer.ok().flatten() {
            Some(true) => unanswered = None,
            Some(false) => return,
            None if unanswered.get_or_insert_with(Instant::now).elapsed() >= hold.grace => return,
            None => {}
        }
    }
}

/// A body that stops when the permission of its request does.
struct Held {
    body: Body,
    lost: Option<ctx::Lost>,
    /// End as if complete; else the reader sees a broken connection.
    quietly: bool,
}

impl HttpBody for Held {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, axum::Error>>> {
        let held = &mut *self;
        let Some(lost) = &mut held.lost else {
            return Poll::Ready(None);
        };
        if Pin::new(lost).poll(cx).is_ready() {
            held.lost = None;
            held.body = Body::empty();
            let why = axum::Error::new("the sign-in ended");
            return Poll::Ready((!held.quietly).then_some(Err(why)));
        }
        Pin::new(&mut held.body).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> hyper::body::SizeHint {
        self.body.size_hint()
    }
}

/// Serves a request for as long as `still` holds. `refusal` is the answer when it ends before there is one; `quietly`
/// says how a body ends. A websocket lives in its connection, so losing the permission cuts that.
async fn while_held(
    work: impl Future<Output = Response>,
    (still, hold): (Still, Hold),
    cut: Option<Arc<watch::Sender<bool>>>,
    refusal: impl FnOnce() -> Response,
    quietly: bool,
) -> Response {
    let lost = ctx::spawn_owned(until_lost(still, hold)).map(|_| ());
    let mut lost = lost.boxed().shared();
    let ends = lost.clone();
    let work = ctx::scope(async move {
        ctx::hold_to(&ends);
        drop(ends);
        work.await
    });
    let response = tokio::select! {
        // First, because work that `ctx::spawn_held` ends at the same moment answers with a failure of its own.
        biased;
        _ = &mut lost => return refusal(),
        response = work => response,
    };
    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        return response.map(|body| {
            let lost = Some(lost);
            Body::new(Held {
                body,
                lost,
                quietly,
            })
        });
    }
    let Some(cut) = cut else {
        crate::error!("a websocket whose connection cannot be cut is refused");
        return respond(503, &[], ());
    };
    tokio::spawn(async move {
        tokio::select! {
            _ = lost => drop(cut.send(true)),
            () = cut.closed() => {}
        }
    });
    response
}

// ---- the gate for other machines ---------------------------------------------------------------

pub(super) struct Network(IpAddr, u32);

impl Network {
    pub(super) fn parse(text: &str) -> Option<Network> {
        let (address, bits) = text.split_once('/').unwrap_or((text, ""));
        let address: IpAddr = address.parse().ok()?;
        let all = if address.is_ipv4() { 32 } else { 128 };
        let bits = if bits.is_empty() {
            all
        } else {
            bits.parse().ok()?
        };
        (bits <= all).then_some(Network(address, bits))
    }

    fn has(&self, address: IpAddr) -> bool {
        let differ = match (self.0, address) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => u128::from(net.to_bits() ^ ip.to_bits()) << 96,
            (IpAddr::V6(net), IpAddr::V6(ip)) => net.to_bits() ^ ip.to_bits(),
            _ => return false,
        };
        differ.leading_zeros() >= self.1
    }
}

pub(super) struct Gate {
    /// [ports].agent_pipe. Its listener and the unix socket serve this machine, any other listener the tailnet.
    pub(super) local_port: u16,
    pub(super) tailnet: Vec<Network>,
    /// Listeners of services without a login of their own, for administrators only.
    pub(super) doors: HashMap<u16, Forward>,
    pub(super) hold: Hold,
}

/// Python's TailnetSignIn, the outermost layer of the owner's server: a request from another machine needs a Portal
/// session, a caller key or an allowed tailnet identity, and ends within 5 seconds of losing it. It reads the port,
/// the tailnet's networks and the doors of other services from `app`.
pub fn tailnet_sign_in(app: &Arc<App>, inner: Router) -> Router {
    let port = app.part::<Config>().port;
    let named = toml_section(app, "remote")["rdp"]["tailscale_cidrs"].clone();
    let named: Vec<_> = named.as_array().into_iter().flatten().collect();
    let networks = named
        .iter()
        .map(|network| Network::parse(network.as_str()?))
        .collect::<Option<Vec<_>>>();
    if networks.is_none() {
        crate::error!(
            "[remote.rdp].tailscale_cidrs has no networks: every address counts as another machine's"
        );
    }
    let everywhere = || ["0.0.0.0/0", "::/0"].into_iter().filter_map(Network::parse);
    let gate = Gate {
        local_port: port,
        tailnet: networks
            .filter(|networks| !networks.is_empty())
            .unwrap_or_else(|| everywhere().collect()),
        doors: portal_person::doors(app)
            .into_iter()
            .filter(|(door, _)| *door != port)
            .collect(),
        hold: Hold {
            recheck: Duration::from_secs(RECHECK_S),
            answer: Duration::from_secs(ANSWER_S),
            grace: Duration::from_secs(NO_ANSWER_GRACE_S),
        },
    };
    gate.around(app, inner)
}

/// uvicorn's ProxyHeadersMiddleware: only a proxy on 127.0.0.1 may name the caller and the scheme.
pub(super) fn forwarded(headers: &HeaderMap, websocket: bool, scope: &mut Scope) {
    if let Some(peer) = scope.peer {
        scope.client = peer.ip().to_string();
    }
    let last = |name: &str| headers.get_all(name).iter().next_back().map(latin1);
    if scope
        .peer
        .is_some_and(|peer| peer.ip() == Ipv4Addr::LOCALHOST)
    {
        let schemes = ["http", "https", "ws", "wss"];
        if let Some(scheme) = last("x-forwarded-proto") {
            if schemes.contains(&scheme.trim()) {
                scope.scheme = scheme.trim().into();
            }
        }
        if let Some(chain) = last("x-forwarded-for") {
            let trusted = |name: &&str| ip_address(name) == Some(Ipv4Addr::LOCALHOST.into());
            let hosts: Vec<_> = chain.split(',').map(str::trim).collect();
            let named = hosts.iter().rev().find(|name| !trusted(name));
            let host = named.or(hosts.first()).filter(|host| !host.is_empty());
            if let Some(host) = host {
                scope.client = (*host).to_owned();
            }
        }
    }
    if scope.scheme.is_empty() {
        scope.scheme = "http".into();
    }
    if websocket && scope.scheme.starts_with("http") {
        scope.scheme = scope.scheme.replacen("http", "ws", 1);
    }
}

impl Gate {
    pub(super) fn around(self, app: &Arc<App>, inner: Router) -> Router {
        let (app, gate) = (app.clone(), Arc::new(self));
        inner.layer(from_fn(move |request: Request, next: Next| {
            let (app, gate) = (app.clone(), gate.clone());
            async move { gate.pass(&app, request, next).await }
        }))
    }

    fn on_tailnet(&self, address: &str) -> bool {
        // An address that is none came from somewhere else.
        ip_address(address).is_none_or(|ip| {
            let ip = ip.to_canonical();
            self.tailnet.iter().any(|network| network.has(ip))
        })
    }

    /// The accepted socket decides. A tailnet address on [ports].agent_pipe signs in too: a host that binds it wider,
    /// or an older forward that names its caller.
    pub(super) fn through_tailnet(&self, scope: &Scope) -> bool {
        let Some(server) = scope.server else {
            return false; // the unix socket, which checks the caller's uid
        };
        let here = server.ip().to_string();
        let ends = [&here, &scope.client];
        server.port() != self.local_port
            || scope.client != here
                && ends
                    .iter()
                    .any(|end| !end.is_empty() && self.on_tailnet(end))
    }

    /// [ports].agent_pipe bound wider than loopback: a caller that is neither loopback, this machine's own address nor a
    /// program here (the kernel answers) is another machine, tailnet or not.
    async fn off_box(&self, scope: &Scope) -> bool {
        let (Some(server), Some(peer)) = (scope.server, scope.peer) else {
            return false;
        };
        server.port() == self.local_port
            && !loopback(peer.ip())
            && peer.ip() != server.ip()
            && owner(peer, server).await.is_none()
    }

    async fn pass(&self, app: &Arc<App>, request: Request, next: Next) -> Response {
        let (mut conn, body) = request.into_parts();
        let websocket = is_websocket(&conn.headers);
        // A request the accept loop did not mark counts as another machine's.
        let known = conn.extensions.get::<Scope>().is_some();
        let headers = conn.headers.clone();
        mark(&mut conn, |scope| {
            forwarded(&headers, websocket, scope);
            scope.offer = WITHOUT_PASSWORD.into();
        });
        let here = known && !self.through_tailnet(scope(&conn));
        let serve =
            |conn: Parts, body: Body, door: Option<&Forward>| -> BoxFuture<'static, Response> {
                let request = Request::from_parts(conn, body);
                match door {
                    Some(door) => door.call(request),
                    None => Box::pin(next.run(request)),
                }
            };
        let refused = |why: &str| {
            if websocket {
                closed()
            } else {
                refuse(why, 403)
            }
        };
        let sign_in_first = |headers: &[(HeaderName, &str)]| {
            let error = json!({"error": "sign in to the MiOS Portal first"});
            json_answer(401, &error, headers)
        };

        if here && self.off_box(scope(&conn)).await {
            // Another machine, not through the tailnet: no sign-in pages, only a session or a proof it already holds.
            mark(&mut conn, |scope| scope.tailnet = true);
            let own = own_page(&conn); // another site's page carries the cookie too
            let session = match own {
                true => signed_in(app, &conn).await,
                false => None,
            };
            if let Some(session) = session.filter(operates) {
                let still = session_still(app, &conn);
                admit(&mut conn, &session["username"], None);
                return self.hold(conn, still, |conn| serve(conn, body, None)).await;
            }
            if let Some((principal, still)) = proof(app, &conn, own).await {
                admit(&mut conn, &principal["principal"], Some(&principal));
                return self.hold(conn, still, |conn| serve(conn, body, None)).await;
            }
            return match websocket {
                true => closed(),
                false => sign_in_first(&[(header::WWW_AUTHENTICATE, "Bearer")]),
            };
        }
        if here {
            // No browser opens the unix socket.
            if scope(&conn).server.is_some() && website(app, &conn) {
                return refused("a website may not use this");
            }
            return serve(conn, body, None).await;
        }

        let path = conn.uri.path().to_owned();
        let resumes = path == "/login"
            && conn.method == Method::GET
            && cookie(&conn, &own_cookie(&conn, devices::COOKIE))
                .is_some_and(|held| !held.is_empty());
        let people = shared_login::enabled(app);
        mark(&mut conn, |scope| {
            scope.tailnet = true;
            scope.people = people;
            scope.offer += r#"<div class="hint">You then allow this device where you are already signed in.</div>"#;
            if resumes {
                scope.offer += r#"<p><a href="/portal/device">Resume device sign-in</a></p>"#;
            }
        });
        if conn.headers.contains_key("tailscale-funnel-request") {
            return refused("tailnet only"); // published to the internet: not even the login page
        }
        let own = own_page(&conn);
        let door = scope(&conn)
            .server
            .and_then(|server| self.doors.get(&server.port()));
        let mesh = door.is_none() && !own && !websocket && mesh_read(app, &conn);
        if mesh && conn.method == Method::OPTIONS {
            return serve(conn, body, None).await; // a preflight carries no session and gets no data
        }
        // The Portal's service worker must not take over another service's address.
        if own
            && !websocket
            && SIGN_IN_PATHS.contains(&path.as_str())
            && !(door.is_some() && path == "/sw.js")
        {
            if path == "/portal/login" && conn.method == Method::POST {
                return tailnet_login(app, &conn, body).await;
            }
            let from = header_text(&conn.headers, "sec-fetch-site");
            let from = from.as_deref().unwrap_or("none");
            if path == "/portal/logout"
                && ["none", "same-origin"].contains(&from)
                && !log_out(app, &conn).await
            {
                return page(NO_ANSWER, 503); // keep the cookie: the person can try again
            }
            return serve(conn, body, None).await;
        }
        let session = match own || mesh {
            true => signed_in(app, &conn).await,
            false => Some(json!({})),
        };
        if let Some(session) = session.as_ref().filter(|session| operates(session)) {
            let still = session_still(app, &conn);
            admit(&mut conn, &session["username"], None);
            // The Portal passes headers on, and nobody behind it may see its token.
            let last = tokens(&conn).pop().unwrap_or_default();
            if session["id"] == hash(&last) {
                conn.headers.remove(header::AUTHORIZATION);
            }
            return self.hold(conn, still, |conn| serve(conn, body, door)).await;
        }
        let person = session.as_ref().filter(|session| py::truthy(session));
        if let (Some(session), true, None) = (person, own, door) {
            // Not an administrator: their own Portal, as their account.
            if let Some(theirs) = portal_person::forward_for(app, session) {
                let (app, asks, login) = (app.clone(), Arc::new(conn.clone()), session.clone());
                let still: Still = Arc::new(move || {
                    let (app, asks, login) = (app.clone(), asks.clone(), login.clone());
                    Box::pin(async move {
                        let again = signed_in(&app, &asks).await;
                        portal_person::still_signed_in(&login, again.as_ref())
                    })
                });
                mark(&mut conn, |scope| {
                    scope.username = text_of(&session["username"])
                });
                return self
                    .hold(conn, still, |conn| serve(conn, body, Some(&theirs)))
                    .await;
            }
        }
        if door.is_none() {
            if let Some((principal, still)) = proof(app, &conn, own).await {
                admit(&mut conn, &principal["principal"], Some(&principal));
                return self.hold(conn, still, |conn| serve(conn, body, None)).await;
            }
        }
        if websocket {
            return closed();
        }
        let accept = header_text(&conn.headers, "accept").unwrap_or_default();
        let browser = conn.method == Method::GET && accept.contains("text/html");
        let mut response = match (&session, person) {
            (None, _) if browser => page(NO_ANSWER, 503),
            (None, _) => refuse("temporarily_unavailable", 503),
            (_, Some(session)) if browser => {
                let host = header_text(&conn.headers, "host").unwrap_or_default();
                portal_person::person_home(app, session, &host, 403)
            }
            (_, Some(_)) => refuse("administrators only", 403),
            // Another page must not sign the person out either.
            _ if browser && own => {
                let mut response = redirect("/login");
                forget(&mut response, &conn);
                response
            }
            _ => sign_in_first(&[]),
        };
        if mesh {
            // The other Portal's page can tell "sign in here" from "does not answer".
            let origin = header_text(&conn.headers, "origin").unwrap_or_default();
            for (name, value) in portal_home::cors_headers(&origin) {
                if let (Ok(name), Ok(value)) = (HeaderName::try_from(name), value.parse()) {
                    response.headers_mut().insert(name, value);
                }
            }
        }
        response
    }

    /// Serves an admitted request until its sign-in ends: a terminal can stay open for days.
    async fn hold(
        &self,
        conn: Parts,
        still: Still,
        serve: impl FnOnce(Parts) -> BoxFuture<'static, Response>,
    ) -> Response {
        let cut = scope(&conn).cut.clone();
        let ended = match is_websocket(&conn.headers) {
            true => closed,
            false => {
                || (StatusCode::INTERNAL_SERVER_ERROR, "Internal Server Error").into_response()
            }
        };
        while_held(serve(conn), (still, self.hold), cut, ended, false).await
    }
}

fn text_of(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// Marks a request as signed in under this name, `principal` being what proved it when no session did.
fn admit(conn: &mut Parts, name: &Value, principal: Option<&Value>) {
    mark(conn, |scope| {
        scope.signed_in = true;
        scope.username = text_of(name);
        if principal.is_some() {
            scope.principal = principal.cloned();
        }
    });
}

fn session_still(app: &Arc<App>, conn: &Parts) -> Still {
    let (app, conn) = (app.clone(), Arc::new(conn.clone()));
    Arc::new(move || {
        let (app, conn) = (app.clone(), conn.clone());
        Box::pin(async move { signed_in(&app, &conn).await.as_ref().map(operates) })
    })
}

/// Who a caller key or an allowed tailnet identity says the caller is, and how to ask again. Past the gate a caller has
/// the owner's rights, so only a key of scope "full" counts: a narrower one must not become a terminal.
async fn proof(app: &Arc<App>, conn: &Parts, own: bool) -> Option<(Value, Still)> {
    let policy = authn::offbox_policy(app);
    let token = credential(&conn.headers);
    if !token.is_empty() && policy.accept.contains("caller_key") {
        let full = |app: &Arc<App>, token: &str| {
            authn::check_inbound_principal(app, token).filter(|found| found["scope"] == "full")
        };
        if let Some(principal) = full(app, &token) {
            let app = app.clone();
            let still: Still = Arc::new(move || {
                let holds = full(&app, &token).is_some();
                Box::pin(async move { Some(holds) })
            });
            return Some((principal, still));
        }
    }
    if !policy.accept.contains("whois")
        || policy.users.is_empty() && policy.tags.is_empty()
        || !own
        || !authn::named_by_us(app, &conn.headers)
    {
        return None;
    }
    let scope = scope(conn);
    let (peer, here) = (scope.peer?, scope.server?);
    let address = if loopback(peer.ip()) {
        // A proxy: its X-Forwarded-For counts only when the kernel says it is tailscaled.
        if !blocking(move || authn::from_tailscaled(peer, here)).await? {
            return None;
        }
        scope.client.clone()
    } else {
        peer.ip().to_string()
    };
    let found = authn::whois(&address, &policy.socket).await;
    let who = authn::whois_identity(found.as_ref(), &policy);
    if who.is_empty() {
        return None;
    }
    let principal = json!({"principal": who, "via": "tailscale-whois"});
    let app = app.clone();
    let still: Still = Arc::new(move || {
        let (app, address, who) = (app.clone(), address.clone(), who.clone());
        Box::pin(async move {
            let policy = authn::offbox_policy(&app);
            let found = authn::whois(&address, &policy.socket).await;
            Some(authn::whois_identity(found.as_ref(), &policy) == who)
        })
    });
    Some((principal, still))
}

// ---- the gate for this machine's accounts ------------------------------------------------------

/// `LocalCallers`, the layer between `tailnet_sign_in` and the routes: only an account of this machine that may use the
/// MiOS tools gets through, and an MCP session stays with its account. Requests `tailnet_sign_in` admitted, /portal/session
/// and `dock_pins::DESKTOP_PATHS` pass unchecked. Decisions and refusals are `mios_callers::admit` and `refusal`.
pub fn local_callers(inner: Router) -> Router {
    let seal = Seal::new().map(Arc::new);
    if let Err(why) = &seal {
        crate::error!("no local account is admitted: no key for its sessions ({why})");
    }
    let seal = seal.ok();
    inner.layer(from_fn(move |request: Request, next: Next| {
        let seal = seal.clone();
        async move {
            match seal {
                Some(seal) => local_only(seal, request, next).await,
                None => refuse("temporarily_unavailable", 503),
            }
        }
    }))
}

async fn local_only(seal: Arc<Seal>, request: Request, next: Next) -> Response {
    let (mut conn, body) = request.into_parts();
    let scope = conn.extensions.get::<Scope>().cloned();
    // Of several headers each holds.
    let held = conn.headers.get_all(mios_callers::WITHOUT);
    let held: Vec<_> = held.iter().map(latin1).collect();
    let without = (!held.is_empty()).then(|| held.join(","));
    if scope.as_ref().is_some_and(|scope| scope.tailnet)
        || conn.uri.path() == "/portal/session"
        || dock_pins::DESKTOP_PATHS.contains(&conn.uri.path())
    {
        // Another MiOS machine says what its caller may not do. It only takes away, so anyone may say it.
        let work = async move {
            without.map(|without| ctx::set(Without(without)));
            next.run(Request::from_parts(conn, body)).await
        };
        return ctx::scope(work).await;
    }
    let websocket = is_websocket(&conn.headers);
    let refused = move |why: Refusal| {
        let status = why.status();
        let kind = (header::CONTENT_TYPE, "application/json");
        let ask = (header::WWW_AUTHENTICATE, "Bearer");
        let headers = [kind, ask];
        let headers = &headers[..1 + usize::from(status == 401)];
        match websocket {
            true => closed(),
            false => respond(status, headers, why.body()),
        }
    };
    let on_unix = |scope: &Scope| scope.is_unix_socket || scope.server.is_none();
    if websocket && scope.as_ref().is_none_or(on_unix) {
        return refused(Refusal::Account); // the unix socket serves requests only
    }
    const SESSION: HeaderName = HeaderName::from_static("mcp-session-id");
    let sealed = header_text(&conn.headers, SESSION.as_str());
    let scope = scope.unwrap_or_default();
    let (cut, opens) = (scope.cut.clone(), seal.clone());
    let decide = blocking(move || {
        let caller = caller_of(&scope);
        let admitted = mios_callers::admit(&opens, caller, sealed.as_deref())?;
        caller
            .map(|caller| (caller, admitted))
            .ok_or(Refusal::Account)
    });
    let patience = blocking(mios_callers::patience).await;
    let decided = tokio::time::timeout(patience.unwrap_or(mios_callers::ANSWER * 2), decide).await;
    let (caller, session) = match decided.ok().flatten() {
        Some(Ok(admitted)) => admitted,
        Some(Err(why)) => return refused(why),
        None => return refused(Refusal::Database),
    };
    if let Some(session) = session.and_then(|session| HeaderValue::try_from(session).ok()) {
        conn.headers.insert(SESSION, session);
    }
    mark(&mut conn, |scope| scope.caller = Some(caller.0));
    let still: Still = Arc::new(move || {
        Box::pin(async move { blocking(move || mios_callers::may_use_tools(caller)).await? })
    });
    let hold = Hold {
        recheck: mios_callers::RECHECK,
        answer: mios_callers::ANSWER,
        grace: Duration::ZERO,
    };
    // `while_held` gives it a context of its own.
    let work = async move {
        if let Some(without) = without {
            ctx::set(Without(without));
        }
        next.run(Request::from_parts(conn, body)).await
    };
    let mut response =
        while_held(work, (still, hold), cut, || refused(Refusal::Account), true).await;
    let whose = caller.0.to_string();
    for (name, value) in response.headers_mut().iter_mut() {
        if *name == SESSION {
            let sealed = seal.close(&latin1(value), &[&whose]);
            if let Ok(sealed) = HeaderValue::try_from(sealed) {
                *value = sealed;
            }
        }
    }
    response
}

/// The account behind a connection: from the socket, or by its peer credentials on a unix one. A request without a
/// `Scope` has neither.
pub(super) fn caller_of(scope: &Scope) -> Option<Caller> {
    match (scope.server, scope.peer) {
        (Some(here), Some(peer)) => mios_callers::owner(peer, here),
        _ => scope.peercred.map(|(_pid, uid, _gid)| (uid, 0)),
    }
}

/// `LocalCallers.caller`: the user number and control group behind a request's socket, None when the kernel names nobody,
/// and whether that account may use the MiOS tools, None when PostgreSQL gives no answer.
pub fn local_caller(conn: &Parts) -> BoxFuture<'_, (Option<Caller>, Option<bool>)> {
    let scope = scope(conn).clone();
    Box::pin(async move {
        blocking(move || match caller_of(&scope) {
            Some(caller) => (Some(caller), mios_callers::may_use_tools(caller)),
            None => (None, Some(false)),
        })
        .await
        .unwrap_or((None, None))
    })
}

/// A read of MESH_READS, or its preflight, from the page of another machine's Portal.
fn mesh_read(app: &Arc<App>, conn: &Parts) -> bool {
    let sent = |name: &str| header_text(&conn.headers, name).unwrap_or_default();
    MESH_READS.contains(&conn.uri.path())
        && [Method::GET, Method::OPTIONS].contains(&conn.method)
        && portal_home::origin_allowed(app, &sent("origin"), &sent("host"))
}

/// Whether a page in a browser on this machine sent this, and not the Portal's own. The kernel takes it for the person
/// who runs the browser. But a page cannot hide its Origin, and a name its owner points at this machine is none of ours.
fn website(app: &Arc<App>, conn: &Parts) -> bool {
    let origin = header_text(&conn.headers, "origin").unwrap_or_default();
    // Any other scheme is the browser itself.
    if !own_page(conn) && ["", "http", "https"].contains(&Url::of(&origin).scheme.as_str()) {
        return true;
    }
    let host = requested_host(&conn.headers);
    // Only a name can be pointed at another machine.
    ip_address(&host).is_none()
        && (host.is_empty() || host != authn::machine_name())
        && !authn::allowlisted(app, &host)
}
