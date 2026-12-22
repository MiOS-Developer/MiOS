// AI-hint: The Portal as the login of the other MiOS services: who is signed in, and the authorization flow that gives a program a token for one service.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/agent-pipe/mios_pipe/auth.py
use super::*;
use axum::routing::{get, post};

/// The programs' codes, and how many programs nobody allowed yet are kept: anyone on the tailnet may register one.
const CODE_TTL_S: f64 = 60.0;
const MAX_UNUSED_CLIENTS: i64 = 1000;

// ---- the login of the other services -----------------------------------------------------------
//
// They ask /portal/session about each request. A program gets a token for one service's address through the MCP
// authorization flow (OAuth 2.1 with PKCE). The programs and their single-use codes are in PostgreSQL, and no answer
// from it refuses.

/// Python's `signin_router`: /portal/session, /portal/administrator and the authorization flow for programs.
pub fn router() -> Router<Arc<App>> {
    Router::new()
        .route("/portal/session", get(portal_session))
        .route("/portal/administrator", get(portal_administrator))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth_metadata),
        )
        .route("/portal/register", post(oauth_register))
        .route(
            "/portal/authorize",
            get(oauth_authorize).post(oauth_authorize),
        )
        .route("/portal/token", post(oauth_token))
}

/// The Portal's public address, and the addresses a program may ask for, as mios-tailscale-sync wrote them for this
/// tailnet ([mcp.gateway].settings). Without them no program can sign in.
async fn public(app: &Arc<App>) -> Option<(String, HashSet<String>)> {
    let mcp = toml_section(app, "mcp");
    let text = tokio::fs::read(mcp["gateway"]["settings"].as_str()?).await;
    let known: Value = serde_json::from_slice(&text.ok()?).ok()?;
    let (portal, host) = (known["sign_in"].as_str()?, known["host"].as_str()?);
    let paths = known["backends"].as_object()?.keys();
    let resources = paths.map(|path| format!("https://{host}{path}")).collect();
    (!portal.is_empty()).then(|| (portal.to_owned(), resources))
}

fn printable(text: &str) -> bool {
    text.bytes().all(|byte| (b' '..=b'~').contains(&byte))
}

/// A callback a program may register: https, or http on the person's own device. Nothing before an @.
pub(super) fn redirect_ok(uri: &str) -> bool {
    let to = Url::of(uri);
    uri.len() <= 500
        && printable(uri)
        && to.fragment.is_empty()
        && !to.netloc.contains('@')
        && (to.scheme == "https" && to.hostname().is_some() || to.on_this_device())
}

/// Exactly the registered callback; on the person's own device any port (RFC 8252).
pub(super) fn same_redirect(asked: &str, registered: &str) -> bool {
    let elsewhere = |url: &Url| Url {
        netloc: String::new(),
        ..url.clone()
    };
    let (a, r) = (Url::of(asked), Url::of(registered));
    asked == registered
        || r.on_this_device() && a.hostname() == r.hostname() && elsewhere(&a) == elsewhere(&r)
}

fn url_safe(text: &str, more: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c) || more.contains(c))
}

/// Who is signed in: for a service on this machine, about one of its requests.
async fn portal_session(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, _) = request.into_parts();
    if scope(&conn).tailnet {
        return refuse("this machine only", 404);
    }
    let found = match query(&conn).get("host").filter(|host| !host.is_empty()) {
        Some(host) => session(&app, &bearer(&conn.headers), host).await,
        None => signed_in(&app, &conn).await,
    };
    match found {
        Some(session) if py::truthy(&session) => {
            let admin = py::truthy(&session["is_admin"]);
            let who = json!({"signed_in": true, "user": session["username"], "admin": admin});
            json_answer(200, &who, &[NO_STORE])
        }
        found => {
            let status = if found.is_none() { 503 } else { 401 };
            json_answer(status, &json!({"signed_in": false}), &[])
        }
    }
}

/// Whether this user number is an administrator: for the other tool servers of this machine (mios_callers).
async fn portal_administrator(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, _) = request.into_parts();
    let asked = query(&conn).remove("uid");
    let whole = |text: &String| {
        let text = text.trim();
        let (number, zeros) = text.split_once('.').unwrap_or((text, "0"));
        let whole = !zeros.is_empty() && zeros.bytes().all(|digit| digit == b'0');
        number.parse::<i64>().ok().filter(|_| whole)
    };
    let Some(uid) = asked.as_ref().and_then(whole) else {
        let (kind, why) = match asked {
            None => ("missing", "Field required"),
            Some(_) => (
                "int_parsing",
                "Input should be a valid integer, unable to parse string as an integer",
            ),
        };
        let error = json!({"type": kind, "loc": ["query", "uid"], "msg": why, "input": asked});
        return json_answer(422, &json!({ "detail": [error] }), &[]);
    };
    if scope(&conn).tailnet {
        return refuse("this machine only", 404);
    }
    let sql =
        "SELECT 1 FROM account WHERE uid = %(uid)s AND kind = 'user' AND enabled AND is_admin";
    match db(&app, sql, Some(&json!({ "uid": uid }))).await {
        None => refuse("temporarily_unavailable", 503),
        Some(rows) => json_answer(200, &json!({"admin": !rows.is_empty()}), &[NO_STORE]),
    }
}

async fn oauth_metadata(State(app): State<Arc<App>>) -> Response {
    let Some((here, _resources)) = public(&app).await else {
        return refuse("temporarily_unavailable", 503);
    };
    let known = json!({
        "issuer": here,
        "authorization_endpoint": format!("{here}/portal/authorize"),
        "token_endpoint": format!("{here}/portal/token"),
        "registration_endpoint": format!("{here}/portal/register"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "authorization_response_iss_parameter_supported": true,
    });
    json_answer(200, &known, &[])
}

/// A program registers the exact callbacks its codes may go to.
async fn oauth_register(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, body) = request.into_parts();
    let body = match whole(&conn, body).await {
        Ok(body) => body,
        Err(refused) => return refused,
    };
    let asked: Value = serde_json::from_slice(&body).unwrap_or_default();
    let redirects = &asked["redirect_uris"];
    let ok = redirects.as_array().is_some_and(|uris| {
        (1..=10).contains(&uris.len())
            && uris.iter().all(|uri| uri.as_str().is_some_and(redirect_ok))
    });
    if !ok {
        return refuse("invalid_redirect_uri", 400);
    }
    let client = py::uuid_hex();
    let program = json!({"id": client, "uris": py::dumps(redirects), "now": py::now()});
    let sql = "INSERT INTO portal_client (client_id, redirect_uris, created, allowed) VALUES (%(id)s, %(uris)s, %(now)s, 0)";
    if db(&app, sql, Some(&program)).await.is_none() {
        return refuse("temporarily_unavailable", 503);
    }
    db(
        &app,
        "DELETE FROM portal_client WHERE allowed = 0 AND client_id NOT IN (SELECT client_id FROM portal_client\
         \x20WHERE allowed = 0 ORDER BY created DESC LIMIT %(keep)s)",
        Some(&json!({ "keep": MAX_UNUSED_CLIENTS })),
    )
    .await;
    let made = json!({
        "client_id": client,
        "redirect_uris": redirects,
        "token_endpoint_auth_method": "none",
        "grant_types": ["authorization_code"],
        "response_types": ["code"],
    });
    json_answer(201, &made, &[NO_STORE])
}

/// Ask the signed-in person, then send a single-use code to the program's registered callback. A request that is wrong in
/// any way stays here: an error is never forwarded to a callback nobody vetted.
async fn oauth_authorize(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, _) = request.into_parts();
    let ask = query(&conn);
    let asked = |name: &str| ask.get(name).map_or("", String::as_str);
    let Some((here, resources)) = public(&app).await else {
        return page("<p>This machine does not know its own address on the tailnet yet. Try again in a few minutes.</p>", 503);
    };
    let (client, back, resource) = (asked("client_id"), asked("redirect_uri"), asked("resource"));
    let challenge = asked("code_challenge");
    if client.is_empty()
        || !printable(client)
        || !redirect_ok(back)
        || !resources.contains(resource)
        || challenge.len() != 43
        || !url_safe(challenge, "")
        || asked("response_type") != "code"
        || asked("code_challenge_method") != "S256"
        || !own_page(&conn)
    {
        return page(
            "<p>This program asked for a MiOS sign-in in a way MiOS does not accept.</p>",
            400,
        );
    }
    let program = json!({ "id": client });
    let sql = "SELECT redirect_uris FROM portal_client WHERE client_id = %(id)s";
    let Some(rows) = db(&app, sql, Some(&program)).await else {
        return page(NO_ANSWER, 503);
    };
    let Some(row) = rows.first() else {
        let own_list = match shared_login::enabled(&app) {
            true => "",
            false => " Each machine keeps its own list of programs.",
        };
        let text = format!(
            "<p>This MiOS machine does not know this program.{own_list}</p>\
             <p>Remove the saved MiOS login in the program, then connect it again.</p>"
        );
        return page(&text, 400);
    };
    let registered = row["redirect_uris"].as_str().unwrap_or_default();
    let registered: Vec<String> = serde_json::from_str(registered).unwrap_or_default();
    if !registered.iter().any(|uri| same_redirect(back, uri)) {
        return page(
            "<p>This program asked for an answer at an address it did not register.</p>",
            400,
        );
    }
    let Some(session) = signed_in(&app, &conn).await else {
        return page(NO_ANSWER, 503);
    };
    if !py::truthy(&session) {
        let mut response = redirect("/login");
        forget(&mut response, &conn);
        let page = format!(
            "{}?{}",
            conn.uri.path(),
            conn.uri.query().unwrap_or_default()
        );
        let start = format!("mios_next={}; HttpOnly; Max-Age=600", quote_cookie(&page));
        set_cookie(&mut response, &conn, &start, "/portal");
        return response;
    }
    let to = Url::of(back);
    if conn.method != Method::POST {
        let who = match to.hostname() {
            Some(host) if !LOOPBACK.contains(&host.as_str()) => {
                format!("The website <b>{}</b>", escape(&host))
            }
            _ => "A program on this device".into(),
        };
        let service = escape(resource.strip_prefix("https://").unwrap_or(resource));
        let person = escape(session["username"].as_str().unwrap_or_default());
        let text = format!(
            "<h1>Allow this program?</h1><p>{who} asks to use <b>{service}</b> as <b>{person}</b>.</p>\
             <form method=\"post\"><button>Allow</button></form>\
             <p>If you did not start this, close the page.</p>"
        );
        return page(&text, 200);
    }
    let (code, now) = (random_token(), py::now());
    let old = json!({ "now": now });
    db(
        &app,
        "DELETE FROM portal_code WHERE expires < %(now)s",
        Some(&old),
    )
    .await;
    let made = json!({
        "code": hash(&code),
        "id": client,
        "back": back,
        "resource": resource,
        "challenge": challenge,
        "login": session["id"],
        "expires": now + CODE_TTL_S,
    });
    let sql = "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires) VALUES\
               \x20(%(code)s, %(id)s, %(back)s, %(resource)s, %(challenge)s, %(login)s, %(expires)s)";
    let allow = "UPDATE portal_client SET allowed = 1 WHERE client_id = %(id)s";
    if db(&app, sql, Some(&made)).await.is_none() || db(&app, allow, Some(&program)).await.is_none()
    {
        return page(NO_ANSWER, 503);
    }
    let field = |text: &str| quote(text, " ").replace(' ', "+");
    let mut answer = format!("code={}&iss={}", field(&code), field(&here));
    if let Some(state) = ask.get("state") {
        answer += &format!("&state={}", field(state));
    }
    let join = if to.query.is_empty() { '?' } else { '&' };
    redirect(&format!("{back}{join}{answer}"))
}

/// Change a code for a token that works for one service. Only the program, callback, resource and proof it was made for
/// can use it, and only while the login it came from lasts.
async fn oauth_token(State(app): State<Arc<App>>, request: Request) -> Response {
    let (conn, body) = request.into_parts();
    let form = match form(&conn, body).await {
        Ok(form) => form,
        Err(refused) => return refused,
    };
    let sent = |name: &str| form.get(name).map_or("", String::as_str);
    let code = json!({ "code": hash(sent("code")) });
    // One statement takes the code out, so of two exchanges at once only one finds it, on any machine of this database.
    let rows = db(
        &app,
        "DELETE FROM portal_code WHERE code_hash = %(code)s AND resource <> 'device' RETURNING client_id, redirect_uri,\
         \x20resource, challenge, login, expires",
        Some(&code),
    );
    let Some(rows) = rows.await else {
        return refuse("temporarily_unavailable", 503);
    };
    let (verifier, now) = (sent("code_verifier"), py::now());
    let proof = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    let fits = |row: &&Value| {
        row["expires"].as_f64().is_some_and(|end| end > now)
            && sent("grant_type") == "authorization_code"
            && ["client_id", "redirect_uri", "resource"]
                .iter()
                .all(|name| {
                    form.get(*name)
                        .is_some_and(|value| row[name] == value.as_str())
                })
            && (43..=128).contains(&verifier.len())
            && url_safe(verifier, ".~")
            && same(&proof, row["challenge"].as_str().unwrap_or_default())
    };
    let Some(row) = rows.first().filter(fits) else {
        return refuse("invalid_grant", 400);
    };
    let resource = row["resource"].as_str().unwrap_or_default();
    let service = resource.strip_prefix("https://").unwrap_or(resource);
    let text = random_token();
    let token = match shared_login::enabled(&app) {
        true => text,
        false => format!("{text}.{}", signature(&app, &text, service)),
    };
    let access = json!({
        "id": hash(&token),
        "host": service,
        "login": row["login"],
        "now": now,
        "end": now + app.part::<Portal>().session_ttl as f64,
    });
    let made = db(
        &app,
        "INSERT INTO portal_session (id, login, host, username, password, expires) SELECT CAST(%(id)s AS text),\
         \x20id, CAST(%(host)s AS text), username, password, CASE WHEN expires < %(end)s THEN expires ELSE %(end)s END\
         \x20FROM portal_session WHERE id = %(login)s AND expires > %(now)s RETURNING expires",
        Some(&access),
    );
    let Some(made) = made.await else {
        return refuse("temporarily_unavailable", 503);
    };
    let Some(expires) = made.first().and_then(|row| row["expires"].as_f64()) else {
        return refuse("invalid_grant", 400);
    };
    let answer = json!({
        "access_token": token,
        "token_type": "Bearer",
        "expires_in": (expires - now) as i64,
    });
    json_answer(200, &answer, &[NO_STORE])
}
