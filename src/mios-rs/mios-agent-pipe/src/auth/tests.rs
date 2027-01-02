// AI-hint: Tests of the sign-in over an in-memory stand-in for its PostgreSQL tables: who gets in from where, how long, and what a program's token opens.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/agent-pipe/test_mios_portal.py, usr/lib/mios/agent-pipe/test_mios_devices.py
use super::{
    gate::*,
    oauth::{redirect_ok, same_redirect},
    *,
};
use crate::{
    routing::{portal_app, portal_glass, portal_person::Forward},
    shared_login::SharedLogin,
};
use axum::{
    extract::ws::{rejection::WebSocketUpgradeRejection, WebSocketUpgrade},
    middleware::from_fn_with_state,
    routing::any,
};
use futures_util::StreamExt;
use std::sync::atomic::AtomicUsize;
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
    /// How long it takes to answer.
    hangs: Mutex<Duration>,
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
    pub(super) async fn answer(
        &self,
        sql: &str,
        params: Option<&Value>,
    ) -> Option<Option<Vec<Value>>> {
        let hangs = *self.hangs.lock().unwrap();
        if !hangs.is_zero() {
            tokio::time::sleep(hangs).await;
        }
        self.rows(sql, params)
    }

    fn rows(&self, sql: &str, params: Option<&Value>) -> Option<Option<Vec<Value>>> {
        let mut tables = self.tables.lock().unwrap();
        let t = tables.as_mut()?;
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Some(None);
        }
        let p = params.cloned().unwrap_or_default();
        let before = |row: &Value, end: &Value| row["expires"].as_f64() < end.as_f64();
        // Only what the statement itself asks for keeps an account out.
        let account = |row: &&Value| {
            (row["enabled"] == true || !sql.contains("enabled"))
                && !(row["password_hash"].is_null() && sql.contains("password_hash IS NOT NULL"))
        };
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
                t.accounts
                    .iter()
                    .filter(admin)
                    .filter(account)
                    .cloned()
                    .collect()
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
    /// What the gate stands before.
    routes: Router,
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
        Pipe::of(extra, true)
    }

    /// The same with this machine's own logins instead of `shared` ones. FOLDER in `extra` is this pipe's own folder.
    fn of(extra: &str, shared: bool) -> Pipe {
        let app = |toml: &str, env: &[(&str, &str)]| App::for_test(toml, env);
        let pipe = Pipe::over(extra, vec!["one".to_owned()], app);
        if !shared {
            let part = pipe.app.part::<SharedLogin>();
            part.servers.lock().unwrap().clear();
        }
        let person = |name: &str, uid: u32, meta: Value| {
            json!({"name": name, "uid": uid, "is_admin": uid == 1000, "meta": meta, "enabled": true,
                   "password_hash": OWN_PASSWORD})
        };
        let (mut off, mut program) = (
            person("off", 1000, json!({})),
            person("program", 1000, json!({})),
        );
        off["enabled"] = false.into();
        program["password_hash"] = Value::Null;
        *pipe.app.part::<Store>().tables.lock().unwrap() = Some(Tables {
            accounts: vec![
                person("owner", 1000, Value::Null),
                person("chats", 1005, json!({"services": ["open-webui"]})),
                person("anna", 1006, json!({"services": ["portal"]})),
                person("nobody", 65534, json!({"services": ["portal"]})), // every Linux has this account
                off,
                program,
            ],
            ..Tables::default()
        });
        pipe
    }

    /// Without a store in place of PostgreSQL.
    fn over(
        extra: &str,
        servers: Vec<String>,
        app: impl FnOnce(&str, &[(&str, &str)]) -> Arc<App>,
    ) -> Pipe {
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
        let extra = extra.replace("FOLDER", folder.path().to_str().unwrap());
        let toml = format!("[mcp.gateway]\nsettings = {:?}\n{extra}", settings);
        let app = app(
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
        let servers = Mutex::new(servers);
        assert!(app.preset(SharedLogin { servers }));
        assert!(app.preset(Portal {
            secret: random_token().into_bytes(), // each machine has its own
            ..portal_part("owner", "planted login")
        }));
        let seen = any(|request: Request| async move {
            let scope = request.extensions().get::<Scope>().unwrap();
            let sent = json!({"signed_in": scope.signed_in, "tailnet": scope.tailnet, "user": scope.username,
                "principal": scope.principal, "offer": scope.offer,
                "authorization": request.headers().get("authorization").map(|v| v.to_str().unwrap())});
            respond(200, &[], sent.to_string())
        });
        let inner = Router::new()
            .route("/v1", seen.clone())
            .route("/portal/home/stats", seen)
            .route("/stream", get_stream())
            .route("/terminal", any(|| async { respond(101, &[], ()) }))
            .merge(router().with_state(app.clone()));
        let pages = portal::router()
            .merge(portal_app::router())
            .merge(portal_glass::router());
        let routes = inner.fallback_service(pages.with_state(app.clone()));
        let router = test_gate().around(&app, routes.clone());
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
            routes,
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

    /// What a session opens: a tool, a page of the Portal (there is no such terminal) and a websocket.
    async fn opened(&self, cookie: &str) -> [u16; 3] {
        let cookie = ("Cookie", cookie);
        let socket = [cookie, ("Connection", "Upgrade"), ("Upgrade", "websocket")];
        let terminal = self.send("/terminal", &socket).await.status().as_u16();
        let page = self.ask("GET", "/portal/terminal/0", &[cookie]).await.0;
        [self.ask("GET", "/v1", &[cookie]).await.0, page, terminal]
    }

    /// These requests from a program on this machine.
    async fn check_here(&self, rows: &str) {
        let here = direct("127.0.0.1:8700", "127.0.0.1:41000");
        check(&self.router, &[("host", "127.0.0.1:8700")], &here, rows).await;
    }

    /// Two machines with one login database: it moves to the other one.
    fn hand_over(&self, other: &Pipe) {
        let [ours, theirs] = [self, other].map(|pipe| pipe.app.part::<Store>());
        std::mem::swap(
            &mut *ours.tables.lock().unwrap(),
            &mut *theirs.tables.lock().unwrap(),
        );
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
/// What `Pipe::opened` says of an administrator, and of nobody.
const EVERYTHING: [u16; 3] = [200, 404, 101];
const NOTHING: [u16; 3] = [401, 401, 403];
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
/// none), `.KEY=JSON` for one value of a JSON body, `~TEXT` for a part of the body, `!TEXT` for what is not in it, else the
/// whole body.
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
            } else if let Some(other) = want.strip_prefix('!') {
                assert!(!body.contains(other), "{row}\n{body}");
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
        r#"401 GET /v1 => {refused}
        401 GET / => {refused}
        401 GET /nothing/here => {refused}
        401 GET /portal/%6cogin => {refused}
        401 GET /portal/session => {refused}
        401 GET /v1 | Authorization: Bearer forged | Cookie: mios_portal=forged.0 | Tailscale-User-Login: owner@example.com | X-Forwarded-For: 127.0.0.1 | Host: localhost
        403 GET /terminal | {WEBSOCKET}
        401 GET /portal/terminal/1
        401 GET /portal/home.js => {refused}
        401 GET /portal/home.json => {refused}
        401 GET /portal/home/stats => @access-control-allow-origin: | {refused}
        401 GET /portal/desktop => {refused}
        401 GET /portal/config => {refused}
        401 GET /portal/osk.json => {refused}
        401 GET /portal/osk.js/x => {refused}
        200 GET /portal/offline => ~No connection to MiOS
        200 GET /portal/icon-maskable.svg => ~<svg
        200 GET /portal/icon-monochrome.svg => ~<svg
        200 GET /portal/manifest.webmanifest => ~start_url
        200 GET /sw.js => ~addEventListener
        200 GET /portal/glass.css => @content-type: text/css; charset=utf-8 | ~:root{{--bg:# | !password | !secret | !token
        200 GET /portal/osk.js => @location:
        200 GET /login | Cookie: __Host-mios_device=1.x => ~Resume device sign-in | ~without a password | ~name="password"
        403 GET /login | Tailscale-Funnel-Request: ?1"#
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
    // A page of another machine's Portal reads the counts with the session, and nothing else.
    let (stats, mesh) = ("/portal/home/stats", "https://b550.tail0000.ts.net");
    let (page, admitted) = (
        format!("Cookie: {session} | Origin: {mesh}"),
        format!("@access-control-allow-origin: {mesh} | @access-control-allow-credentials: true"),
    );
    pipe.check(&format!(
        r#"200 GET {stats} | {page} => .user="owner" | .signed_in=true
        200 OPTIONS {stats} | Origin: {mesh} => .user=null | .signed_in=false
        401 GET {stats} | Origin: {mesh} => {admitted} | {{"error":"sign in to the MiOS Portal first"}}
        401 POST {stats} | {page}
        401 GET /portal/home.json | {page} => {refused_there}
        401 GET {stats} | Cookie: {session} | Origin: https://evil.example => {refused_there}
        401 GET {stats} | Cookie: {session} | Origin: http://b550.tail0000.ts.net => {refused_there}
        401 OPTIONS {stats} | Origin: https://evil.example => {refused_there}"#,
        refused_there = "@access-control-allow-origin:"
    ))
    .await;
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
    let keys = json!({"keys": {"planted-caller-key": {"principal": "ci-runner", "scope": "full"},
                               "narrow-caller-key": {"principal": "reader", "scope": "read"}}});
    std::fs::write(pipe._folder.path().join("keys.json"), keys.to_string()).unwrap();
    let strangers = format!(
        r#"401 GET /v1/mcp/dispatch
        401 GET /portal/session
        401 GET /portal/terminal/1
        401 GET /v1/models
        403 GET /terminal | {WEBSOCKET}
        403 GET /terminal | {WEBSOCKET} | Tailscale-User-Login: owner@example.com
        401 GET /v1 | Tailscale-User-Login: owner@example.com
        401 GET /v1 | Authorization: Bearer narrow-caller-key
        200 GET /v1 | Authorization: Bearer planted-caller-key => .principal={{"principal":"ci-runner","scope":"full","via":"caller-key"}}"#
    );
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
                401 GET /v1 | Cookie: mios_portal={token} | Origin: http://192.168.1.2:9999
                101 GET /terminal | {WEBSOCKET} | Cookie: mios_portal={token} | Origin: http://192.168.1.2:8700
                403 GET /terminal | {WEBSOCKET} | Cookie: mios_portal={token} | Origin: http://192.168.1.2:9999
                403 GET /terminal | {WEBSOCKET} | Cookie: mios_portal={token} | Origin: http://evil.example
                401 POST /portal/login | body: password=x
                {strangers}"
            ),
        ),
        (
            "100.64.0.1:8700",
            "100.64.0.9:40000",
            &format!(
                r#"200 GET /v1 => .principal={who} | .user="tailnet:owner@example.com"
                101 GET /terminal | {WEBSOCKET}
                401 GET /v1 | Origin: https://evil.example
                401 GET /v1 | Host: rebound.example"#
            ),
        ),
        (
            "100.64.0.1:8700",
            "100.64.0.10:40000",
            &strangers,
        ),
        // This machine goes on to the check of its own accounts.
        ("127.0.0.1:8700", "127.0.0.1:41000", local),
        ("[::1]:8700", "[::1]:41000", local),
        ("100.64.0.1:8700", "100.64.0.1:41000", local),
    ] {
        let usual = [("Host", server), PROXIED[1], PROXIED[2]];
        check(&pipe.router, &usual, &direct(server, peer), rows).await;
    }
    // A program here behind a container bridge has another address than the server, but the kernel names it: it goes on
    // to that check too. Real sockets, because the kernel is asked.
    let route = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    route
        .connect("192.0.2.1:9") // sends nothing, only picks this machine's own address
        .expect("this case needs an address other than loopback");
    let own = route.local_addr().unwrap().ip();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = listener.local_addr().unwrap();
    let program = tokio::net::TcpSocket::new_v4().unwrap();
    program.bind((own, 0).into()).unwrap();
    let program = program.connect(server).await.unwrap();
    let named = program.local_addr().unwrap().to_string();
    let gate = Gate {
        local_port: server.port(),
        ..test_gate()
    };
    let router = gate.around(&pipe.app, pipe.routes.clone());
    let server = server.to_string();
    for (peer, rows) in [
        (
            named,
            format!("200 GET /v1 => .tailnet=false\n101 GET /terminal | {WEBSOCKET}"),
        ),
        // The same address, but no program here has the port.
        (
            format!("{own}:1"),
            format!("401 GET /v1 => {refused}\n403 GET /terminal | {WEBSOCKET}"),
        ),
    ] {
        let usual = [("Host", &*server)];
        check(&router, &usual, &direct(&server, &peer), &rows).await;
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
    headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
    // Only a proxy here is believed.
    let chain = "6.6.6.6, 100.64.0.9, 127.0.0.1";
    for (peer, chain, client, scheme) in [
        ("127.0.0.1:5", chain, "100.64.0.9", "wss"),
        ("127.0.0.1:41000", "127.0.0.9", "127.0.0.9", "wss"),
        ("192.168.1.9:5", chain, "192.168.1.9", "ws"),
    ] {
        headers.insert("x-forwarded-for", HeaderValue::from_static(chain));
        let mut scope = Scope {
            peer: Some(peer.parse().unwrap()),
            ..Scope::default()
        };
        forwarded(&headers, true, &mut scope);
        assert_eq!((&*scope.client, &*scope.scheme), (client, scheme), "{peer}");
        // It does not hide the caller's own socket.
        assert_eq!(scope.peer, peer.parse().ok(), "{peer}");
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
            unix(Some((5, 850, 850))),
            r#"200 GET /v1/x => "peercred:uid=850""#.into(),
        ),
        (unix(Some((5, 1007, 1007))), stranger("1007")),
        // An account that the image no longer has.
        (unix(Some((5, 815, 815))), stranger("815")),
        (unix(None), stranger("unknown")),
    ] {
        check(&router, &[("authorization", "")], &scope, &rows).await;
    }
}

/// A service on a unix socket that takes websockets, and says its name and what it was sent; how many requests it got.
fn on_socket(
    path: &std::path::Path,
    name: &'static str,
) -> (Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let got = Arc::new(AtomicUsize::new(0));
    let count = got.clone();
    let answer = any(
        move |upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>, headers: HeaderMap| {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                match upgrade {
                    Ok(upgrade) => upgrade.protocols(["tty"]).on_upgrade(|_| async {}),
                    Err(_) => respond(200, &[], format!("{name} {headers:?}")),
                }
            }
        },
    );
    let listener = tokio::net::UnixListener::bind(path).unwrap();
    let service = Router::new().fallback_service(answer);
    let serving = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
    (got, serving)
}

#[test]
fn the_socket_admits_accounts_that_the_image_has() {
    let accounts = include_str!("../../../../../usr/lib/sysusers.d/50-mios.conf");
    let uid = |line: &str| {
        let mut words = line.strip_prefix("u ")?.split_whitespace();
        let (name, id) = (words.next()?, words.next()?);
        Some((name.to_owned(), id.split(':').next()?.parse::<u32>().ok()?))
    };
    let uids: std::collections::HashMap<_, _> = accounts.lines().filter_map(uid).collect();
    assert_eq!(ALLOWED_LOCAL_UIDS, [0, uids["mios-ai"], 1000]);
}

#[tokio::test]
async fn the_gate_leads_each_person_to_their_own_service() {
    let folder = tempfile::tempdir().unwrap();
    let tailscaled = authn::tests::tailscaled(folder.path());
    let mut pipe = Pipe::new(&format!(
        "[security]\noffbox_accept = [\"caller_key\", \"whois\"]\ntailnet_allow_users = [\"owner@example.com\"]\n\
         tailscaled_socket = {tailscaled:?}\n[desktop.portal.person]\nenable = true\nsocket = \"FOLDER/{{user}}.sock\""
    ));
    let own = pipe._folder.path();
    let keys = json!({"keys": {"planted-caller-key": {"principal": "ci", "scope": "full"}}});
    std::fs::write(own.join("keys.json"), keys.to_string()).unwrap();
    let (theirs, _serving) = on_socket(&own.join("nobody.sock"), "their Portal");
    let (ide, serving) = on_socket(&own.join("ide.sock"), "the IDE");
    let door = Forward {
        path: own.join("ide.sock"),
        what: "the IDE".into(),
    };
    let gate = Gate {
        doors: [(8900, door)].into(),
        ..test_gate()
    };
    pipe.router = gate.around(&pipe.app, pipe.routes.clone());
    let count = |of: &AtomicUsize| of.load(std::sync::atomic::Ordering::SeqCst);
    let socket = format!(
        "{WEBSOCKET} | Sec-WebSocket-Version: 13 | Sec-WebSocket-Key: bWlvcy1wb3J0YWwtdGVzdA=="
    );
    let owner = pipe.sign_in("owner", "own pässword").await;
    let person = pipe.sign_in("nobody", "own pässword").await;
    let token = owner.trim_start_matches("__Host-mios_portal=");

    // A person's own Portal, which the owner never gets.
    let term = format!("GET /portal/term/8310 | {socket} | Sec-WebSocket-Protocol: tty");
    pipe.check(&format!(
        "200 GET /portal/session | Cookie: {person} => ~their Portal | !mios_portal
        101 {term} | Cookie: {person} => @sec-websocket-protocol: tty
        404 GET /portal/session | Cookie: {owner} => ~this machine only"
    ))
    .await;
    assert_eq!(count(&theirs), 2);
    let given = |services: Value| {
        pipe.change(|t| t.accounts[3]["meta"] = json!({ "services": services }));
    };
    given(json!(["forge"]));
    pipe.check(&format!(
        "401 GET /portal/session | Cookie: {person} => !their Portal
        403 {term} | Cookie: {person}"
    ))
    .await;
    given(json!(["portal"]));
    assert_eq!(count(&theirs), 2, "without portal in the login database");

    // The IDE has no login of its own.
    let usual = [
        ("Host", "code-server.tail0000.ts.net"),
        PROXIED[1],
        PROXIED[2],
    ];
    let at = |address: &str, peer: &str| Scope {
        cut: pipe.scope.cut.clone(),
        ..direct(address, peer)
    };
    let door = at("127.0.0.1:8900", "127.0.0.1:1");
    let evil = "Origin: https://evil.tail0000.ts.net";
    let rows = format!(
        "303 GET / | Accept: text/html => @location: /login
        401 GET /healthz
        403 GET /stable-x | {socket}
        200 GET /login | Accept: text/html => ~action=\"/portal/login\" | !the IDE
        403 GET /stable-x | {socket} | Cookie: {owner} | {evil}
        401 GET / | Cookie: {owner} | {evil}
        403 GET / | Cookie: {owner} | Tailscale-Funnel-Request: ?1
        401 GET / | Authorization: Bearer planted-caller-key
        403 GET / | Cookie: {person} | Accept: text/html
        403 GET /x | Cookie: {person} => {{\"error\":\"administrators only\"}}
        403 GET /stable-x | {socket} | Cookie: {person}
        401 GET /sw.js"
    );
    check(&pipe.router, &usual, &door, &rows).await;
    // What signs a program or a device in elsewhere opens no IDE.
    let (key, device) = (
        "Authorization: Bearer planted-caller-key",
        "100.64.0.9:40000",
    );
    for (port, status) in [(8730, 200), (8900, 401)] {
        let scope = at(&format!("100.64.0.1:{port}"), device);
        let rows = format!("{status} GET /v1\n{status} GET /v1 | {key}");
        check(&pipe.router, &usual, &scope, &rows).await;
    }
    assert_eq!(
        (count(&ide), count(&theirs)),
        (0, 2),
        "nobody was let through"
    );
    let rows = format!(
        "200 GET / | Cookie: {owner} | Accept: text/html => ~the IDE | !{token} | !mios_portal
        101 GET /stable-x | {socket} | Cookie: {owner} | Origin: https://code-server.tail0000.ts.net"
    );
    check(&pipe.router, &usual, &door, &rows).await;
    assert_eq!(count(&ide), 2);
    let elsewhere = format!(
        "200 GET /v1 | Cookie: {owner} => .user=\"owner\"
        200 GET /sw.js => ~addEventListener"
    );
    check(&pipe.router, &usual, &pipe.scope, &elsewhere).await;
    serving.abort();
    std::fs::remove_file(pipe._folder.path().join("ide.sock")).unwrap();
    let rows = format!("503 GET / | Cookie: {owner} | Accept: text/html => ~The IDE is starting");
    check(&pipe.router, &usual, &door, &rows).await;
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
    let changes: [(&str, Change); 5] = [
        ("signed out", |t| t.sessions.clear()),
        ("switched off", |t| t.accounts[0]["enabled"] = false.into()),
        ("a new password", |t| {
            t.accounts[0]["password_hash"] = "$6$other".into()
        }),
        ("deleted", |t| t.accounts[0]["name"] = "gone".into()),
        ("too old", |t| t.sessions[0]["expires"] = 1.0.into()),
    ];
    let (pipe, alone) = (Pipe::new(""), Pipe::of("", false));
    for (pipe, password) in [(&pipe, "own pässword"), (&alone, "planted login")] {
        for (what, change) in changes {
            let what = format!("{what}, {password}");
            let session = pipe.sign_in("owner", password).await;
            assert_eq!(pipe.opened(&session).await, EVERYTHING, "{what}");
            pipe.change(change);
            assert_eq!(pipe.opened(&session).await, NOTHING, "{what}");
            pipe.change(|t| {
                t.sessions.clear();
                t.accounts[0]["name"] = "owner".into();
                t.accounts[0]["enabled"] = true.into();
                t.accounts[0]["password_hash"] = OWN_PASSWORD.into();
            });
        }
    }
    // A signature without its login signs nobody in.
    for text in ["owner", "a text of its own"] {
        let token = portal::portal_make_token(&alone.app, text, None);
        assert!(portal::portal_token_ok(&alone.app, Some(&token)));
        let opened = alone.opened(&format!("__Host-mios_portal={token}")).await;
        assert_eq!(opened, NOTHING, "{text}");
    }
    let session = pipe.sign_in("owner", "own pässword").await;
    pipe.down(true); // the person can try again
    pipe.check(&format!(
        "503 GET /v1 | Cookie: {session}
        503 GET /v1 | Cookie: {session} | Accept: text/html => ~{NO_ANSWER}
        403 GET /terminal | {WEBSOCKET} | Cookie: {session}
        503 GET /portal/logout | Cookie: {session} => @set-cookie:"
    ))
    .await;
    pipe.down(false);
    // One that hangs is no answer after 2 seconds, however many tokens there are, and an open request ends within 5.
    *pipe.app.part::<Store>().hangs.lock().unwrap() = Duration::from_secs(8);
    let bearer = session.replace("__Host-mios_portal=", "Bearer ");
    let (began, both) = (
        Instant::now(),
        [("Cookie", &*session), ("Authorization", &bearer)],
    );
    let status = pipe.ask("GET", "/v1", &both).await.0;
    let took = began.elapsed().as_secs();
    assert!(status == 503 && (2..4).contains(&took), "{status} {took}");
    assert_eq!(ANSWER_S + RECHECK_S, 5);
    *pipe.app.part::<Store>().hangs.lock().unwrap() = Duration::ZERO;

    let other = pipe.sign_in("owner", "own pässword").await;
    let ended = pipe.sign_in("owner", "own pässword").await;
    pipe.change(|t| t.accounts[0]["enabled"] = false.into());
    pipe.check(&format!("303 GET /portal/logout | Cookie: {ended}"))
        .await;
    pipe.change(|t| t.accounts[0]["enabled"] = true.into());
    let opened = pipe.opened(&ended).await;
    assert_eq!(opened, NOTHING, "signed out while switched off");
    // Another machine's page signs nobody out.
    pipe.check(&format!(
        "401 GET /portal/logout | Cookie: {session} | Sec-Fetch-Site: same-site
        200 GET /v1 | Cookie: {session}
        303 GET /portal/logout | Cookie: {session} => @location: /login
        401 GET /v1 | Cookie: {session}"
    ))
    .await;
    assert_eq!(pipe.opened(&session).await, NOTHING);
    assert_eq!(pipe.opened(&other).await, EVERYTHING, "another device");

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
        (&*node(""), phone, "phone (iOS), anna@example.com", 2),
        (&node(r#""Tags": ["tag:mios"],"#), phone, "phone (iOS)", 2),
        (&node(""), "--socket=/tmp/x", "--socket=/tmp/x", 0),
        // One bad address, and none of the answer's counts. A tailnet address holds the login by itself.
        (&node("").replace("/32", "/33"), phone, phone, 1),
        (
            &node(""),
            "uid 1005",
            "A program on this machine (uid 1005)",
            0,
        ),
        ("echo no match", phone, phone, 1),
        ("exec /bin/sleep 20", phone, phone, 1),
        ("echo no match", "192.168.1.9", "192.168.1.9", 0),
        ("echo no match", "100.128.0.9", "100.128.0.9", 0),
        ("echo no match", "fd7a::9", "fd7a::9", 0),
    ] {
        std::fs::write(&program, format!("#!/bin/sh\n{says}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let known = addresses[..known].to_vec();
        assert_eq!(
            device(&pipe.app, asked).await,
            (name.into(), known),
            "{asked}: {says}"
        );
    }
    let asked = "fd7a:115c:a1e0:0::9";
    let known = vec!["fd7a:115c:a1e0::9".to_owned()];
    assert_eq!(device(&pipe.app, asked).await, (asked.into(), known));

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
        ("anna", "own pässword", true), // which forgives the attempts before
        ("somebody", "own pässword", false),
        ("off", "own pässword", false),
        ("program", "own pässword", false),
        ("a%00b", "own pässword", false),
        ("anna", "own pässword", true),
        ("owner", "planted login", false),
        ("anna", "planted login", false),
    ] {
        let cookie = pipe.sign_in(user, password).await;
        assert_eq!(!cookie.is_empty(), want, "{user}");
    }
    // The kernel names nobody behind the proxy here, so every address is the proxy's own.
    let no = "POST /portal/login | Accept: application/json | body: password=no";
    // Opening the login address is no attempt.
    let opened = "405 GET /portal/login\n".repeat(8);
    pipe.check(&format!(
        r#"200 POST /portal/login | Accept: application/json | body: password=own+p%C3%A4ssword => .user="owner" | .expires_in=604800 | @cache-control: no-store
        {opened}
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

    // Nor one that somebody made their own.
    let published = "$6$saltsalt$56AUsbwcBXupaqP7X3gN62LnBdCfFkP.giRKVISb3sFvE1.kWTefYekmOGyRmQ/Z2SAtV3FXW367vLIFhQDYX/";
    assert!(crypt_accepts("mios", published));
    let app = alone("[accounts]\napply = [\"portal\"]", "planted login");
    for app in [&app, &pipe.app] {
        assert!(!password_ok(app, "owner", "mios", &json!(published)).await);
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

#[tokio::test]
async fn one_login_database_decides_on_every_machine() {
    let home = "[desktop.portal.person_home]\nnote = \"Ask <the> owner\"";
    let (here, there) = (Pipe::new(home), Pipe::new(home));
    here.change(|t| t.accounts[2]["password_hash"] = YESCRYPT.into());
    for (user, password, want) in [
        ("owner", "planted login", false),
        ("anna", "own pässword", false), // the owner's
        ("anna", "own phrasE", false),
        ("anna", "own phrase", true),
        ("owner", "own pässword", true),
    ] {
        let session = here.sign_in(user, password).await;
        assert_eq!(!session.is_empty(), want, "{user}: {password}");
    }
    let session = here.sign_in("owner", "own pässword").await;
    let anna = here.sign_in("anna", "own phrase").await;
    assert_eq!(here.opened(&anna).await, [403; 3], "no administrator");
    here.check(&format!(
        r#"403 GET / | Cookie: {anna} | Accept: text/html => ~Ask &lt;the&gt; owner
        200 GET /login => ~name="username""#
    ))
    .await;
    here.change(|t| t.accounts[2]["is_admin"] = true.into());
    assert_eq!(here.opened(&anna).await, EVERYTHING, "an administrator");
    here.check_here(
        r#"200 GET /portal/administrator?uid=1006 => {"admin":true}
        200 GET /portal/administrator?uid=1005 => {"admin":false}
        200 GET /login => !name="username" | ~name="password""#,
    )
    .await;
    let asked = format!("404 GET /portal/administrator?uid=1006 | Cookie: {anna}");
    here.check(&asked).await;

    // Signed in on one machine, the other knows the person, and gives a program a token that works on both.
    here.hand_over(&there);
    assert_eq!(here.opened(&session).await, NOTHING);
    assert_eq!(there.opened(&session).await, EVERYTHING, "another machine");
    let program = |pipe, client| Program {
        pipe,
        session: session.clone(),
        client,
    };
    let (_, client) = register(&there, &[BACK]).await;
    let token = program(&there, client.clone()).token("/mcp").await;
    let (_, pending) = program(&there, client.clone()).allow(AS_IS).await;
    there.hand_over(&here);
    let program = program(&here, client);
    let status = program.exchange(&pending, AS_IS).await.0;
    assert_eq!(status, 200, "a code of another machine");
    let tools = format!("{AI}/mcp");
    assert_eq!(service(&here, &tools, &token).await, 200);
    let opened = here.opened(&format!("__Host-mios_portal={token}")).await;
    assert_eq!(opened, NOTHING, "a program's token");

    // A machine's own password opens that machine itself, also without PostgreSQL, and nothing else.
    here.down(true);
    let at = [
        ("host", "127.0.0.1:8700"),
        ("body", "password=planted+login"),
    ];
    let scope = direct("127.0.0.1:8700", "127.0.0.1:41000");
    let made = send(&here.router, &[], &scope, "POST", "/portal/login", &at).await;
    let own = latin1(&made.headers()["set-cookie"]);
    assert!(made.status() == 303 && !own.contains("Secure"), "{own}");
    let own = own.split(';').next().unwrap();
    here.check_here(&format!("404 GET /portal/terminal/0 | cookie: {own}"))
        .await;
    here.down(false);
    for own in [own.to_owned(), format!("__Host-{own}")] {
        assert_eq!(here.opened(&own).await, NOTHING, "{own}");
    }
    let shared = session.trim_start_matches("__Host-");
    let row = format!("303 GET /portal/terminal/0 | cookie: {shared} => @location: /login");
    here.check_here(&row).await;

    here.change(|t| t.accounts[2]["enabled"] = false.into());
    assert_eq!(here.opened(&anna).await, NOTHING, "switched off");
    here.down(true); // no answer is a no to everything
    assert_eq!(here.opened(&session).await, [503, 503, 403]);
    assert_eq!(service(&here, &tools, &token).await, 503);
    assert_eq!(program.allow(AS_IS).await.0, 503);
    here.check(&format!(
        "503 GET /portal/logout | Cookie: {session}
        503 POST /portal/login | body: username=owner&password=own+p%C3%A4ssword"
    ))
    .await;
    here.down(false);
    assert_eq!(here.opened(&session).await, EVERYTHING);
    here.hand_over(&there);
    there
        .check(&format!("303 GET /portal/logout | Cookie: {session}"))
        .await;
    there.hand_over(&here);
    assert_eq!(here.opened(&session).await, NOTHING, "signed out there");
    assert_eq!(service(&here, &tools, &token).await, 401);

    // On the machine's own address only an administrator's password from that database counts besides its own.
    // A login was applied, so without a shared database only that lack refuses the right password.
    let on_the_machine = |shared: bool| {
        let app = App::for_test("[accounts]\napply = [\"portal\"]", &[]);
        let servers = Mutex::new(vec!["one".to_owned(); usize::from(shared)]);
        app.preset(SharedLogin { servers });
        app.preset(Portal {
            toml: Arc::new(json!({"identity": {"username": "captain"}})),
            ..portal_part("", "") // as where no login was applied
        });
        let row = |name: &str, uid: u32, meta: Value| {
            json!({"name": name, "uid": uid, "is_admin": false, "meta": meta, "enabled": true,
                   "password_hash": OWN_PASSWORD})
        };
        *app.part::<Store>().tables.lock().unwrap() = Some(Tables {
            accounts: vec![
                row("captain", 1000, json!({})),
                row("anna", 2000, json!({"services": ["portal"]})),
            ],
            ..Tables::default()
        });
        app
    };
    let right = "password=own+p%C3%A4ssword";
    for (what, shared, down, form, want) in [
        (
            "a password alone is the owner's",
            true,
            false,
            right.into(),
            200,
        ),
        ("a wrong one", true, false, "password=x".into(), 401),
        (
            "a regular person",
            true,
            false,
            format!("username=anna&{right}"),
            401,
        ),
        (
            "no such account",
            true,
            false,
            format!("username=x&{right}"),
            401,
        ),
        ("no answer", true, true, right.into(), 503),
        ("no shared logins", false, false, right.into(), 401),
        (
            "an empty password asks nobody",
            true,
            true,
            "password=".into(),
            401,
        ),
    ] {
        let app = on_the_machine(shared);
        let down_ = &app.part::<Store>().down;
        down_.store(down, std::sync::atomic::Ordering::SeqCst);
        let router = portal::router().with_state(app.clone());
        let headers = [("accept", "application/json"), ("body", &*form)];
        let scope = Scope::default();
        let answer = send(&router, &[], &scope, "POST", "/portal/login", &headers).await;
        let (status, _, body) = parts(answer).await;
        assert_eq!(status, want, "{what}: {body}");
        if want == 200 {
            let body: Value = serde_json::from_str(&body).unwrap();
            assert_eq!(body["user"], "captain");
            assert!(portal::portal_token_ok(&app, body["token"].as_str()));
        }
    }

    // Only the shared database is asked where there is one, else only this machine's own.
    for shared in [true, false] {
        let ((own, own_asked), (all, all_asked)) = (hangs_up().await, hangs_up().await);
        let env = [
            ("MIOS_PGVECTOR_HOST", "127.0.0.1"),
            ("MIOS_PORTS_PGVECTOR", &*own),
        ];
        let app = App::for_test("", &env);
        let server = format!("host=127.0.0.1 dbname=login user=one port={all}");
        let servers = Mutex::new(vec![server; usize::from(shared)]);
        app.preset(SharedLogin { servers });
        let count = |asked: &AtomicUsize| asked.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(db(&app, "SELECT 1", None).await, None);
        let asked = (count(&own_asked) > 0, count(&all_asked) > 0);
        assert_eq!(
            asked,
            (!shared, shared),
            "asked (its own, the shared), shared: {shared}"
        );
        // Its failure does not pause the machine's own database for others, as theirs does.
        for pauses in [false, true] {
            let before = count(&own_asked);
            assert!(pg::execute(&app, "SELECT 1", &json!({})).await.is_none());
            assert_eq!(count(&own_asked) == before, pauses, "shared: {shared}");
        }
    }
}

/// A server that hangs up on everybody: its port, and how many came.
async fn hangs_up() -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port().to_string();
    let asked = Arc::new(AtomicUsize::new(0));
    let came = asked.clone();
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            came.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (port, asked)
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
    for (own, scheme, host, origin) in [
        (true, "https", "p.t.ts.net", "https://p.t.ts.net"),
        (true, "https", "p.t.ts.net:443", "https://p.t.ts.net"),
        (false, "https", "p.t.ts.net", "http://p.t.ts.net"),
        (false, "https", "p.t.ts.net", "http://p.t.ts.net:443"),
        (false, "https", "p.t.ts.net", "https://p.t.ts.net:8443"),
        (false, "https", "p.t.ts.net", "null"),
        (true, "wss", "p.t.ts.net", "https://p.t.ts.net"),
        (true, "http", "[fd7a::1]:8700", "http://[fd7a::1]:8700"),
        (false, "http", "[fd7a::1]:8700", "http://[fd7a::2]:8700"),
        (false, "http", "", "http://"),
    ] {
        let conn = axum::http::Request::builder().header("host", host);
        let conn = conn.header("origin", origin).body(()).unwrap();
        let (mut conn, ()) = conn.into_parts();
        mark(&mut conn, |scope| scope.scheme = scheme.into());
        assert_eq!(own_page(&conn), own, "{origin} at {scheme}://{host}");
    }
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
const HOSTED: &str = "https://app.example.com/callback?a=1";
const AS_IS: (&str, &str) = ("", "");

fn proof(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

/// The status, and the program's client_id.
async fn register(pipe: &Pipe, callbacks: &[&str]) -> (u16, String) {
    let body = json!({ "redirect_uris": callbacks }).to_string();
    let body = [("body", body.as_str())];
    let (status, _, body) = pipe.ask("POST", "/portal/register", &body).await;
    let made: Value = serde_json::from_str(&body).unwrap();
    let client = made["client_id"].as_str().unwrap_or_default();
    (status, client.to_owned())
}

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
        let proof = proof(VERIFIER);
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

    /// A token for `https://<AI><path>`.
    async fn token(&self, path: &str) -> String {
        let resource = format!("https://{AI}{path}");
        let resource = ("resource", resource.as_str());
        let (status, code) = self.allow(resource).await;
        assert_eq!(status, 303, "{path}");
        let (status, token) = self.exchange(&code, resource).await;
        assert_eq!(status, 200, "{path}");
        token
    }
}

/// What this machine answers its service at `host` about a request with this token.
async fn service(pipe: &Pipe, host: &str, token: &str) -> u16 {
    let here = direct("127.0.0.1:8700", "127.0.0.1:41000");
    let bearer = format!("Bearer {token}");
    let headers = [("host", "127.0.0.1:8700"), ("authorization", &bearer)];
    let path = format!("/portal/session?host={host}");
    let answer = send(&pipe.router, &[], &here, "GET", &path, &headers).await;
    answer.status().as_u16()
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

    let pipe = Pipe::new("[security]\nhost_guard_suffixes = [\".ts.net\"]"); // as shipped
    let session = pipe.sign_in("owner", "own pässword").await;
    let good = json!({ "redirect_uris": [BACK, HOSTED] }).to_string();
    let sent = [("body", good.as_str())];
    let (status, _, body) = pipe.ask("POST", "/portal/register", &sent).await;
    let made: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (status, &made["redirect_uris"]),
        (201, &json!([BACK, HOSTED]))
    );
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
    let (_, other) = register(&pipe, &["http://127.0.0.1:5999/other"]).await;
    assert!(other.len() == 32 && other != program.client);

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
        200 GET {page} | Cookie: {session} => ~<p>A program on this device asks to use <b>{AI}/mcp</b> as <b>owner</b>.</p>
        200 GET {hosted} | Cookie: {session} => ~<p>The website <b>app.example.com</b> asks to use <b>{AI}/mcp</b> as | @content-security-policy: frame-ancestors 'none'
        401 POST {page} | Cookie: {session} | Origin: https://other.tail0000.ts.net => @location:
        400 GET {unknown} | Cookie: {session} => ~does not know this program",
        hosted = program.page(("redirect_uri", HOSTED)),
        unknown = program.page(("client_id", "00000000000000000000000000000000")),
    ))
    .await;
    // The issuer is the configured address, whatever Host the caller sends; one outside the tailnet gets no answer.
    let known = "GET /.well-known/oauth-authorization-server | Host:";
    let guard = from_fn_with_state(pipe.app.clone(), crate::host_guard::host_guard_mw);
    let guarded = test_gate().around(&pipe.app, pipe.routes.clone().layer(guard));
    let rows = format!(
        r#"200 {known} other.tail0000.ts.net => .issuer="{ORIGIN}" | .token_endpoint="{ORIGIN}/portal/token"
        403 {known} evil.example => !issuer"#
    );
    check(&guarded, &PROXIED, &pipe.scope, &rows).await;
    let cookie = [("Cookie", session.as_str())];
    let (_, headers, _) = pipe.ask("POST", &page, &cookie).await;
    let to = latin1(&headers["location"]);
    let end = "&iss=https%3A%2F%2Fportal.tail0000.ts.net&state=s1";
    assert!(to.starts_with(BACK) && to.ends_with(end), "{to}");
    for change in [
        ("client_id", ""),
        ("client_id", "00000000000000000000000000000000"),
        ("client_id", "\0"),
        ("client_id", &other),
        ("redirect_uri", "http://127.0.0.1:5999/else"),
        ("redirect_uri", "http://x@127.0.0.1:5999/callback"),
        ("redirect_uri", "http://127.0.0.1:99999/callback"),
        ("redirect_uri", "https://app.example.com/callback?a=11"),
        ("redirect_uri", "https://app.example.com:8443/callback?a=1"),
        ("code_challenge", "x"),
        ("code_challenge_method", "plain"),
        ("resource", "https://ai.tail0000.ts.net/v1"),
        ("resource", "https://ai.tail0000.ts.net/"),
        ("resource", "https://ai.tail0000.ts.net/mcp/x"),
        ("resource", "https://ai.tail0000.ts.net/mcp#x"),
        ("resource", "https://x@ai.tail0000.ts.net/mcp"),
        ("resource", "http://ai.tail0000.ts.net/mcp"),
        ("resource", "ftp://ai.tail0000.ts.net/mcp"),
        ("resource", "https://forge.tail0000.ts.net/mcp"),
        ("resource", ""),
    ] {
        assert_eq!(program.allow(change).await.0, 400, "{change:?}");
    }
    pipe.down(true);
    let status = program.allow(("client_id", "\0")).await.0;
    assert_eq!(status, 400, "PostgreSQL is never asked for it");
    pipe.down(false);
    // Any port on the person's own device, the other service, and a website at its registered callback.
    let desktop = format!("https://{AI}/mcp/computer");
    for change in [
        ("redirect_uri", "http://127.0.0.1:6001/callback"),
        ("resource", &desktop),
        ("redirect_uri", HOSTED),
    ] {
        let (status, code) = program.allow(change).await;
        assert_eq!((status, code.len()), (303, 43), "{change:?}");
        let status = program.exchange(&code, change).await.0;
        assert_eq!(status, 200, "{change:?}");
    }
    // A proof has 43 to 128 of the allowed characters.
    for (verifier, want) in [
        ("v".to_owned(), 400),
        ("v".repeat(42), 400),
        ("v".repeat(43), 200),
        ("v".repeat(128), 200),
        ("v".repeat(129), 400),
        ("+".repeat(43), 400),
    ] {
        let (_, code) = program.allow(("code_challenge", &proof(&verifier))).await;
        let status = program
            .exchange(&code, ("code_verifier", &verifier))
            .await
            .0;
        assert_eq!(status, want, "{verifier}");
    }
    // A code ends after a minute.
    for (age, want) in [(57.0, 200), (61.0, 400)] {
        pipe.change(|t| t.codes.clear());
        let (_, code) = program.allow(AS_IS).await;
        pipe.change(|t| {
            t.codes[0]["expires"] = (t.codes[0]["expires"].as_f64().unwrap() - age).into()
        });
        let status = program.exchange(&code, AS_IS).await.0;
        assert_eq!(status, want, "after {age} seconds");
    }
    let (_, code) = program.allow(AS_IS).await;
    let all = (0..8).map(|_| program.exchange(&code, AS_IS));
    let all = futures_util::future::join_all(all).await;
    let mut all: Vec<_> = all.into_iter().map(|(status, _)| status).collect();
    all.sort();
    assert_eq!(all, [200, 400, 400, 400, 400, 400, 400, 400]);
    // A code works once, and a refusal spends it.
    let mut token = String::new();
    for (change, want) in [
        (AS_IS, 200),
        (("client_id", &other), 400),
        (("client_id", ""), 400),
        (("resource", ""), 400),
        (("resource", &desktop), 400),
        (("redirect_uri", HOSTED), 400),
        (("code_verifier", "x"), 400),
        (("code_verifier", &"x".repeat(43)), 400),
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
    pipe.check(&format!(
        "401 GET /v1 | Authorization: {bearer}
        404 GET /portal/session | Cookie: {session} => ~this machine only
        404 GET /portal/administrator?uid=1000 | Cookie: {session}"
    ))
    .await;
    let nobody = [("host", "127.0.0.1:8700")];
    check(&pipe.router, &nobody, &here, "401 GET /portal/session").await;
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
    assert_eq!(program.allow(AS_IS).await.0, 503);
    assert_eq!(register(&pipe, &[BACK]).await.0, 503);
}

#[tokio::test]
async fn a_token_opens_its_own_service_while_its_login_lasts() {
    let (tools, desktop) = (format!("{AI}/mcp"), format!("{AI}/mcp/computer"));
    for (shared, password) in [(false, "planted login"), (true, "own pässword")] {
        let pipe = Pipe::of("", shared);
        let mut program = Program {
            pipe: &pipe,
            session: pipe.sign_in("owner", password).await,
            client: register(&pipe, &[BACK]).await.1,
        };
        let own = program.session.trim_start_matches("__Host-mios_portal=");
        let made = program.token("/mcp").await;
        let tokens = [
            ("tools", made.clone()),
            ("desktop", program.token("/mcp/computer").await),
            ("Portal", own.to_owned()),
        ];
        for (host, want) in [
            (&*tools, "tools"),
            (&desktop, "desktop"),
            ("", "Portal"),
            (AI, ""),
            (&format!("{AI}/"), ""),
            (&format!("{tools}/x"), ""),
            ("forge.tail0000.ts.net", ""),
            ("forge.tail0000.ts.net/mcp", ""),
        ] {
            for (name, token) in &tokens {
                let status = service(&pipe, host, token).await;
                let want = if *name == want { 200 } else { 401 };
                assert_eq!(status, want, "{name} at {host:?}, shared: {shared}");
            }
        }
        // Neither is the other's as a cookie.
        let opened = pipe.opened(&format!("__Host-mios_portal={made}")).await;
        assert_eq!(opened, NOTHING);
        let cookie = program.session.trim_start_matches("__Host-");
        let asked = format!("GET /portal/session?host={tools} | cookie: {cookie}");
        pipe.check_here(&format!("401 {asked}")).await;
        if !shared {
            // A program that writes to this machine's database cannot change what a token is for.
            let id = hash(&made);
            for (host, want) in [(&desktop, 401), (&tools, 200)] {
                pipe.change(|t| {
                    let row = t.sessions.iter_mut().find(|row| row["id"] == id);
                    row.unwrap()["host"] = host.as_str().into();
                });
                assert_eq!(service(&pipe, host, &made).await, want, "moved to {host}");
            }
        }

        let ends: [(&str, Option<Change>); 3] = [
            ("signed out", None),
            (
                "switched off",
                Some(|t| t.accounts[0]["enabled"] = false.into()),
            ),
            (
                "a new password",
                Some(|t| t.accounts[0]["password_hash"] = "$6$z".into()),
            ),
        ];
        for (what, end) in ends {
            program.session = pipe.sign_in("owner", password).await;
            let token = program.token("/mcp").await;
            let (_, pending) = program.allow(AS_IS).await;
            assert_eq!(service(&pipe, &tools, &token).await, 200, "{what}");
            match end {
                Some(change) => pipe.change(change),
                None => {
                    let out = format!("303 GET /portal/logout | Cookie: {}", program.session);
                    pipe.check(&out).await;
                    let late = program.exchange(&pending, AS_IS).await.0;
                    assert_eq!(late, 400, "a code from before signing out");
                }
            }
            assert_eq!(service(&pipe, &tools, &token).await, 401, "{what}");
            pipe.change(|t| {
                t.accounts[0]["enabled"] = true.into();
                t.accounts[0]["password_hash"] = OWN_PASSWORD.into();
            });
        }
        // A person with the Portal but not ai.
        program.session = pipe.sign_in("owner", password).await;
        let token = program.token("/mcp").await;
        pipe.change(|t| {
            t.accounts[0]["uid"] = 1006.into();
            t.accounts[0]["meta"] = json!({"services": ["portal"]});
        });
        let cookie = program.session.trim_start_matches("__Host-");
        pipe.check_here(&format!("200 GET /portal/session | cookie: {cookie}"))
            .await;
        let without_ai = service(&pipe, &tools, &token).await;
        assert_eq!(without_ai, 401, "a person with the Portal but not ai");
    }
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

/// What the lists in place of PostgreSQL cannot show: that it accepts the statements, and answers one of several at once.
#[tokio::test]
#[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
async fn postgresql_itself_keeps_the_logins() {
    let database = crate::devices::testing::login_database("auth_logins").await;
    let person = |name: &str, uid: u32, enabled: bool, stored: &str, services: &str| {
        let meta = json!({"services": [services]});
        format!(
            "('{name}', 'user', {uid}, {enabled}, {}, {stored}, '{meta}')",
            [1000, 1006].contains(&uid)
        )
    };
    let own = format!("'{OWN_PASSWORD}'");
    let people = [
        person("owner", 1000, true, &own, ""),
        person("anna", 1006, true, &own, "portal"),
        person("chats", 1005, true, &own, "open-webui"),
        person("off", 1007, false, &own, "portal"),
        person("program", 1008, true, "NULL", "portal"),
    ]
    .join(", ");
    let sql =
        "INSERT INTO account (name, kind, uid, enabled, is_admin, password_hash, meta) VALUES";
    let sql = format!("{sql} {people}");
    database.client.batch_execute(&sql).await.unwrap();
    let pipe = Pipe::over("", vec![], |toml, env| database.app(toml, env));
    let server = pg::dsn(&pipe.app).unwrap();
    pipe.app
        .part::<SharedLogin>()
        .servers
        .lock()
        .unwrap()
        .push(server);
    for (user, want) in [
        ("owner", true),
        ("anna", true),
        ("chats", false),
        ("off", false),
        ("program", false),
        ("somebody", false),
        ("anna", true),
    ] {
        let session = pipe.sign_in(user, "own pässword").await;
        assert_eq!(!session.is_empty(), want, "{user}");
    }
    let nul = [("body", "username=a%00b&password=own+p%C3%A4ssword")];
    let (status, headers, _) = pipe.ask("POST", "/portal/login", &nul).await;
    assert!(
        status >= 300 && !headers.contains_key("set-cookie"),
        "{status}"
    );

    let program = Program {
        pipe: &pipe,
        session: pipe.sign_in("owner", "own pässword").await,
        client: register(&pipe, &[BACK]).await.1,
    };
    let (_, code) = program.allow(AS_IS).await;
    let all = (0..8).map(|_| program.exchange(&code, AS_IS));
    let all = futures_util::future::join_all(all).await;
    let mut given: Vec<_> = all.iter().map(|(status, _)| *status).collect();
    given.sort();
    assert_eq!(given, [200, 400, 400, 400, 400, 400, 400, 400]);
    let token = &all.iter().find(|(status, _)| *status == 200).unwrap().1;
    let (_, late) = program.allow(AS_IS).await;
    let older = "UPDATE portal_code SET expires = expires - 61";
    database.client.batch_execute(older).await.unwrap();
    assert_eq!(
        program.exchange(&late, AS_IS).await.0,
        400,
        "after a minute"
    );
    let tools = format!("{AI}/mcp");
    assert_eq!(service(&pipe, &tools, token).await, 200);
    let (_, pending) = program.allow(AS_IS).await;
    pipe.check(&format!(
        "303 GET /portal/logout | Cookie: {}",
        program.session
    ))
    .await;
    assert_eq!(program.exchange(&pending, AS_IS).await.0, 400, "signed out");
    assert_eq!(service(&pipe, &tools, token).await, 401, "signed out");
    // The table itself refuses a change that would lock the owner out, so this is another administrator.
    for (what, change, back) in [
        ("switched off", "enabled = false", "enabled = true"),
        ("deleted", "name = 'gone'", "name = 'anna'"),
        ("a new password", "password_hash = '$6$z'", "enabled = true"),
    ] {
        let session = pipe.sign_in("anna", "own pässword").await;
        assert_eq!(pipe.opened(&session).await, EVERYTHING, "{what}");
        let change = format!("UPDATE account SET {change} WHERE uid = 1006");
        database.client.batch_execute(&change).await.unwrap();
        assert_eq!(pipe.opened(&session).await, NOTHING, "{what}");
        let back = format!("UPDATE account SET {back} WHERE uid = 1006");
        database.client.batch_execute(&back).await.unwrap();
    }
}
