// AI-hint: Tests of the sign-in over an in-memory stand-in for its PostgreSQL tables: who gets in from where, how long, and what a program's token opens.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/agent-pipe/test_mios_portal.py, usr/lib/mios/agent-pipe/test_mios_devices.py
use super::{
    gate::*,
    oauth::{redirect_ok, same_redirect},
    *,
};
use crate::shared_login::SharedLogin;
use axum::{middleware::from_fn_with_state, routing::any};
use futures_util::StreamExt;
use tower::ServiceExt;

const HOST: &str = "portal.tail0000.ts.net";
const ORIGIN: &str = "https://portal.tail0000.ts.net";
const AI: &str = "ai.tail0000.ts.net";
/// `_sha512_crypt("own pässword")` and `_sha512_crypt("mios")` of the Python.
const OWN_PASSWORD: &str = "$6$saltsalt$kiU7aboT9f2Y10tZWIvHh1E129NyxYtjkYOHlYNG0KBR8bF.av7FNmWcVQyMpgL6/rwJ1bFtUNuusLBSmxQFa/";

#[derive(Default)]
struct Tables {
    accounts: Vec<Value>,
    sessions: Vec<Value>,
    clients: Vec<Value>,
    codes: Vec<Value>,
}

type Change = fn(&mut Tables);

/// The sign-in's statements on lists. Not a database test.
#[derive(Default)]
pub(super) struct Store {
    tables: Mutex<Option<Tables>>,
    down: std::sync::atomic::AtomicBool,
}

impl Part for Store {
    fn build(_app: &App) -> Self {
        Self::default()
    }
}

fn take(rows: &mut Vec<Value>, out: impl Fn(&Value) -> bool) -> Vec<Value> {
    let (taken, kept) = std::mem::take(rows).into_iter().partition(out);
    *rows = kept;
    taken
}

impl Store {
    /// None when this App has no such store; then `db` asks PostgreSQL.
    pub(super) fn answer(&self, sql: &str, params: Option<&Value>) -> Option<Option<Vec<Value>>> {
        let mut tables = self.tables.lock().unwrap();
        let t = tables.as_mut()?;
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Some(None);
        }
        let p = params.cloned().unwrap_or_default();
        let before = |row: &Value, end: &Value| row["expires"].as_f64() < end.as_f64();
        let account = |row: &&Value| row["enabled"] == true && !row["password_hash"].is_null();
        let words: Vec<_> = sql.split_whitespace().take(3).collect();
        let rows = match (words.join(" ").as_str(), sql) {
            ("SELECT l.id, l.username,", _) => {
                let token = t.sessions.iter().find(|row| row["id"] == p["id"]);
                let login = token.and_then(|t0| t.sessions.iter().find(|l| l["id"] == t0["login"]));
                let person = login.and_then(|login| {
                    let mut people = t.accounts.iter().filter(account);
                    people.find(|person| person["name"] == login["username"])
                });
                let joined = token
                    .zip(login)
                    .zip(person)
                    .map(|((token, login), person)| {
                        let mut row = person.clone();
                        for key in ["id", "username", "password"] {
                            row[key] = login[key].clone();
                        }
                        row["expires"] = token["expires"].clone();
                        row["host"] = token["host"].clone();
                        row
                    });
                joined.into_iter().collect()
            }
            (_, sql) if sql.contains("FROM account WHERE name") => {
                let mut people = t.accounts.iter().filter(account);
                people
                    .find(|row| row["name"] == p["user"])
                    .cloned()
                    .into_iter()
                    .collect()
            }
            (_, sql) if sql.contains("FROM account WHERE uid") => {
                let admin = |row: &&Value| row["uid"] == p["uid"] && row["is_admin"] == true;
                t.accounts.iter().filter(admin).cloned().collect()
            }
            ("DELETE FROM portal_session", sql) if sql.contains("expires <") => {
                take(&mut t.sessions, |row| before(row, &p["now"]));
                vec![]
            }
            ("DELETE FROM portal_session", _) => {
                take(&mut t.sessions, |row| row["id"] == p["id"]);
                vec![]
            }
            ("INSERT INTO portal_session", sql) if sql.contains("VALUES") => {
                let mut row = p.clone();
                (row["login"], row["host"], row["username"]) =
                    (p["id"].clone(), "".into(), p["user"].clone());
                t.sessions.push(row);
                vec![]
            }
            ("INSERT INTO portal_session", _) => {
                let login = t.sessions.iter().find(|row| row["id"] == p["login"]);
                let made =
                    login.filter(|row| before(&json!({"expires": p["now"]}), &row["expires"]));
                let made = made.map(|login| {
                    let mut row = login.clone();
                    (row["id"], row["host"]) = (p["id"].clone(), p["host"].clone());
                    if !before(login, &p["end"]) {
                        row["expires"] = p["end"].clone();
                    }
                    row
                });
                t.sessions.extend(made.clone());
                made.into_iter().collect()
            }
            ("INSERT INTO portal_client", _) => {
                let mut row = p.clone();
                (row["client_id"], row["redirect_uris"]) = (p["id"].clone(), p["uris"].clone());
                t.clients.push(row);
                vec![]
            }
            ("SELECT redirect_uris FROM", _) => {
                let known = |row: &&Value| row["client_id"] == p["id"];
                t.clients.iter().filter(known).cloned().collect()
            }
            ("DELETE FROM portal_client" | "UPDATE portal_client SET", _) => vec![],
            ("DELETE FROM portal_code", sql) if sql.contains("expires <") => {
                take(&mut t.codes, |row| before(row, &p["now"]));
                vec![]
            }
            ("DELETE FROM portal_code", _) => {
                take(&mut t.codes, |row| row["code_hash"] == p["code"])
            }
            ("INSERT INTO portal_code", _) => {
                let mut row = p.clone();
                (row["code_hash"], row["client_id"], row["redirect_uri"]) =
                    (p["code"].clone(), p["id"].clone(), p["back"].clone());
                t.codes.push(row);
                vec![]
            }
            (_, sql) => panic!("no such statement here: {sql}"),
        };
        Some(Some(rows))
    }
}

struct Pipe {
    app: Arc<App>,
    router: Router,
    cut: watch::Receiver<bool>,
    scope: Scope,
    _folder: tempfile::TempDir,
}

fn portal_part(user: &str, password: &str) -> Portal {
    Portal {
        toml: Arc::new(json!({})),
        public_host: String::new(),
        password: password.into(),
        user: user.into(),
        require_login: true,
        session_ttl: 604_800,
        secret: b"the key of this test".to_vec(),
        problem: None,
    }
}

impl Pipe {
    /// The gate as the server puts it around its routes, behind a proxy of root's that names a caller on the tailnet.
    fn new(extra: &str) -> Pipe {
        let folder = tempfile::tempdir().unwrap();
        let settings = folder.path().join("mcp-gateway.json");
        let known =
            json!({"host": AI, "sign_in": ORIGIN, "backends": {"/mcp": "", "/mcp/computer": ""}});
        std::fs::write(&settings, known.to_string()).unwrap();
        let shipped = folder.path().join("mios.toml");
        let known = format!(
            "[identity]\ndefault_password = \"shipped\"\n{}",
            crate::approvals::testing::settings("off", true)
        );
        std::fs::write(&shipped, known).unwrap();
        let toml = format!("[mcp.gateway]\nsettings = {:?}\n{extra}", settings);
        let app = App::for_test(
            &toml,
            &[
                ("MIOS_VENDOR_TOML", shipped.to_str().unwrap()),
                (
                    "MIOS_CALLER_KEYS_PATH",
                    folder.path().join("keys.json").to_str().unwrap(),
                ),
                ("PATH", folder.path().to_str().unwrap()),
            ],
        );
        // Shared logins: a token is then plain text, and each person has their own password.
        let servers = Mutex::new(vec!["one".to_owned()]);
        assert!(app.preset(SharedLogin { servers }));
        assert!(app.preset(portal_part("owner", "planted login")));
        let person = |name: &str, uid: u32, meta: Value| {
            json!({"name": name, "uid": uid, "is_admin": uid == 1000, "meta": meta, "enabled": true,
                   "password_hash": OWN_PASSWORD})
        };
        *app.part::<Store>().tables.lock().unwrap() = Some(Tables {
            accounts: vec![
                person("owner", 1000, Value::Null),
                person("chats", 1005, json!({"services": ["open-webui"]})),
                person("anna", 1006, json!({"services": ["portal"]})),
            ],
            ..Tables::default()
        });
        let seen = any(|request: Request| async move {
            let scope = request.extensions().get::<Scope>().unwrap();
            let sent = json!({"signed_in": scope.signed_in, "tailnet": scope.tailnet, "user": scope.username,
                "principal": scope.principal, "offer": scope.offer,
                "authorization": request.headers().get("authorization").map(|v| v.to_str().unwrap())});
            respond(200, &[], sent.to_string())
        });
        let inner = Router::new()
            .route("/v1", seen.clone())
            .route("/login", seen.clone())
            .route("/portal/logout", seen.clone())
            .route("/portal/home/stats", seen)
            .route("/stream", get_stream())
            .route("/terminal", any(|| async { respond(101, &[], ()) }))
            .merge(router().with_state(app.clone()));
        let router = test_gate().around(&app, inner);
        let (sender, cut) = watch::channel(false);
        let scope = Scope {
            scheme: "http".into(),
            server: Some("127.0.0.1:8730".parse().unwrap()),
            peer: Some("127.0.0.1:1".parse().unwrap()), // no program has it: the kernel names nobody
            cut: Some(Arc::new(sender)),
            ..Scope::default()
        };
        Pipe {
            app,
            router,
            cut,
            scope,
            _folder: folder,
        }
    }

    async fn send(&self, path: &str, headers: &[(&str, &str)]) -> Response {
        send(&self.router, &PROXIED, &self.scope, "GET", path, headers).await
    }

    /// Through the tailnet.
    async fn ask(&self, method: &str, path: &str, headers: &[(&str, &str)]) -> Answer {
        parts(send(&self.router, &PROXIED, &self.scope, method, path, headers).await).await
    }

    async fn check(&self, rows: &str) {
        check(&self.router, &PROXIED, &self.scope, rows).await;
    }

    /// The Cookie header after a login, "" when it was refused.
    async fn sign_in(&self, user: &str, password: &str) -> String {
        let form = format!("username={user}&password={}", quote(password, ""));
        let (status, headers, _) = self.ask("POST", "/portal/login", &[("body", &form)]).await;
        assert_eq!(status, 303);
        let cookie = headers.get("set-cookie").map(latin1).unwrap_or_default();
        cookie.split(';').next().unwrap_or_default().to_owned()
    }

    fn change(&self, change: impl FnOnce(&mut Tables)) {
        let store = self.app.part::<Store>();
        change(store.tables.lock().unwrap().as_mut().unwrap());
    }

    fn down(&self, down: bool) {
        let store = self.app.part::<Store>();
        store.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }
}

fn get_stream() -> axum::routing::MethodRouter {
    any(|| async {
        let ticks = futures_util::stream::unfold((), |()| async {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Some((Ok::<_, std::io::Error>("data"), ()))
        });
        respond(200, &[], Body::from_stream(ticks))
    })
}

fn test_gate() -> Gate {
    let millis = Duration::from_millis;
    Gate {
        local_port: 8700,
        tailnet: ["100.64.0.0/10", "fd7a:115c:a1e0::/48"]
            .map(|n| Network::parse(n).unwrap())
            .into(),
        doors: HashMap::new(),
        hold: Hold {
            recheck: millis(100),
            answer: millis(500),
            grace: millis(700),
        },
    }
}

type Answer = (u16, HeaderMap, String);

async fn parts(response: Response) -> Answer {
    let (head, body) = response.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    (head.status.as_u16(), head.headers, body)
}

/// What the proxy adds.
const PROXIED: [(&str, &str); 3] = [
    ("Host", HOST),
    ("X-Forwarded-Proto", "https"),
    ("X-Forwarded-For", "100.64.0.9"),
];
const WEBSOCKET: &str = "Connection: keep-alive, Upgrade | Upgrade: websocket";

/// `usual` headers are those of a request that does not give its own. The one named "body" is the body.
async fn send(
    router: &Router,
    usual: &[(&str, &str)],
    scope: &Scope,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
) -> Response {
    let mut request = axum::http::Request::builder().method(method).uri(path);
    let given = |name: &str| headers.iter().any(|(h, _)| h.eq_ignore_ascii_case(name));
    let usual = usual.iter().filter(|(name, _)| !given(name));
    let mut body = "";
    for (name, value) in usual.chain(headers) {
        match *name {
            "body" => body = value,
            name => request = request.header(name, *value),
        }
    }
    let request = request.extension(scope.clone());
    let request = request.body(Body::from(body.to_owned())).unwrap();
    router.clone().oneshot(request).await.unwrap()
}

/// Rows of `STATUS METHOD PATH | NAME: VALUE | ... => WANT | ...`. A WANT is `@NAME: VALUE` for a header (`@NAME:` for
/// none), `.KEY=JSON` for one value of a JSON body, `~TEXT` for a part of the body, else the whole body.
async fn check(router: &Router, usual: &[(&str, &str)], scope: &Scope, rows: &str) {
    for row in rows.lines().map(str::trim).filter(|row| !row.is_empty()) {
        let (asked, wants) = row.split_once(" => ").unwrap_or((row, ""));
        let mut asked = asked.split(" | ");
        let line: Vec<_> = asked.next().unwrap().split(' ').collect();
        let headers: Vec<_> = asked.map(|h| h.split_once(": ").expect(row)).collect();
        let answer = send(router, usual, scope, line[1], line[2], &headers).await;
        let (status, got, body) = parts(answer).await;
        assert_eq!(status.to_string(), line[0], "{row}\n{body}");
        for want in wants.split(" | ").filter(|want| !want.is_empty()) {
            if let Some(want) = want.strip_prefix('@') {
                let (name, value) = want.split_once(':').unwrap();
                let have = got.get(name).map(latin1).unwrap_or_default();
                assert_eq!(have, value.trim(), "{row}");
            } else if let Some(want) = want.strip_prefix('.') {
                let (key, value) = want.split_once('=').unwrap();
                let body: Value = serde_json::from_str(&body).expect(row);
                let value: Value = serde_json::from_str(value).expect(row);
                assert_eq!(body.get(key), Some(&value), "{row}");
            } else if let Some(want) = want.strip_prefix('~') {
                assert!(body.contains(want), "{row}\n{body}");
            } else {
                assert_eq!(body, want, "{row}");
            }
        }
    }
}

fn direct(server: &str, peer: &str) -> Scope {
    Scope {
        scheme: "http".into(),
        server: Some(server.parse().unwrap()),
        peer: Some(peer.parse().unwrap()),
        cut: Some(Arc::new(watch::channel(false).0)),
        ..Scope::default()
    }
}

// ---- gate.rs -----------------------------------------------------------------------------------

#[tokio::test]
async fn the_gates_let_in_only_whom_they_should() {
    let pipe = Pipe::new("");
    let refused = r#"@set-cookie: | {"error":"sign in to the MiOS Portal first"}"#;
    pipe.check(&format!(
        "401 GET /v1 => {refused}
        401 GET / => {refused}
        401 GET /nothing/here => {refused}
        401 GET /portal/%6cogin => {refused}
        401 GET /portal/session => {refused}
        401 GET /v1 | Authorization: Bearer forged | Cookie: mios_portal=forged.0 | Tailscale-User-Login: owner@example.com | X-Forwarded-For: 127.0.0.1 | Host: localhost
        403 GET /terminal | {WEBSOCKET}
        200 GET /login | Cookie: __Host-mios_device=1.x => ~Resume device sign-in | ~without a password
        403 GET /login | Tailscale-Funnel-Request: ?1"
    ))
    .await;
    let (status, headers, _) = pipe.ask("GET", "/", &[("Accept", "text/html")]).await;
    assert_eq!(
        (status, latin1(&headers["location"])),
        (303, "/login".into())
    );
    let ended = latin1(&headers["set-cookie"]);
    let (start, end) = (
        "__Host-mios_portal=\"\"; expires=",
        " GMT; Max-Age=0; Path=/; SameSite=lax; Secure",
    );
    assert!(ended.starts_with(start) && ended.ends_with(end), "{ended}");

    let session = pipe.sign_in("owner", "own pässword").await;
    let token = session.strip_prefix("__Host-mios_portal=").unwrap();
    let link = "Sec-Fetch-Site: same-site | Sec-Fetch-Mode: navigate";
    // The Portal's own token stays at the gate.
    pipe.check(&format!(
        r#"200 GET /v1 | Cookie: {session} => .user="owner" | .signed_in=true | .authorization=null
        200 GET /v1 | Authorization: Bearer {token} => .user="owner" | .signed_in=true | .authorization=null
        200 GET /v1 | Cookie: {session} | Authorization: Bearer theirs => .authorization="Bearer theirs"
        401 GET /v1 | Cookie: mios_portal={token}
        200 GET /v1 | Cookie: {session} | Origin: {ORIGIN}
        401 GET /v1 | Cookie: {session} | Origin: https://other.tail0000.ts.net
        401 GET /v1 | Cookie: {session} | Origin: http://portal.tail0000.ts.net
        401 GET /v1 | Cookie: {session} | Origin: null
        401 GET /v1 | Cookie: {session} | Sec-Fetch-Site: same-site | Sec-Fetch-Mode: no-cors
        200 GET /v1 | Cookie: {session} | {link}
        403 GET /v1 | Cookie: {session} | Tailscale-Funnel-Request: ?1
        401 GET /portal/proxy/3000/ | Cookie: {session} | {link}
        401 GET /portal/pr%6Fxy/3000/ | Cookie: {session} | {link}
        401 GET /portal/search?q=x | Cookie: {session} | {link}
        101 GET /terminal | {WEBSOCKET} | Cookie: {session} | Origin: {ORIGIN}
        403 GET /terminal | {WEBSOCKET} | Cookie: {session} | Origin: https://other.tail0000.ts.net"#
    ))
    .await;
    // The name ai has several ports, and each signs in for itself.
    for port in ["", ":8178", ":8179", ":8510", ":8800"] {
        let at = format!("{AI}{port}");
        let origin = format!("https://{at}");
        let form = format!("password={}", quote("own pässword", ""));
        let headers = [("Host", &*at), ("Origin", &origin), ("body", &form)];
        let (status, headers, _) = pipe.ask("POST", "/portal/login", &headers).await;
        assert_eq!(status, 303, "{at}");
        let cookie = latin1(&headers["set-cookie"]);
        let own = format!("Host: {at} | Cookie: {}", cookie.split(';').next().unwrap());
        pipe.check(&format!(
            "401 GET /v1 | Host: {at}
            401 POST /inference | Host: {at}
            403 GET /terminal | {WEBSOCKET} | Host: {at}
            200 GET /v1 | {own} | Origin: {origin}
            101 GET /terminal | {WEBSOCKET} | {own} | Origin: {origin}
            401 GET /v1 | {own} | Origin: https://{AI}:9999"
        ))
        .await;
    }

    // A request the server did not mark must sign in.
    let (unmarked, ()) = axum::http::Request::new(()).into_parts();
    assert!(scope(&unmarked).tailnet && !scope(&unmarked).signed_in);
    let alone = local_callers(Router::new().route("/v1", any(|| async { "in" })));
    for (what, router) in [("the gate", &pipe.router), ("local callers", &alone)] {
        let request = axum::http::Request::get("/v1").body(Body::empty()).unwrap();
        let answer = router.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), 401, "unmarked, {what}");
    }

    // A wide bind refuses every other machine; of those on the tailnet, tailscaled is asked who they are.
    let folder = tempfile::tempdir().unwrap();
    let socket = authn::tests::tailscaled(folder.path());
    let pipe = Pipe::new(&format!(
        "[security]\noffbox_accept = [\"caller_key\", \"whois\"]\ntailnet_allow_users = [\"owner@example.com\"]\ntailscaled_socket = {socket:?}"
    ));
    let token = log_in(&pipe.app, "owner", OWN_PASSWORD, "a laptop", &[], 60).await;
    let token = token.unwrap();
    let who = r#"{"principal": "tailnet:owner@example.com", "via": "tailscale-whois"}"#;
    let bearer = "X-Forwarded-For: 127.0.0.1 => @www-authenticate: Bearer";
    let local = "200 GET /v1 | X-Forwarded-For: 127.0.0.1 => .tailnet=false";
    for (server, peer, rows) in [
        (
            "192.168.1.2:8700",
            "192.168.1.50:40000",
            &*format!(
                "401 GET /v1 | {bearer}
                401 GET /login | {bearer}
                401 GET /portal/session | {bearer}
                401 GET /nothing | {bearer}
                403 GET /terminal | {WEBSOCKET}
                200 GET /v1 | Cookie: mios_portal={token} | Origin: http://192.168.1.2:8700
                401 GET /v1 | Cookie: mios_portal={token} | Origin: http://192.168.1.2:9999"
            ),
        ),
        (
            "100.64.0.1:8700",
            "100.64.0.9:40000",
            &format!(
                r#"200 GET /v1 => .principal={who} | .user="tailnet:owner@example.com"
                401 GET /v1 | Origin: https://evil.example
                401 GET /v1 | Host: rebound.example"#
            ),
        ),
        (
            "100.64.0.1:8700",
            "100.64.0.10:40000",
            "401 GET /v1 | Tailscale-User-Login: owner@example.com",
        ),
        // This machine goes on to the check of its own accounts.
        ("127.0.0.1:8700", "127.0.0.1:41000", local),
        ("[::1]:8700", "[::1]:41000", local),
        ("100.64.0.1:8700", "100.64.0.1:41000", local),
    ] {
        let usual = [("Host", server), PROXIED[1], PROXIED[2]];
        check(&pipe.router, &usual, &direct(server, peer), rows).await;
    }
    // Behind a proxy that is not tailscaled the header names nobody.
    pipe.check("401 GET /v1").await;

    // A website gets nothing from this machine.
    let pipe =
        Pipe::new("[security]\nallowlist_hosts = [\"localhost\", \"host.containers.internal\"]");
    let usual = [
        ("Host", "localhost:8700"),
        ("X-Forwarded-For", "127.0.0.1"),
        ("X-Forwarded-Proto", "http"),
    ];
    let here = direct("127.0.0.1:8700", "127.0.0.1:41000");
    let rows = format!(
        "403 GET /v1 | Origin: https://evil.example
        403 GET /v1 | Origin: null
        403 GET /v1 | Origin: http://localhost:3000
        403 GET /v1 | Host: evil.example:8700
        403 GET /v1 | Host: evil.example:8700 | Origin: http://evil.example:8700
        403 GET /v1 | Sec-Fetch-Site: cross-site | Sec-Fetch-Mode: no-cors
        200 GET /v1
        200 GET /v1 | Origin: http://localhost:8700
        200 GET /v1 | Host: 127.0.0.1:8700
        200 GET /v1 | Host: host.containers.internal:8700
        200 GET /v1 | Origin: moz-extension://5f9c
        200 GET /v1 | Sec-Fetch-Site: cross-site | Sec-Fetch-Mode: navigate
        101 GET /terminal | {WEBSOCKET}"
    );
    check(&pipe.router, &usual, &here, &rows).await;

    // A wider listener still tells the tailnet apart.
    let gate = test_gate();
    for (server, client, want) in [
        ("100.64.0.1:8700", "100.64.0.9", true),
        ("[fd7a:115c:a1e0::1]:8700", "fd7a:115c:a1e0::9", true),
        ("[::ffff:100.64.0.1]:8700", "::ffff:100.64.0.9", true),
        ("100.64.0.1:8700", "", true),
        ("100.64.0.1:8700", "100.64.0.1", false),
        ("127.0.0.1:8700", "127.0.0.1", false),
        ("127.0.0.1:8700", "100.101.102.103", true),
        ("127.0.0.1:8700", "no address", true),
        ("10.89.0.1:8700", "10.89.0.7", false),
        ("127.0.0.1:8730", "127.0.0.1", true),
        ("the unix socket", "", false),
    ] {
        let scope = Scope {
            server: server.parse().ok(),
            client: client.into(),
            ..Scope::default()
        };
        assert_eq!(gate.through_tailnet(&scope), want, "{server} {client}");
    }
    let mut headers = HeaderMap::new();
    let through = HeaderValue::from_static("6.6.6.6, 100.64.0.9, 127.0.0.1");
    headers.insert("x-forwarded-for", through);
    headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    // Only a proxy here is believed.
    for (peer, client, scheme) in [
        ("127.0.0.1:5", "100.64.0.9", "wss"),
        ("192.168.1.9:5", "192.168.1.9", "ws"),
    ] {
        let mut scope = Scope {
            peer: Some(peer.parse().unwrap()),
            ..Scope::default()
        };
        forwarded(&headers, true, &mut scope);
        assert_eq!((&*scope.client, &*scope.scheme), (client, scheme), "{peer}");
    }

    // The credential layers refuse strangers.
    let app = App::for_test(
        "[security]\napi_require_auth = true",
        &[
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "k1"),
            ("MIOS_CALLER_KEYS_PATH", "/nonexistent"),
        ],
    );
    let seen = any(|request: Request| async move {
        let scope = request.extensions().get::<Scope>().cloned();
        scope
            .unwrap_or_default()
            .principal
            .unwrap_or_default()
            .to_string()
    });
    let router = Router::new()
        .fallback(seen)
        .layer(from_fn_with_state(app.clone(), usage_completeness_mw))
        .layer(from_fn_with_state(app.clone(), inbound_auth_mw))
        .layer(from_fn_with_state(app, peercred_auth_mw));
    let unix = |peercred| Scope {
        is_unix_socket: true,
        peercred,
        ..Scope::default()
    };
    let refused = r#"{"error":{"message":"unauthorized: a valid credential is required","type":"invalid_request_error","code":"unauthorized"}}"#;
    let stranger = |uid: &str| {
        format!(
            r#"401 GET /health => {{"error":{{"message":"unauthorized caller: uid {uid} not permitted on unix domain socket","type":"peercred_auth_error","code":401}}}}"#
        )
    };
    let tcp = format!(
        r#"401 GET /v1/chat/completions => {refused}
        401 GET /a2a | authorization: Bearer k2 => {refused}
        401 GET /v1%2Fx => {refused}
        200 GET /v1/x | authorization: Bearer k1 => {{"principal":"operator","scope":"full","via":"shared-key"}}
        200 GET /v1/models => null
        200 GET /health => null
        200 GET /portal => null"#
    );
    for (scope, rows) in [
        (Scope::default(), tcp),
        (
            unix(Some((5, 815, 815))),
            r#"200 GET /v1/x => "peercred:uid=815""#.into(),
        ),
        (unix(Some((5, 1007, 1007))), stranger("1007")),
        (unix(None), stranger("unknown")),
    ] {
        check(&router, &[("authorization", "")], &scope, &rows).await;
    }
}

#[tokio::test]
async fn an_open_request_ends_with_its_session() {
    // A tool that waits does not run once the sign-in is gone.
    let mut pipe = Pipe::new("");
    let (runs, mut ran) = tokio::sync::mpsc::unbounded_channel();
    // A route as POST /v1/dispatch is: its call outlives a client that hangs up.
    let slow = any(move || {
        let runs = runs.clone();
        crate::ctx::scope(async move {
            let call = crate::ctx::spawn_held(async move {
                tokio::time::sleep(Duration::from_millis(600)).await;
                runs.send(()).unwrap();
            });
            respond(200, &[], format!("{:?}", call.await))
        })
    });
    pipe.router = test_gate().around(&pipe.app, pipe.router.clone().route("/slow", slow));
    let session = pipe.sign_in("owner", "own pässword").await;
    let cookie = [("Cookie", session.as_str())];
    let hung_up = pipe.ask("GET", "/slow", &cookie);
    let hung_up = tokio::time::timeout(Duration::from_millis(200), hung_up).await;
    assert!(hung_up.is_err());
    let limit = Duration::from_secs(5);
    let after = tokio::time::timeout(limit, ran.recv()).await;
    assert_eq!(after, Ok(Some(())), "it still ran for the one who hung up");
    let leave = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        pipe.change(|t| t.sessions.clear());
    };
    let (answer, ()) = tokio::join!(pipe.ask("GET", "/slow", &cookie), leave);
    assert_eq!(answer.0, 500);
    let after = tokio::time::timeout(Duration::from_secs(1), ran.recv()).await;
    assert!(after.is_err(), "ran without the permission");

    // An open stream and an open terminal end with it too.
    let mut pipe = Pipe::new("");
    let session = pipe.sign_in("owner", "own pässword").await;
    let stream = pipe.send("/stream", &[("Cookie", &session)]).await;
    let terminal = [
        ("Connection", "keep-alive, Upgrade"),
        ("Upgrade", "websocket"),
        ("Cookie", &session),
    ];
    assert_eq!(pipe.send("/terminal", &terminal).await.status(), 101);
    let uncut = Scope {
        cut: None,
        ..pipe.scope.clone()
    };
    let refused = send(
        &pipe.router,
        &PROXIED,
        &uncut,
        "GET",
        "/terminal",
        &terminal,
    )
    .await;
    assert_eq!(refused.status(), 503, "nobody could end it");

    let mut stream = stream.into_body().into_data_stream();
    pipe.down(true); // the database restarts
    let until = Instant::now() + Duration::from_millis(400);
    while Instant::now() < until {
        assert!(stream.next().await.unwrap().is_ok());
    }
    pipe.down(false);
    assert!(!*pipe.cut.borrow());
    pipe.change(|t| t.sessions.clear());
    let ended = async {
        while let Some(piece) = stream.next().await {
            if piece.is_err() {
                return true;
            }
        }
        false
    };
    let limit = Duration::from_secs(3);
    let broken = tokio::time::timeout(limit, ended).await.unwrap();
    assert!(broken, "broken off, not complete");
    let cut = tokio::time::timeout(limit, pipe.cut.changed()).await;
    cut.unwrap().unwrap();
    assert!(*pipe.cut.borrow());

    let nobody: Still = Arc::new(|| Box::pin(async { None }));
    let began = Instant::now();
    until_lost(nobody, test_gate().hold).await;
    let grace = began.elapsed() >= Duration::from_millis(700);
    assert!(grace, "no answer is a no only after the grace");
}

/// Alone because it may start this program once more, with other settings in the environment.
#[tokio::test]
async fn an_admitted_account_keeps_its_own_mcp_sessions() {
    // This test's own socket: the kernel names the account that runs it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let address = |address: std::net::SocketAddr| address.to_string();
    let scope = direct(
        &address(listener.local_addr().unwrap()),
        &address(client.local_addr().unwrap()),
    );
    // SAFETY: geteuid has no failure mode.
    let me = unsafe { libc::geteuid() };
    assert_eq!(caller_of(&scope).map(|(uid, _)| uid), Some(me));
    let unix = Scope {
        peercred: Some((7, 1007, 1007)),
        ..Scope::default()
    };
    assert_eq!(caller_of(&unix), Some((1007, 0)));
    let inner = any(|request: Request| async move {
        let seen = request.headers().get("mcp-session-id").cloned();
        let caller = request.extensions().get::<Scope>().unwrap().caller;
        let mut response = respond(200, &[], format!("{caller:?}"));
        let without = crate::ctx::get::<Without>().map_or("nothing".into(), |w| w.0);
        let headers = response.headers_mut();
        headers.insert(
            "mcp-session-id",
            seen.unwrap_or(HeaderValue::from_static("s1")),
        );
        headers.insert("seen-without", without.parse().unwrap());
        response
    });
    let guarded = local_callers(Router::new().route("/mcp", inner));
    // Each counts, and an empty one takes nothing back.
    let first = ["x", "desktop", ""].map(|held| ("mios-without", held));
    let (status, headers, body) =
        parts(send(&guarded, &[], &scope, "GET", "/mcp", &first).await).await;
    if mios_callers::may_use_tools((me, 0)).is_none() {
        assert_eq!(
            (status, body.as_str()),
            (503, mios_callers::Refusal::Database.body())
        );
        // No settings on this machine say who may, so once more with those of this source tree.
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
        assert_ne!(std::env::var("MIOS_TOML_ROOT").ok().as_deref(), Some(root));
        let name = "auth::tests::an_admitted_account_keeps_its_own_mcp_sessions";
        let again = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name])
            .env("MIOS_TOML_ROOT", root)
            .output()
            .unwrap();
        let told = String::from_utf8_lossy(&again.stdout);
        assert!(told.contains(" 1 passed"), "{told}");
        return;
    }
    assert_eq!((status, body), (200, format!("Some({me})")));
    assert_eq!(headers["seen-without"], "x,desktop,");
    let sealed = latin1(&headers["mcp-session-id"]);
    assert!(sealed.starts_with("s1.") && sealed.len() == 3 + 64);
    // A websocket is let in from the network but not from the unix socket, unless a person's own Portal vouches for
    // it. Those signed in from another machine are held to mios-without too.
    let socket = format!("GET /mcp | {WEBSOCKET} | mios-without: desktop => @seen-without:");
    for (is_unix_socket, tailnet, rows) in [
        (
            false,
            false,
            format!(
                "200 GET /mcp | mcp-session-id: {sealed} => @mcp-session-id: {sealed} | @seen-without: nothing
                404 GET /mcp | mcp-session-id: s1
                200 {socket} desktop"
            ),
        ),
        (true, false, format!("403 {socket}")),
        (true, true, format!("200 {socket} desktop")),
    ] {
        let scope = Scope {
            is_unix_socket,
            tailnet,
            ..scope.clone()
        };
        check(&guarded, &[], &scope, &rows).await;
    }
}

// ---- auth.rs -----------------------------------------------------------------------------------

#[tokio::test]
async fn a_session_is_one_persons_on_one_device_until_it_ends() {
    let pipe = Pipe::new("");
    let changes: [(&str, Change); 4] = [
        ("signed out", |t| t.sessions.clear()),
        ("switched off", |t| t.accounts[0]["enabled"] = false.into()),
        ("a new password", |t| {
            t.accounts[0]["password_hash"] = "$6$other".into()
        }),
        ("too old", |t| t.sessions[0]["expires"] = 1.0.into()),
    ];
    for (what, change) in changes {
        let session = pipe.sign_in("owner", "own pässword").await;
        let cookie = [("Cookie", session.as_str())];
        assert_eq!(pipe.ask("GET", "/v1", &cookie).await.0, 200, "{what}");
        pipe.change(change);
        assert_eq!(pipe.ask("GET", "/v1", &cookie).await.0, 401, "{what}");
        pipe.change(|t| {
            t.sessions.clear();
            t.accounts[0]["enabled"] = true.into();
            t.accounts[0]["password_hash"] = OWN_PASSWORD.into();
        });
    }
    let session = pipe.sign_in("owner", "own pässword").await;
    pipe.down(true); // the person can try again
    pipe.check(&format!(
        "503 GET /v1 | Cookie: {session}
        503 GET /v1 | Cookie: {session} | Accept: text/html => ~{NO_ANSWER}
        503 GET /portal/logout | Cookie: {session} => @set-cookie:"
    ))
    .await;
    pipe.down(false); // another machine's page signs nobody out
    pipe.check(&format!(
        "401 GET /portal/logout | Cookie: {session} | Sec-Fetch-Site: same-site
        200 GET /v1 | Cookie: {session}
        200 GET /portal/logout | Cookie: {session}
        401 GET /v1 | Cookie: {session}"
    ))
    .await;

    // A copied session works on no other device.
    let addresses = ["100.64.0.9".to_owned(), "fd7a::9".to_owned()];
    let text = random_text(&addresses);
    assert_eq!(text.len(), 43 + 2 * 13);
    let token = log_in(&pipe.app, "owner", OWN_PASSWORD, "a phone", &addresses, 60).await;
    let cookie = format!("Cookie: __Host-mios_portal={}", token.unwrap());
    pipe.check(&format!(
        "200 GET /v1 | {cookie} | X-Forwarded-For: 100.64.0.9
        200 GET /v1 | {cookie} | X-Forwarded-For: fd7a::9
        401 GET /v1 | {cookie} | X-Forwarded-For: 100.64.0.8"
    ))
    .await;
    // A program of an ordinary account here connects itself and claims the address. This test runs as root, so
    // only another account's socket could show the refusal; `for_this_device` is asked with what the kernel says.
    for (client, text, want) in [
        ("100.64.0.9", &*text, true),
        ("100.64.0.9", "no address", true),
        ("100.64.0.7", &text, false),
    ] {
        let (mut conn, ()) = axum::http::Request::new(()).into_parts();
        mark(&mut conn, |scope| scope.client = client.into());
        assert_eq!(for_this_device(&conn, text).await, want, "{client} {text}");
    }

    // Tailscale names the device.
    use std::os::unix::fs::PermissionsExt;
    let program = pipe._folder.path().join("tailscale");
    let node = |tags: &str| {
        format!(
            r#"echo '{{"Node": {{"ComputedName": "phone", "Hostinfo": {{"OS": "iOS"}}, {tags} "Addresses": ["100.64.0.9/32", "fd7a::9/128"]}}, "UserProfile": {{"LoginName": "anna@example.com"}}}}'"#
        )
    };
    let phone = "100.64.0.9";
    for (says, asked, name, known) in [
        (&*node(""), phone, "phone (iOS), anna@example.com", true),
        (
            &node(r#""Tags": ["tag:mios"],"#),
            phone,
            "phone (iOS)",
            true,
        ),
        (&node(""), "--socket=/tmp/x", "--socket=/tmp/x", false),
        // One bad address, and none counts.
        (&node("").replace("/32", "/33"), phone, phone, false),
        (
            &node(""),
            "uid 1005",
            "A program on this machine (uid 1005)",
            false,
        ),
        ("echo no match", phone, phone, false),
        ("exec /bin/sleep 20", phone, phone, false),
    ] {
        std::fs::write(&program, format!("#!/bin/sh\n{says}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let known = if known { addresses.to_vec() } else { vec![] };
        assert_eq!(
            device(&pipe.app, asked).await,
            (name.into(), known),
            "{asked}: {says}"
        );
    }

    // A row without the signature signs nobody in.
    let app = App::for_test("", &[]);
    app.preset(SharedLogin {
        servers: Mutex::default(),
    });
    app.preset(portal_part("owner", ""));
    let (host, text) = ("ai.t.ts.net/mcp", "text");
    // hmac.new(key, b"text|ai.t.ts.net/mcp", sha256) of the Python
    let signed = format!("{text}.{}", signature(&app, text, host));
    let row = |token: &str| {
        json!({"id": hash(token), "login": hash(token), "host": host, "username": "owner", "expires": 9e9,
               "password": hash(OWN_PASSWORD)})
    };
    *app.part::<Store>().tables.lock().unwrap() = Some(Tables {
        accounts: vec![
            json!({"name": "owner", "uid": 1000, "enabled": true, "password_hash": OWN_PASSWORD}),
        ],
        sessions: vec![row("text.signature"), row(&signed)],
        ..Tables::default()
    });
    for (token, on, want) in [
        ("text.signature", host, Value::Null),
        (&signed, "other", Value::Null),
        (&signed, host, json!("owner")),
    ] {
        let got = super::session(&app, token, on).await.unwrap();
        assert_eq!(got["username"], want, "{token} {on}");
        assert_eq!(got == json!({}), want.is_null(), "{token} {on}");
    }
}

#[tokio::test]
async fn who_may_sign_in_with_which_password_and_how_often() {
    let pipe = Pipe::new("");
    for (user, password, want) in [
        ("anna", "own pässword", true),
        ("chats", "own pässword", false),
        ("nobody", "own pässword", false),
        ("owner", "planted login", false),
    ] {
        let cookie = pipe.sign_in(user, password).await;
        assert_eq!(!cookie.is_empty(), want, "{user}");
    }
    // The kernel names nobody behind the proxy here, so every address is the proxy's own.
    let no = "POST /portal/login | Accept: application/json | body: password=no";
    pipe.check(&format!(
        r#"200 POST /portal/login | Accept: application/json | body: password=own+p%C3%A4ssword => .user="owner" | .expires_in=604800 | @cache-control: no-store
        401 {no}
        401 {no}
        401 {no}
        401 {no}
        401 {no}
        429 {no}
        429 POST /portal/login | body: password=own+p%C3%A4ssword => ~<p>Too many attempts. Try again in 15 minutes.</p>"#
    ))
    .await;
    let old = Instant::now().checked_sub(Duration::from_secs(ATTEMPTS_S - 60));
    let old = old.unwrap();
    for (what, tries, want) in [
        ("others go on", vec![], false),
        ("14 minutes ago", vec![old; MAX_ATTEMPTS], true),
        (
            "15 minutes ago",
            vec![old - Duration::from_secs(60); MAX_ATTEMPTS],
            false,
        ),
    ] {
        let part = pipe.app.part::<SignIn>();
        if !tries.is_empty() {
            part.attempts
                .lock()
                .unwrap()
                .insert("100.64.4.9".into(), tries);
        }
        assert_eq!(too_many_attempts(&pipe.app, "100.64.4.9"), want, "{what}");
    }
    for (down, user, password, want) in [
        (false, "owner", "own pässword", Some("owner")),
        (false, "anna", "own pässword", Some("")),
        (false, "owner", "wrong", Some("")),
        (true, "owner", "own pässword", None),
    ] {
        pipe.down(down);
        let got = local_admin_login(&pipe.app, user, password).await;
        assert_eq!(
            got.as_deref(),
            want,
            "{user} {password}, database down: {down}"
        );
    }

    // Only the owner decides that the database has the passwords.
    let folder = tempfile::tempdir().unwrap();
    let shipped = folder.path().join("mios.toml");
    let text = "[identity]\ndefault_password = \"shipped\"\n[portal]\npassword = \"p\"";
    std::fs::write(&shipped, text).unwrap();
    let env = [("MIOS_VENDOR_TOML", shipped.to_str().unwrap())];
    let alone = |toml: &str, password: &str| {
        let app = App::for_test(toml, &env);
        app.preset(SharedLogin {
            servers: Mutex::default(),
        });
        app.preset(portal_part("owner", password));
        app
    };
    let stored = json!(OWN_PASSWORD);
    // (values of the setting, whose password opens the Portal: the person's own, the machine's)
    for (values, own, machine) in [
        (
            r#"["portal"] ; [1, "portal"] ; "portal" ; "logins,portal" ; { portal = true } ; { portal = false }"#,
            true,
            false,
        ),
        (
            r#"unset ; [["portal"]] ; ["Portal"] ; "logins" ; { logins = "portal" } ; [] ; {} ; "" ; false ; 0"#,
            false,
            true,
        ),
        ("true ; 5", false, false),
    ] {
        for value in values.split(" ; ") {
            let toml = format!("[accounts]\napply = {value}");
            let app = alone(if value == "unset" { "" } else { &toml }, "planted login");
            for (user, password, want) in [
                ("owner", "own pässword", own),
                ("anna", "own pässword", own),
                ("owner", "planted login", machine),
                ("anna", "planted login", false),
                ("owner", "", false),
            ] {
                let accepted = password_ok(&app, user, password, &stored).await;
                assert_eq!(accepted, want, "{value}: {user} {password}");
            }
        }
    }
    for published in ["mios", "shipped", "p", ""] {
        let accepted = password_ok(&alone("", published), "owner", published, &stored).await;
        assert!(!accepted, "{published}");
    }

    // Stored hashes are checked one at a time.
    let app = alone("[accounts]\napply = [\"portal\"]", "planted login");
    let yescrypt = json!(YESCRYPT);
    let checking = app.part::<SignIn>().checking.clone();
    let turn = checking.lock().await;
    let mut login = Box::pin(password_ok(&app, "anna", "own phrase", &yescrypt));
    let wait = Duration::from_millis(100);
    assert!(tokio::time::timeout(wait, &mut login).await.is_err());
    drop(turn);
    assert!(login.await);
    // A caller who leaves does not make room for the next while the check still runs.
    let mut login = Box::pin(password_ok(&app, "anna", "wrong", &yescrypt));
    while checking.try_lock().is_ok() {
        let step = Duration::from_millis(1);
        assert!(tokio::time::timeout(step, &mut login).await.is_err());
    }
    drop(login);
    assert!(checking.try_lock().is_err());
    assert!(password_ok(&app, "anna", "own phrase", &yescrypt).await);
}

// ---- crypt.rs ----------------------------------------------------------------------------------

const YESCRYPT: &str = "$y$j9T$abcdefghijklmnopqrstu.$L0YYRZsQ65SDT2LzX6DQlHOVYjz6dgdt7SsJHM2JV9D";

#[test]
fn password_hashes_are_those_of_libcrypt() {
    let long = |letter: &str, times| letter.repeat(times);
    for (password, stored) in [
        ("own pässword", OWN_PASSWORD),
        (&*long("a", 130), "$6$0123456789abcdef$PvZSErPxbFxIdUSd.emfqBu/mGaZ1yVkHQQIDuFhmzMmidmQwbYk0phO7ZpXH.0FWVU8v10YWteCaqz4js9Yl."),
        ("Hello world!", "$6$rounds=1000$roundstoolow$VTiyBzzTJoDUzG2edg6tTfnH44buhC6xQa2y1SRnr1w/dVOBbXKE612uZFeIlMGZ8MgLiap2x5mD5IOra0fN00"),
        ("Hello world!", "$6$rounds=10000$saltstringsaltst$OW1/O6BYHV6BcXZu8QVeXbDWra3Oeqh0sbHbbMCVNSnCM/UrjmM0Dp8vOuZeHBy/YTBmSK6H9qs/y3RnOaw5v."),
        ("Hello world!", "$6$$.SKR9BCFmNlzTpsFbxLHKPVAMUdqxN8.85WISsmC.fRIPfZ78cePl/wQJcKzjcsDe8rRtdaVxJHS/E1LzWy3./"),
        ("own phrase", YESCRYPT),
        (&long("x", 200), "$y$j75$abcdefghijkl$8gk6EmjBkkz2PUKe4BeBB7ZBlc2SUR48jN2tKkQoso/"),
        // As long as libcrypt takes.
        (&long("x", 511), "$6$rounds=1000$saltsalt$nC35Rjw1qm7lwdxVgg3IU9qZMEaqucKnRYCtC7UyfTbgqAQUZjWQxjc2xeWwMzOTjOEqyGG.T4MAGPm1ptmEK/"),
        (&long("x", 511), "$y$j75$abcdefghijkl$REQwwRA6SGe0c9mRxJ04oeF8efftkaTsRyVhyuq93TD"),
    ] {
        assert!(crypt_accepts(password, stored), "{password} {stored}");
        assert!(!crypt_accepts("other", stored), "other {stored}");
    }
    // The sha512-crypt algorithm's own hash of 512 bytes, which libcrypt neither makes nor accepts.
    let over = "$6$rounds=1000$saltsalt$MsNDYUaAELwHnAHUP8TmEfNQQ8wN2fAx9doijoIjoGVzVzpSiJVQfGNCTbtfK5iBZc9MVcGSPvkWPCu0Rw0S4.";
    assert!(!crypt_accepts(&long("x", 512), over));
    let bad = "x *0 $6$rounds=10$x$ $6$rounds=05000$x$ $y$j9T$a$b $y$j9T$ab!c$x $y$jzz$$x $2b$05$x";
    for bad in bad.split(' ').chain([""]) {
        assert!(!crypt_accepts("Hello world!", bad), "{bad}");
    }
}

// ---- web.rs ------------------------------------------------------------------------------------

#[test]
fn addresses_cookies_and_pages_are_those_of_the_python() {
    // `_url(text)` as scheme|netloc|path|query|fragment, and its hostname.
    for (text, want, hostname) in [
        ("http://[::1]:80/a?b#c", "http|[::1]:80|/a|b|c", Some("::1")),
        ("HTTP://User@Host:0/", "||||", None),
        ("//EXAMPLE.com:99999", "||||", None),
        ("//[::1", "||||", None),
        (
            "//[fe80::1%25Eth0]:5",
            "|[fe80::1%25Eth0]:5|||",
            Some("fe80::1%25Eth0"),
        ),
        ("//a:x", "||||", None),
        ("//a:", "|a:|||", Some("a")),
        ("//[v1.x]", "|[v1.x]|||", Some("v1.x")),
        ("//[1.2.3.4]", "||||", None),
        ("null", "||null||", None),
        ("//a]b", "||||", None),
        (" https://A", "https|A|||", Some("a")),
        ("ht\ntp://b", "http|b|||", Some("b")),
        ("1a://b", "||1a://b||", None),
        ("//a:\u{663}", "||||", None),
    ] {
        let url = Url::of(text);
        let got = [
            &*url.scheme,
            &url.netloc,
            &url.path,
            &url.query,
            &url.fragment,
        ];
        assert_eq!(got.join("|"), want, "{text:?}");
        assert_eq!(url_hostname(text).as_deref(), hostname, "{text:?}");
    }
    let next = "/portal/authorize?a=1&b=x,y\"z;\\";
    let quoted = r#""/portal/authorize?a=1&b=x\054y\"z\073\\""#;
    let sent = r#"mios_next="/portal/authorize?a=1&b=x\054y"; other=1"#;
    let conn = axum::http::Request::builder().header("cookie", sent);
    let (mut conn, ()) = conn.body(()).unwrap().into_parts();
    mark(&mut conn, |scope| scope.scheme = "https".into());
    let welcome = welcome(&conn, "tok.en~a", 60);
    assert_eq!(welcome.status(), 303);
    let odd = redirect("https://a.b/c?x=é \"<>|^`{}\\~&s=%20");
    for (what, got, want) in [
        ("quoted", quote_cookie(next), quoted),
        ("unquoted", unquote_cookie(quoted), next),
        ("backslashes", unquote_cookie(r#""a\\\""#), r"a\\"),
        (
            "welcome",
            latin1(&welcome.headers()["location"]),
            "/portal/authorize?a=1&b=x,y",
        ),
        (
            "session",
            latin1(&welcome.headers()["set-cookie"]),
            "__Host-mios_portal=tok.en~a; HttpOnly; Max-Age=60; Path=/; SameSite=lax; Secure",
        ),
        (
            "redirect",
            latin1(&odd.headers()["location"]),
            "https://a.b/c?x=%C3%A9%20%22%3C%3E%7C%5E%60%7B%7D%5C~&s=%20",
        ),
    ] {
        assert_eq!(got, want, "{what}");
    }
    let size = axum::body::HttpBody::size_hint(page("X", 400).body()).exact();
    assert_eq!(size, Some(392));
}

// ---- oauth.rs ----------------------------------------------------------------------------------

struct Program<'a> {
    pipe: &'a Pipe,
    session: String,
    client: String,
}

const VERIFIER: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const BACK: &str = "http://127.0.0.1:5999/callback";
const AS_IS: (&str, &str) = ("", "");

/// The fields as a form, one of them changed.
fn form_of(fields: &[(&str, &str)], change: (&str, &str)) -> String {
    let pairs = fields.iter().map(|(name, value)| {
        let value = if *name == change.0 { change.1 } else { value };
        format!("{name}={}", quote(value, ""))
    });
    pairs.collect::<Vec<_>>().join("&")
}

impl Program<'_> {
    fn page(&self, change: (&str, &str)) -> String {
        let proof = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
        let resource = format!("https://{AI}/mcp");
        let ask = [
            ("response_type", "code"),
            ("client_id", &self.client),
            ("redirect_uri", BACK),
            ("state", "s1"),
            ("resource", &resource),
            ("code_challenge_method", "S256"),
            ("code_challenge", &proof),
        ];
        format!("/portal/authorize?{}", form_of(&ask, change))
    }

    /// The status of an allowed request, and the code it gave.
    async fn allow(&self, change: (&str, &str)) -> (u16, String) {
        let cookie = [("Cookie", self.session.as_str())];
        let (status, headers, _) = self.pipe.ask("POST", &self.page(change), &cookie).await;
        let to = headers.get("location").map(latin1).unwrap_or_default();
        let code = to.split_once("code=");
        let code = code.map_or("", |(_, rest)| rest.split('&').next().unwrap());
        (status, code.to_owned())
    }

    async fn exchange(&self, code: &str, change: (&str, &str)) -> (u16, String) {
        let resource = format!("https://{AI}/mcp");
        let form = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &self.client),
            ("redirect_uri", BACK),
            ("resource", &resource),
            ("code_verifier", VERIFIER),
        ];
        let form = form_of(&form, change);
        let (status, _, body) = self
            .pipe
            .ask("POST", "/portal/token", &[("body", &form)])
            .await;
        let body: Value = serde_json::from_str(&body).unwrap();
        (
            status,
            body["access_token"].as_str().unwrap_or_default().to_owned(),
        )
    }
}

#[tokio::test]
async fn a_program_gets_a_token_for_one_service() {
    let bad = "http://app.example.com/cb https://app.example.com/cb#x javascript:alert(1) https://
        https://app.example.com@evil.example/cb http://user@127.0.0.1:5999/cb http://127.0.0.1:99999/cb
        https://app.example.com:0/cb https://app.example.com:x/cb";
    for bad in bad.split_whitespace().chain(["https://app.example.com/\n"]) {
        assert!(!redirect_ok(bad), "{bad}");
    }
    for (uri, registered, want) in [
        ("http://127.0.0.1:6001/callback", BACK, true),
        ("http://127.0.0.1:5999/else", BACK, false),
        ("http://localhost:5999/callback", BACK, false),
        ("https://a.example:8443/c", "https://a.example/c", false),
    ] {
        assert_eq!(same_redirect(uri, registered), want, "{uri}");
    }

    let pipe = Pipe::new("");
    let session = pipe.sign_in("owner", "own pässword").await;
    let good = json!({ "redirect_uris": [BACK] }).to_string();
    let sent = [("body", good.as_str())];
    let (status, _, body) = pipe.ask("POST", "/portal/register", &sent).await;
    let made: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((status, &made["redirect_uris"]), (201, &json!([BACK])));
    let client = made["client_id"].as_str().unwrap().to_owned();
    let marked = format!("\u{feff}{good}");
    let odd = good.replace('{', r#"{"client_name": [NaN, "\ud800"], "#);
    pipe.check(&format!(
        r#"201 POST /portal/register | body: {marked}
        201 POST /portal/register | body: {odd}
        400 POST /portal/register | body: {{"redirect_uris": ["http://app.example.com/cb"]}}
        400 POST /portal/register | body: {{
        400 POST /portal/register | body: []
        400 POST /portal/register | body: {{"redirect_uris": []}}"#
    ))
    .await;
    let program = Program {
        pipe: &pipe,
        session: session.clone(),
        client,
    };

    let page = program.page(AS_IS);
    let (status, headers, _) = pipe.ask("GET", &page, &[]).await;
    assert_eq!(
        (status, latin1(&headers["location"])),
        (303, "/login".into())
    );
    let next = latin1(headers.get_all("set-cookie").iter().next_back().unwrap());
    let (start, path) = ("mios_next=\"/portal/authorize?", "; Path=/portal; ");
    assert!(next.starts_with(start) && next.contains(path), "{next}");
    let back = next.split(';').next().unwrap();
    pipe.check(&format!(
        "303 POST /portal/login | Cookie: {back} | body: username=owner&password=own+p%C3%A4ssword => @location: {page}
        200 GET {page} | Cookie: {session} => ~<p>A program on this device asks to use <b>{AI}/mcp</b> as <b>owner</b>.</p>"
    ))
    .await;
    for change in [
        ("client_id", ""),
        ("client_id", "00000000000000000000000000000000"),
        ("client_id", "\0"),
        ("redirect_uri", "http://127.0.0.1:5999/else"),
        ("code_challenge", "x"),
        ("code_challenge_method", "plain"),
        ("resource", "https://ai.tail0000.ts.net/v1"),
        ("resource", ""),
    ] {
        assert_eq!(program.allow(change).await.0, 400, "{change:?}");
    }
    // A code works once, and a refusal spends it.
    let mut token = String::new();
    for (change, want) in [
        (AS_IS, 200),
        (("client_id", "other"), 400),
        (("resource", ""), 400),
        (("redirect_uri", "https://app.example.com/c"), 400),
        (("code_verifier", "x"), 400),
        (("grant_type", "password"), 400),
    ] {
        let (status, code) = program.allow(AS_IS).await;
        assert_eq!((status, code.len()), (303, 43), "{change:?}");
        let (status, got) = program.exchange(&code, change).await;
        assert_eq!((status, got.is_empty()), (want, want != 200), "{change:?}");
        token.push_str(&got);
        assert_eq!(
            program.exchange(&code, AS_IS).await.0,
            400,
            "again, {change:?}"
        );
    }

    // The services of this machine ask who that is.
    let here = direct("127.0.0.1:8700", "127.0.0.1:41000");
    let plain = session.trim_start_matches("__Host-");
    let bearer = format!("Bearer {token}");
    let own = [
        ("host", "127.0.0.1:8700"),
        ("authorization", "Bearer "),
        ("cookie", plain),
    ];
    let theirs = [
        ("host", "127.0.0.1:8700"),
        ("authorization", &bearer),
        ("cookie", ""),
    ];
    let rows = format!(
        "200 GET /portal/session?host={AI}/mcp
        401 GET /portal/session?host={AI}/mcp/computer
        401 GET /portal/session?host={AI}
        401 GET /portal/session"
    );
    check(&pipe.router, &theirs, &here, &rows).await;
    pipe.check(&format!("401 GET /v1 | Authorization: {bearer}"))
        .await;
    let rows = r#"200 GET /portal/session => {"signed_in":true,"user":"owner","admin":true}
        200 GET /portal/administrator?uid=1000 => {"admin":true}
        200 GET /portal/administrator?uid=1_000.0 => {"admin":true}
        200 GET /portal/administrator?uid=99999999999999999999 => {"admin":false}
        200 GET /portal/administrator?uid=1006 => {"admin":false}
        422 GET /portal/administrator => {"detail":[{"type":"missing","loc":["query","uid"],"msg":"Field required","input":null}]}
        422 GET /portal/administrator?uid=x => {"detail":[{"type":"int_parsing","loc":["query","uid"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"x"}]}"#;
    check(&pipe.router, &own, &here, rows).await;
    pipe.down(true);
    let rows = "503 GET /portal/administrator?uid=1000
        503 GET /portal/session";
    check(&pipe.router, &own, &here, rows).await;
    assert_eq!(program.exchange("x", AS_IS).await.0, 503);
}

/// As Python's `json.load` of a text file: NaN is a value, and a byte order mark or other encoding is damage.
#[tokio::test]
async fn a_damaged_settings_file_signs_no_program_in() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("settings.json");
    let app = App::for_test(&format!("[mcp.gateway]\nsettings = {file:?}"), &[]);
    let router = router().with_state(app);
    let good = json!({"host": AI, "sign_in": ORIGIN, "backends": {"/mcp": ""}}).to_string();
    let wide: Vec<u8> = good.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // On purpose stricter than Python, which puts a value of the wrong kind into an address and answers 200.
    let mistyped = [
        json!({"host": AI, "sign_in": 7, "backends": {"/mcp": ""}}),
        json!({"host": AI, "sign_in": [ORIGIN], "backends": {"/mcp": ""}}),
        json!({"host": null, "sign_in": ORIGIN, "backends": {"/mcp": ""}}),
        json!({"host": 7, "sign_in": ORIGIN, "backends": {"/mcp": ""}}),
        json!({"host": AI, "sign_in": ORIGIN, "backends": ["/mcp"]}),
        json!({"host": AI, "sign_in": ORIGIN, "backends": "/mcp"}),
    ]
    .map(|settings| (settings.to_string().into_bytes(), 503));
    let texts = [
        (good.clone().into_bytes(), 200),
        (good.replacen('{', "{\"x\": NaN, ", 1).into_bytes(), 200),
        (format!("\u{feff}{good}").into_bytes(), 503),
        (wide, 503),
        (good.replace(ORIGIN, "").into_bytes(), 503),
        (b"{".to_vec(), 503),
    ];
    for (text, status) in texts.into_iter().chain(mistyped) {
        std::fs::write(&file, &text).unwrap();
        let path = "/.well-known/oauth-authorization-server";
        let answer = send(&router, &[], &Scope::default(), "GET", path, &[]).await;
        let text = String::from_utf8_lossy(&text);
        assert_eq!(answer.status(), status, "{text}");
    }
}
