// AI-hint: Tests of the sign-in over an in-memory stand-in for its PostgreSQL tables: who gets in from where, how long, and what a program's token opens.
// AI-related: src/mios-rs/mios-agent-pipe/src/auth.rs, usr/lib/mios/agent-pipe/test_mios_portal.py, usr/lib/mios/agent-pipe/test_mios_devices.py
use super::{
    gate::*,
    oauth::{redirect_ok, same_redirect},
    *,
};
use crate::shared_login::SharedLogin;
use axum::{http::StatusCode, middleware::from_fn_with_state, routing::any};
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

    async fn send(
        &self,
        scope: Scope,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> Response {
        let mut request = axum::http::Request::builder().method(method).uri(path);
        let given = |name: &str| {
            headers
                .iter()
                .any(|(have, _)| have.eq_ignore_ascii_case(name))
        };
        for (name, value) in [
            ("Host", HOST),
            ("X-Forwarded-Proto", "https"),
            ("X-Forwarded-For", "100.64.0.9"),
        ] {
            if !given(name) {
                request = request.header(name, value);
            }
        }
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request
            .extension(scope)
            .body(Body::from(body.to_owned()))
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    /// Through the tailnet.
    async fn ask(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, HeaderMap, String) {
        parts(
            self.send(self.scope.clone(), method, path, headers, body)
                .await,
        )
        .await
    }

    async fn status(&self, path: &str, headers: &[(&str, &str)]) -> u16 {
        self.ask("GET", path, headers, "").await.0
    }

    /// The Cookie header after a login, "" when it was refused.
    async fn sign_in(&self, user: &str, password: &str) -> String {
        let form = format!("username={user}&password={}", quote(password, ""));
        let (status, headers, _) = self.ask("POST", "/portal/login", &[], &form).await;
        assert_eq!(status, 303);
        let cookie = headers.get("set-cookie").map(latin1).unwrap_or_default();
        cookie.split(';').next().unwrap_or_default().to_owned()
    }

    fn change(&self, change: impl FnOnce(&mut Tables)) {
        change(
            self.app
                .part::<Store>()
                .tables
                .lock()
                .unwrap()
                .as_mut()
                .unwrap(),
        );
    }

    fn down(&self, down: bool) {
        self.app
            .part::<Store>()
            .down
            .store(down, std::sync::atomic::Ordering::SeqCst);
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

async fn parts(response: Response) -> (u16, HeaderMap, String) {
    let (head, body) = response.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    (
        head.status.as_u16(),
        head.headers,
        String::from_utf8(body.to_vec()).unwrap(),
    )
}

const PAGE: (&str, &str) = ("Accept", "text/html");
const WEBSOCKET: [(&str, &str); 2] = [
    ("Connection", "keep-alive, Upgrade"),
    ("Upgrade", "websocket"),
];

#[test]
fn the_gates_fit_as_layers() {
    let app = App::for_test("", &[]);
    let _: Router = Router::new()
        .layer(from_fn_with_state(app.clone(), usage_completeness_mw))
        .layer(from_fn_with_state(app.clone(), inbound_auth_mw))
        .layer(from_fn_with_state(app, peercred_auth_mw));
}

#[tokio::test]
async fn the_tailnet_needs_a_session_for_everything_but_the_sign_in_pages() {
    let pipe = Pipe::new("");
    for path in [
        "/v1",
        "/",
        "/nothing/here",
        "/portal/%6cogin",
        "/portal/session",
    ] {
        let (status, headers, body) = pipe.ask("GET", path, &[], "").await;
        assert_eq!(
            (status, body.as_str()),
            (401, r#"{"error":"sign in to the MiOS Portal first"}"#),
            "{path}"
        );
        assert!(!headers.contains_key("set-cookie"));
    }
    let forged = [
        ("Authorization", "Bearer forged"),
        ("Cookie", "mios_portal=forged.0"),
        ("Tailscale-User-Login", "owner@example.com"),
        ("X-Forwarded-For", "127.0.0.1"),
        ("Host", "localhost"),
    ];
    assert_eq!(pipe.status("/v1", &forged).await, 401);
    assert_eq!(pipe.status("/terminal", &WEBSOCKET).await, 403);
    let (status, headers, _) = pipe.ask("GET", "/", &[PAGE], "").await;
    assert_eq!(
        (status, headers["location"].to_str().unwrap()),
        (303, "/login")
    );
    let ended = latin1(&headers["set-cookie"]);
    assert!(
        ended.starts_with("__Host-mios_portal=\"\"; expires="),
        "{ended}"
    );
    assert!(
        ended.ends_with(" GMT; Max-Age=0; Path=/; SameSite=lax; Secure"),
        "{ended}"
    );
    let (status, _, body) = pipe
        .ask("GET", "/login", &[("Cookie", "__Host-mios_device=1.x")], "")
        .await;
    assert!(
        status == 200
            && body.contains("Resume device sign-in")
            && body.contains("without a password")
    );
    assert_eq!(
        pipe.status("/login", &[("Tailscale-Funnel-Request", "?1")])
            .await,
        403
    );

    let session = pipe.sign_in("owner", "own pässword").await;
    assert!(session.starts_with("__Host-mios_portal="), "{session}");
    let bearer = format!("Bearer {}", session.split_once('=').unwrap().1);
    for headers in [
        ("Cookie", session.as_str()),
        ("Authorization", bearer.as_str()),
    ] {
        let (status, _, body) = pipe.ask("GET", "/v1", &[headers], "").await;
        let seen: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            (status, &seen["user"], &seen["signed_in"]),
            (200, &json!("owner"), &json!(true))
        );
        assert_eq!(
            seen["authorization"],
            Value::Null,
            "the Portal's token stays at the gate"
        );
    }
    let theirs = [
        ("Cookie", session.as_str()),
        ("Authorization", "Bearer theirs"),
    ];
    assert!(pipe
        .ask("GET", "/v1", &theirs, "")
        .await
        .2
        .contains("Bearer theirs"));
    let plain = session.trim_start_matches("__Host-");
    assert_eq!(pipe.status("/v1", &[("Cookie", plain)]).await, 401);
    for (headers, want) in [
        (vec![("Origin", ORIGIN)], 200),
        (vec![("Origin", "https://other.tail0000.ts.net")], 401),
        (vec![("Origin", "http://portal.tail0000.ts.net")], 401),
        (vec![("Origin", "null")], 401),
        (
            vec![
                ("Sec-Fetch-Site", "same-site"),
                ("Sec-Fetch-Mode", "no-cors"),
            ],
            401,
        ),
        (
            vec![
                ("Sec-Fetch-Site", "same-site"),
                ("Sec-Fetch-Mode", "navigate"),
            ],
            200,
        ),
        (vec![("Tailscale-Funnel-Request", "?1")], 403),
    ] {
        let all = [vec![("Cookie", session.as_str())], headers.clone()].concat();
        assert_eq!(pipe.status("/v1", &all).await, want, "{headers:?}");
    }
    let link = [
        ("Cookie", session.as_str()),
        ("Sec-Fetch-Site", "same-site"),
        ("Sec-Fetch-Mode", "navigate"),
    ];
    for path in [
        "/portal/proxy/3000/",
        "/portal/pr%6Fxy/3000/",
        "/portal/search?q=x",
    ] {
        assert_eq!(pipe.status(path, &link).await, 401, "{path}");
    }
}

#[tokio::test]
async fn a_request_the_server_did_not_mark_must_sign_in() {
    let (parts, ()) = axum::http::Request::new(()).into_parts();
    assert!(scope(&parts).tailnet && !scope(&parts).signed_in);
    let pipe = Pipe::new("");
    let request = axum::http::Request::get("/v1").body(Body::empty()).unwrap();
    assert_eq!(
        pipe.router.clone().oneshot(request).await.unwrap().status(),
        401
    );
    let alone = local_callers(Router::new().route("/v1", any(|| async { "in" })));
    let request = axum::http::Request::get("/v1").body(Body::empty()).unwrap();
    assert_eq!(alone.oneshot(request).await.unwrap().status(), 401);
}

#[tokio::test]
async fn a_session_ends_with_its_row_its_user_and_its_password() {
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
        assert_eq!(pipe.status("/v1", &cookie).await, 200, "{what}");
        pipe.change(change);
        assert_eq!(pipe.status("/v1", &cookie).await, 401, "{what}");
        pipe.change(|t| {
            t.sessions.clear();
            t.accounts[0]["enabled"] = true.into();
            t.accounts[0]["password_hash"] = OWN_PASSWORD.into();
        });
    }
    let session = pipe.sign_in("owner", "own pässword").await;
    let cookie = ("Cookie", session.as_str());
    pipe.down(true);
    assert_eq!(pipe.status("/v1", &[cookie]).await, 503);
    let (status, _, body) = pipe.ask("GET", "/v1", &[cookie, PAGE], "").await;
    assert!(status == 503 && body.contains(NO_ANSWER));
    let (status, headers, _) = pipe.ask("GET", "/portal/logout", &[cookie], "").await;
    assert!(
        status == 503 && !headers.contains_key("set-cookie"),
        "the person can try again"
    );
    pipe.down(false);
    pipe.ask(
        "GET",
        "/portal/logout",
        &[cookie, ("Sec-Fetch-Site", "same-site")],
        "",
    )
    .await;
    assert_eq!(
        pipe.status("/v1", &[cookie]).await,
        200,
        "another machine's page signs nobody out"
    );
    assert_eq!(pipe.status("/portal/logout", &[cookie]).await, 200);
    assert_eq!(pipe.status("/v1", &[cookie]).await, 401);
}

#[tokio::test]
async fn a_tool_that_waits_does_not_run_once_the_sign_in_is_gone() {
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
    let hung_up = pipe.ask("GET", "/slow", &cookie, "");
    let hung_up = tokio::time::timeout(Duration::from_millis(200), hung_up).await;
    assert!(hung_up.is_err());
    let limit = Duration::from_secs(5);
    let after = tokio::time::timeout(limit, ran.recv()).await;
    assert_eq!(after, Ok(Some(())), "it still ran for the one who hung up");
    let leave = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        pipe.change(|t| t.sessions.clear());
    };
    let (answer, ()) = tokio::join!(pipe.ask("GET", "/slow", &cookie, ""), leave);
    assert_eq!(answer.0, 500);
    let after = tokio::time::timeout(Duration::from_secs(1), ran.recv()).await;
    assert!(after.is_err(), "ran without the permission");
}

#[tokio::test]
async fn an_open_stream_and_an_open_terminal_end_with_their_session() {
    let mut pipe = Pipe::new("");
    let session = pipe.sign_in("owner", "own pässword").await;
    let cookie = ("Cookie", session.as_str());
    let stream = pipe
        .send(pipe.scope.clone(), "GET", "/stream", &[cookie], "")
        .await;
    let headers = [&WEBSOCKET[..], &[cookie]].concat();
    let terminal = pipe
        .send(pipe.scope.clone(), "GET", "/terminal", &headers, "")
        .await;
    assert_eq!(terminal.status(), StatusCode::SWITCHING_PROTOCOLS);
    let uncut = Scope {
        cut: None,
        ..pipe.scope.clone()
    };
    let refused = pipe.send(uncut, "GET", "/terminal", &headers, "").await;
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
    assert!(
        tokio::time::timeout(limit, ended).await.unwrap(),
        "broken off, not complete"
    );
    tokio::time::timeout(limit, pipe.cut.changed())
        .await
        .unwrap()
        .unwrap();
    assert!(*pipe.cut.borrow());

    let nobody: Still = Arc::new(|| Box::pin(async { None }));
    let began = Instant::now();
    until_lost(nobody, test_gate().hold).await;
    assert!(
        began.elapsed() >= Duration::from_millis(700),
        "no answer is a no only after the grace"
    );
}

#[tokio::test]
async fn who_may_sign_in_and_how_often() {
    let pipe = Pipe::new("");
    assert_ne!(pipe.sign_in("anna", "own pässword").await, "");
    for (user, password) in [
        ("chats", "own pässword"),
        ("nobody", "own pässword"),
        ("owner", "planted login"),
    ] {
        assert_eq!(pipe.sign_in(user, password).await, "", "{user}");
    }
    let json = [("Accept", "application/json")];
    let (status, headers, body) = pipe
        .ask("POST", "/portal/login", &json, "password=own+p%C3%A4ssword")
        .await;
    let body: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (status, &body["user"], &body["expires_in"]),
        (200, &json!("owner"), &json!(604_800))
    );
    assert_eq!(headers["cache-control"], "no-store");
    // The kernel names nobody behind the proxy here, so every address is the proxy's own.
    let mut answers = vec![];
    for _ in 0..6 {
        answers.push(
            pipe.ask("POST", "/portal/login", &json, "password=no")
                .await
                .0,
        );
    }
    assert_eq!(answers, [401, 401, 401, 401, 401, 429]);
    let (status, _, body) = pipe
        .ask("POST", "/portal/login", &[], "password=own+p%C3%A4ssword")
        .await;
    assert!(status == 429 && body.contains("<p>Too many attempts. Try again in 15 minutes.</p>"));
    assert!(!too_many_attempts(&pipe.app, "100.64.0.2"), "others go on");
    let old = Instant::now()
        .checked_sub(Duration::from_secs(ATTEMPTS_S - 60))
        .unwrap();
    for (what, tried, want) in [
        ("14 minutes", old, true),
        ("15 minutes", old - Duration::from_secs(60), false),
    ] {
        let tries = vec![tried; MAX_ATTEMPTS];
        let part = pipe.app.part::<SignIn>();
        part.attempts
            .lock()
            .unwrap()
            .insert("100.64.4.9".into(), tries);
        let spent = too_many_attempts(&pipe.app, "100.64.4.9");
        assert_eq!(spent, want, "attempts of {what} ago");
    }

    assert_eq!(
        local_admin_login(&pipe.app, "owner", "own pässword")
            .await
            .as_deref(),
        Some("owner")
    );
    for (user, password) in [("anna", "own pässword"), ("owner", "wrong")] {
        assert_eq!(
            local_admin_login(&pipe.app, user, password)
                .await
                .as_deref(),
            Some("")
        );
    }
    pipe.down(true);
    assert_eq!(
        local_admin_login(&pipe.app, "owner", "own pässword").await,
        None
    );
}

#[tokio::test]
async fn only_the_owner_decides_that_the_database_has_the_passwords() {
    let folder = tempfile::tempdir().unwrap();
    let shipped = folder.path().join("mios.toml");
    std::fs::write(
        &shipped,
        "[identity]\ndefault_password = \"shipped\"\n[portal]\npassword = \"p\"",
    )
    .unwrap();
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
    let app = alone("", "planted login");
    for (user, password, want) in [
        ("owner", "planted login", true),
        ("anna", "planted login", false),
        ("owner", "own pässword", false),
        ("owner", "", false),
    ] {
        assert_eq!(
            password_ok(&app, user, password, &stored).await,
            want,
            "{user} {password}"
        );
    }
    // (the setting, whose password opens the Portal: the person's own, the machine's)
    for (apply, own, machine) in [
        (r#"["portal"]"#, true, false),
        (r#"[1, "portal"]"#, true, false),
        (r#""portal""#, true, false),
        (r#""logins,portal""#, true, false),
        ("{ portal = true }", true, false),
        ("{ portal = false }", true, false),
        (r#"[["portal"]]"#, false, true),
        (r#"["Portal"]"#, false, true),
        (r#""logins""#, false, true),
        (r#"{ logins = "portal" }"#, false, true),
        ("[]", false, true),
        ("{}", false, true),
        (r#""""#, false, true),
        ("false", false, true),
        ("0", false, true),
        ("true", false, false),
        ("5", false, false),
    ] {
        let app = alone(&format!("[accounts]\napply = {apply}"), "planted login");
        for (user, password, want) in [
            ("owner", "own pässword", own),
            ("anna", "own pässword", own),
            ("owner", "planted login", machine),
            ("anna", "planted login", false),
        ] {
            let accepted = password_ok(&app, user, password, &stored).await;
            assert_eq!(accepted, want, "{apply}: {user} {password}");
        }
    }
    for published in ["mios", "shipped", "p", ""] {
        let app = alone("", published);
        assert!(
            !password_ok(&app, "owner", published, &stored).await,
            "{published}"
        );
    }
}

#[tokio::test]
async fn stored_hashes_are_checked_one_at_a_time() {
    let app = App::for_test("[accounts]\napply = [\"portal\"]", &[]);
    app.preset(SharedLogin {
        servers: Mutex::default(),
    });
    app.preset(portal_part("owner", "planted login"));
    let yescrypt =
        json!("$y$j9T$abcdefghijklmnopqrstu.$L0YYRZsQ65SDT2LzX6DQlHOVYjz6dgdt7SsJHM2JV9D");
    let checking = app.part::<SignIn>().checking.clone();
    let wait = Duration::from_millis(100);

    let turn = checking.lock().await;
    let mut login = Box::pin(password_ok(&app, "anna", "own phrase", &yescrypt));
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

#[test]
fn password_hashes_are_those_of_libcrypt() {
    for (password, stored) in [
        ("own pässword", OWN_PASSWORD),
        (&*"a".repeat(130), "$6$0123456789abcdef$PvZSErPxbFxIdUSd.emfqBu/mGaZ1yVkHQQIDuFhmzMmidmQwbYk0phO7ZpXH.0FWVU8v10YWteCaqz4js9Yl."),
        ("Hello world!", "$6$rounds=1000$roundstoolow$VTiyBzzTJoDUzG2edg6tTfnH44buhC6xQa2y1SRnr1w/dVOBbXKE612uZFeIlMGZ8MgLiap2x5mD5IOra0fN00"),
        ("Hello world!", "$6$rounds=10000$saltstringsaltst$OW1/O6BYHV6BcXZu8QVeXbDWra3Oeqh0sbHbbMCVNSnCM/UrjmM0Dp8vOuZeHBy/YTBmSK6H9qs/y3RnOaw5v."),
        ("Hello world!", "$6$$.SKR9BCFmNlzTpsFbxLHKPVAMUdqxN8.85WISsmC.fRIPfZ78cePl/wQJcKzjcsDe8rRtdaVxJHS/E1LzWy3./"),
        ("own phrase", "$y$j9T$abcdefghijklmnopqrstu.$L0YYRZsQ65SDT2LzX6DQlHOVYjz6dgdt7SsJHM2JV9D"),
        (&"x".repeat(200), "$y$j75$abcdefghijkl$8gk6EmjBkkz2PUKe4BeBB7ZBlc2SUR48jN2tKkQoso/"),
    ] {
        assert!(crypt_accepts(password, stored) && !crypt_accepts("other", stored));
    }
    for bad in [
        "",
        "x",
        "*0",
        "$6$rounds=10$x$",
        "$6$rounds=05000$x$",
        "$y$j9T$a$b",
        "$y$j9T$ab!c$x",
        "$y$jzz$$x",
        "$2b$05$x",
    ] {
        assert!(!crypt_accepts("Hello world!", bad), "{bad}");
    }
}

#[test]
fn a_password_longer_than_libcrypt_takes_is_refused() {
    let longest = "x".repeat(511);
    for stored in [
        "$6$rounds=1000$saltsalt$nC35Rjw1qm7lwdxVgg3IU9qZMEaqucKnRYCtC7UyfTbgqAQUZjWQxjc2xeWwMzOTjOEqyGG.T4MAGPm1ptmEK/",
        "$y$j75$abcdefghijkl$REQwwRA6SGe0c9mRxJ04oeF8efftkaTsRyVhyuq93TD",
    ] {
        assert!(crypt_accepts(&longest, stored), "{stored}");
    }
    // The sha512-crypt algorithm's own hash of 512 bytes, which libcrypt neither makes nor accepts.
    let over = "$6$rounds=1000$saltsalt$MsNDYUaAELwHnAHUP8TmEfNQQ8wN2fAx9doijoIjoGVzVzpSiJVQfGNCTbtfK5iBZc9MVcGSPvkWPCu0Rw0S4.";
    assert!(!crypt_accepts(&"x".repeat(512), over));
}

#[tokio::test]
async fn a_copied_session_works_on_no_other_device() {
    let pipe = Pipe::new("");
    let addresses = ["100.64.0.9".to_owned(), "fd7a::9".to_owned()];
    let text = random_text(&addresses);
    assert_eq!(text.len(), 43 + 2 * 13);
    let token = log_in(&pipe.app, "owner", OWN_PASSWORD, "a phone", &addresses, 60)
        .await
        .unwrap();
    let cookie = format!("__Host-mios_portal={token}");
    for (from, want) in [("100.64.0.9", 200), ("fd7a::9", 200), ("100.64.0.8", 401)] {
        let headers = [("Cookie", cookie.as_str()), ("X-Forwarded-For", from)];
        assert_eq!(pipe.status("/v1", &headers).await, want, "{from}");
    }
    // A program of an ordinary account here connects itself and claims the address. This test runs as root, so
    // only another account's socket could show the refusal; `for_this_device` is asked with what the kernel says.
    let (mut conn, ()) = axum::http::Request::new(()).into_parts();
    mark(&mut conn, |scope| scope.client = "100.64.0.9".into());
    assert!(for_this_device(&conn, &text).await);
    assert!(for_this_device(&conn, "no address").await);
    mark(&mut conn, |scope| scope.client = "100.64.0.7".into());
    assert!(!for_this_device(&conn, &text).await);
}

#[tokio::test]
async fn tailscale_names_the_device() {
    use std::os::unix::fs::PermissionsExt;
    let pipe = Pipe::new("");
    let program = pipe._folder.path().join("tailscale");
    let says = |text: &str| {
        std::fs::write(&program, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let node = |tags: &str| {
        format!(
            r#"echo '{{"Node": {{"ComputedName": "phone", "Hostinfo": {{"OS": "iOS"}}, {tags} "Addresses": ["100.64.0.9/32", "fd7a::9/128"]}}, "UserProfile": {{"LoginName": "anna@example.com"}}}}'"#
        )
    };
    let known = vec!["100.64.0.9".to_owned(), "fd7a::9".to_owned()];
    says(&node(""));
    let got = device(&pipe.app, "100.64.0.9").await;
    assert_eq!(got, ("phone (iOS), anna@example.com".into(), known.clone()));
    says(&node(r#""Tags": ["tag:mios"],"#));
    assert_eq!(
        device(&pipe.app, "100.64.0.9").await,
        ("phone (iOS)".into(), known)
    );
    assert_eq!(
        device(&pipe.app, "--socket=/tmp/x").await,
        ("--socket=/tmp/x".into(), vec![])
    );
    let wrong = node("").replace("/32", "/33"); // one bad address, and none counts
    says(&wrong);
    assert_eq!(
        device(&pipe.app, "100.64.0.9").await,
        ("100.64.0.9".into(), vec![])
    );
    let program = "A program on this machine (uid 1005)".to_owned();
    assert_eq!(device(&pipe.app, "uid 1005").await, (program, vec![]));
    for bad in ["echo no match", "exec /bin/sleep 20"] {
        says(bad);
        assert_eq!(
            device(&pipe.app, "100.64.0.9").await,
            ("100.64.0.9".into(), vec![]),
            "{bad}"
        );
    }
}

#[test]
fn a_wider_listener_still_tells_the_tailnet_apart() {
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
    ] {
        let scope = Scope {
            server: Some(server.parse().unwrap()),
            client: client.into(),
            ..Scope::default()
        };
        assert_eq!(gate.through_tailnet(&scope), want, "{server} {client}");
    }
    assert!(!gate.through_tailnet(&Scope::default()), "the unix socket");
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        "6.6.6.6, 100.64.0.9, 127.0.0.1".parse().unwrap(),
    );
    headers.insert("x-forwarded-proto", "https".parse().unwrap());
    let from = |peer: &str| {
        let mut scope = Scope {
            peer: Some(peer.parse().unwrap()),
            ..Scope::default()
        };
        forwarded(&headers, true, &mut scope);
        (scope.client, scope.scheme)
    };
    assert_eq!(from("127.0.0.1:5"), ("100.64.0.9".into(), "wss".into()));
    assert_eq!(
        from("192.168.1.9:5"),
        ("192.168.1.9".into(), "ws".into()),
        "only a proxy here is believed"
    );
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

#[tokio::test]
async fn a_wide_bind_refuses_every_other_machine() {
    let folder = tempfile::tempdir().unwrap();
    let socket = authn::tests::tailscaled(folder.path());
    let pipe = Pipe::new(&format!(
        "[security]\noffbox_accept = [\"caller_key\", \"whois\"]\ntailnet_allow_users = [\"owner@example.com\"]\ntailscaled_socket = {socket:?}"
    ));
    let asked = |server: &'static str,
                 peer: &'static str,
                 path: &'static str,
                 headers: Vec<(&'static str, &'static str)>| {
        let pipe = &pipe;
        async move {
            let headers = [vec![("Host", server)], headers].concat();
            parts(
                pipe.send(direct(server, peer), "GET", path, &headers, "")
                    .await,
            )
            .await
        }
    };
    let (lan, laptop) = ("192.168.1.2:8700", "192.168.1.50:40000");
    for path in ["/v1", "/login", "/portal/session", "/nothing"] {
        let (status, headers, _) =
            asked(lan, laptop, path, vec![("X-Forwarded-For", "127.0.0.1")]).await;
        assert_eq!(
            (status, &headers["www-authenticate"]),
            (401, &HeaderValue::from_static("Bearer")),
            "{path}"
        );
    }
    assert_eq!(
        asked(lan, laptop, "/terminal", WEBSOCKET.to_vec()).await.0,
        403
    );
    let token = log_in(&pipe.app, "owner", OWN_PASSWORD, "a laptop", &[], 60)
        .await
        .unwrap();
    let cookie: &'static str = format!("mios_portal={token}").leak();
    assert_eq!(
        asked(
            lan,
            laptop,
            "/v1",
            vec![("Cookie", cookie), ("Origin", "http://192.168.1.2:8700")]
        )
        .await
        .0,
        200
    );
    assert_eq!(
        asked(
            lan,
            laptop,
            "/v1",
            vec![("Cookie", cookie), ("Origin", "http://192.168.1.2:9999")]
        )
        .await
        .0,
        401
    );

    // The caller's own socket address is on the tailnet, so tailscaled is asked about it.
    let (tailnet, phone, other) = ("100.64.0.1:8700", "100.64.0.9:40000", "100.64.0.10:40000");
    let (status, _, body) = asked(tailnet, phone, "/v1", vec![]).await;
    let seen: Value = serde_json::from_str(&body).unwrap();
    let who = json!({"principal": "tailnet:owner@example.com", "via": "tailscale-whois"});
    assert_eq!(
        (status, &seen["principal"], &seen["user"]),
        (200, &who, &who["principal"])
    );
    assert_eq!(
        asked(
            tailnet,
            other,
            "/v1",
            vec![("Tailscale-User-Login", "owner@example.com")]
        )
        .await
        .0,
        401
    );
    assert_eq!(
        asked(
            tailnet,
            phone,
            "/v1",
            vec![("Origin", "https://evil.example")]
        )
        .await
        .0,
        401
    );
    let rebound = pipe
        .send(
            direct(tailnet, phone),
            "GET",
            "/v1",
            &[("Host", "rebound.example")],
            "",
        )
        .await;
    assert_eq!(rebound.status(), 401);
    // Behind a proxy that is not tailscaled the header names nobody.
    assert_eq!(
        pipe.status("/v1", &[("X-Forwarded-For", "100.64.0.9")])
            .await,
        401
    );

    // This machine goes on to the check of its own accounts.
    for (server, peer) in [
        ("127.0.0.1:8700", "127.0.0.1:41000"),
        ("[::1]:8700", "[::1]:41000"),
        ("100.64.0.1:8700", "100.64.0.1:41000"),
    ] {
        let (status, _, body) =
            asked(server, peer, "/v1", vec![("X-Forwarded-For", "127.0.0.1")]).await;
        assert!(
            status == 200 && body.contains(r#""tailnet":false"#),
            "{server} {body}"
        );
    }
}

#[tokio::test]
async fn a_website_gets_nothing_from_this_machine() {
    let pipe =
        Pipe::new("[security]\nallowlist_hosts = [\"localhost\", \"host.containers.internal\"]");
    let asked = |headers: Vec<(&'static str, &'static str)>| {
        let pipe = &pipe;
        async move {
            let sent = [
                vec![
                    ("X-Forwarded-For", "127.0.0.1"),
                    ("X-Forwarded-Proto", "http"),
                ],
                headers,
            ]
            .concat();
            let scope = direct("127.0.0.1:8700", "127.0.0.1:41000");
            pipe.send(scope, "GET", "/v1", &sent, "")
                .await
                .status()
                .as_u16()
        }
    };
    let here = ("Host", "localhost:8700");
    for headers in [
        vec![here, ("Origin", "https://evil.example")],
        vec![here, ("Origin", "null")],
        vec![here, ("Origin", "http://localhost:3000")],
        vec![("Host", "evil.example:8700")],
        vec![
            ("Host", "evil.example:8700"),
            ("Origin", "http://evil.example:8700"),
        ],
        vec![
            here,
            ("Sec-Fetch-Site", "cross-site"),
            ("Sec-Fetch-Mode", "no-cors"),
        ],
    ] {
        assert_eq!(asked(headers.clone()).await, 403, "{headers:?}");
    }
    for headers in [
        vec![here],
        vec![here, ("Origin", "http://localhost:8700")],
        vec![("Host", "127.0.0.1:8700")],
        vec![("Host", "host.containers.internal:8700")],
        vec![here, ("Origin", "moz-extension://5f9c")],
        vec![
            here,
            ("Sec-Fetch-Site", "cross-site"),
            ("Sec-Fetch-Mode", "navigate"),
        ],
    ] {
        assert_eq!(asked(headers.clone()).await, 200, "{headers:?}");
    }
}

#[tokio::test]
async fn an_admitted_account_keeps_its_own_mcp_sessions() {
    // This test's own socket: the kernel names the account that runs it.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
    let scope = direct(
        &listener.local_addr().unwrap().to_string(),
        &client.local_addr().unwrap().to_string(),
    );
    // SAFETY: geteuid has no failure mode.
    let me = unsafe { libc::geteuid() };
    assert_eq!(caller_of(&scope).map(|(uid, _)| uid), Some(me));
    let unix = Scope {
        peercred: Some((7, 1007, 1007)),
        ..Scope::default()
    };
    assert_eq!(caller_of(&unix), Some((1007, 0)));
    let inner = Router::new().route(
        "/mcp",
        any(|request: Request| async move {
            let seen = request.headers().get("mcp-session-id").cloned();
            let caller = request.extensions().get::<Scope>().unwrap().caller;
            let mut response = respond(200, &[], format!("{caller:?}"));
            let id = seen.unwrap_or(HeaderValue::from_static("s1"));
            response.headers_mut().insert("mcp-session-id", id);
            let without = crate::ctx::get::<Without>().map_or("nothing".into(), |w| w.0);
            response
                .headers_mut()
                .insert("seen-without", without.parse().unwrap());
            response
        }),
    );
    let guarded = local_callers(inner);
    // A request the tailnet gate let in is not asked again, but its limits hold: another MiOS machine sends them along.
    for (limits, want) in [
        (&[][..], "nothing"),
        (&["desktop"], "desktop"),
        (&["desktop", ""], "desktop,"),
    ] {
        let mut request = axum::http::Request::get("/mcp").extension(Scope {
            tailnet: true,
            ..scope.clone()
        });
        for limit in limits {
            request = request.header("mios-without", *limit);
        }
        let request = request.body(Body::empty()).unwrap();
        let (status, headers, body) = parts(guarded.clone().oneshot(request).await.unwrap()).await;
        let got = (status, &*body, headers["seen-without"].to_str().unwrap());
        assert_eq!(got, (200, "None", want), "{limits:?}");
    }
    let ask = |session: Option<String>| {
        let mut request = axum::http::Request::get("/mcp").extension(scope.clone());
        if session.is_none() {
            // Each counts, and an empty one takes nothing back.
            request = request.header("mios-without", "x");
            request = request.header("mios-without", "desktop");
            request = request.header("mios-without", "");
        }
        if let Some(session) = session {
            request = request.header("mcp-session-id", session);
        }
        let request = request.body(Body::empty()).unwrap();
        let guarded = guarded.clone();
        async move { parts(guarded.oneshot(request).await.unwrap()).await }
    };
    let (status, headers, body) = ask(None).await;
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
    let again = ask(Some(sealed.clone())).await;
    assert_eq!((again.0, latin1(&again.1["mcp-session-id"])), (200, sealed));
    assert_eq!(again.1["seen-without"], "nothing");
    assert_eq!(ask(Some("s1".into())).await.0, 404);
    // A websocket is let in from the network but not from the unix socket, unless a person's own Portal vouches for it.
    for (is_unix_socket, tailnet, status) in
        [(false, false, 200), (true, false, 403), (true, true, 200)]
    {
        let request = axum::http::Request::get("/mcp")
            .header("connection", "Upgrade")
            .header("upgrade", "websocket")
            .header("mios-without", "desktop")
            .extension(Scope {
                is_unix_socket,
                tailnet,
                ..scope.clone()
            })
            .body(Body::empty())
            .unwrap();
        let answer = guarded.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), status, "{is_unix_socket} {tailnet}");
        // Those signed in from another machine are held to it too.
        let seen = answer.headers().get("seen-without");
        let want = (status == 200).then_some("desktop");
        assert_eq!(
            seen.map(latin1).as_deref(),
            want,
            "{is_unix_socket} {tailnet}"
        );
    }
}

/// `_url(text)` as (scheme, netloc, path, query, fragment) and its hostname, from the Python.
#[test]
fn addresses_are_read_as_the_python_reads_them() {
    for (text, want, hostname) in [
        (
            "http://[::1]:80/a?b#c",
            ["http", "[::1]:80", "/a", "b", "c"],
            Some("::1"),
        ),
        ("HTTP://User@Host:0/", ["", "", "", "", ""], None),
        ("//EXAMPLE.com:99999", ["", "", "", "", ""], None),
        ("//[::1", ["", "", "", "", ""], None),
        (
            "//[fe80::1%25Eth0]:5",
            ["", "[fe80::1%25Eth0]:5", "", "", ""],
            Some("fe80::1%25Eth0"),
        ),
        ("//a:x", ["", "", "", "", ""], None),
        ("//a:", ["", "a:", "", "", ""], Some("a")),
        ("//[v1.x]", ["", "[v1.x]", "", "", ""], Some("v1.x")),
        ("//[1.2.3.4]", ["", "", "", "", ""], None),
        ("null", ["", "", "null", "", ""], None),
        ("//a]b", ["", "", "", "", ""], None),
        (" https://A", ["https", "A", "", "", ""], Some("a")),
        ("ht\ntp://b", ["http", "b", "", "", ""], Some("b")),
        ("1a://b", ["", "", "1a://b", "", ""], None),
        ("//a:\u{663}", ["", "", "", "", ""], None),
    ] {
        let url = Url::of(text);
        let got = [
            &url.scheme,
            &url.netloc,
            &url.path,
            &url.query,
            &url.fragment,
        ];
        assert_eq!(got.map(String::as_str), want, "{text:?}");
        assert_eq!(url_hostname(text).as_deref(), hostname, "{text:?}");
    }
    for bad in [
        "http://app.example.com/cb",
        "https://app.example.com/cb#x",
        "javascript:alert(1)",
        "https://",
        "https://app.example.com@evil.example/cb",
        "http://user@127.0.0.1:5999/cb",
        "http://127.0.0.1:99999/cb",
        "https://app.example.com:0/cb",
        "https://app.example.com:x/cb",
        "https://app.example.com/\n",
    ] {
        assert!(!redirect_ok(bad), "{bad}");
    }
    let registered = "http://127.0.0.1:5999/callback";
    assert!(same_redirect("http://127.0.0.1:6001/callback", registered));
    for other in [
        "http://127.0.0.1:5999/else",
        "http://localhost:5999/callback",
    ] {
        assert!(!same_redirect(other, registered), "{other}");
    }
    assert!(!same_redirect(
        "https://a.example:8443/c",
        "https://a.example/c"
    ));
}

#[test]
fn cookies_and_pages_have_the_bytes_of_the_python() {
    let next = "/portal/authorize?a=1&b=x,y\"z;\\";
    let quoted = r#""/portal/authorize?a=1&b=x\054y\"z\073\\""#;
    assert_eq!(quote_cookie(next), quoted);
    assert_eq!(unquote_cookie(quoted), next);
    assert_eq!(unquote_cookie(r#""a\\\""#), r"a\\");
    let (mut conn, ()) = axum::http::Request::builder()
        .header(
            "cookie",
            r#"mios_next="/portal/authorize?a=1&b=x\054y"; other=1"#,
        )
        .body(())
        .unwrap()
        .into_parts();
    mark(&mut conn, |scope| scope.scheme = "https".into());
    let response = welcome(&conn, "tok.en~a", 60);
    assert_eq!(response.status(), 303);
    assert_eq!(
        response.headers()["location"],
        "/portal/authorize?a=1&b=x,y"
    );
    assert_eq!(
        response.headers()["set-cookie"],
        "__Host-mios_portal=tok.en~a; HttpOnly; Max-Age=60; Path=/; SameSite=lax; Secure"
    );
    assert_eq!(
        redirect("https://a.b/c?x=é \"<>|^`{}\\~&s=%20").headers()["location"],
        "https://a.b/c?x=%C3%A9%20%22%3C%3E%7C%5E%60%7B%7D%5C~&s=%20"
    );
    assert_eq!(
        axum::body::HttpBody::size_hint(page("X", 400).body()).exact(),
        Some(392)
    );
}

struct Program<'a> {
    pipe: &'a Pipe,
    session: String,
    client: String,
}

const VERIFIER: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const BACK: &str = "http://127.0.0.1:5999/callback";

fn replace<'a>(fields: &mut Vec<(&'a str, &'a str)>, changes: &[(&'a str, &'a str)]) {
    fields.retain(|(name, _)| changes.iter().all(|(changed, _)| changed != name));
    fields.extend_from_slice(changes);
}

impl Program<'_> {
    fn page(&self, changes: &[(&str, &str)]) -> String {
        let proof = URL_SAFE_NO_PAD.encode(Sha256::digest(VERIFIER));
        let resource = format!("https://{AI}/mcp");
        let mut ask = vec![
            ("response_type", "code"),
            ("client_id", &self.client),
            ("redirect_uri", BACK),
            ("state", "s1"),
            ("resource", &resource),
            ("code_challenge_method", "S256"),
            ("code_challenge", &proof),
        ];
        replace(&mut ask, changes);
        let ask: Vec<_> = ask
            .iter()
            .map(|(name, value)| format!("{name}={}", quote(value, "")))
            .collect();
        format!("/portal/authorize?{}", ask.join("&"))
    }

    /// The status of an allowed request, and the code it gave.
    async fn allow(&self, changes: &[(&str, &str)]) -> (u16, String) {
        let cookie = [("Cookie", self.session.as_str())];
        let (status, headers, _) = self
            .pipe
            .ask("POST", &self.page(changes), &cookie, "")
            .await;
        let to = headers.get("location").map(latin1).unwrap_or_default();
        let code = to
            .split_once("code=")
            .map_or("", |(_, rest)| rest.split('&').next().unwrap());
        (status, code.to_owned())
    }

    async fn exchange(&self, code: &str, changes: &[(&str, &str)]) -> (u16, String) {
        let resource = format!("https://{AI}/mcp");
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", &self.client),
            ("redirect_uri", BACK),
            ("resource", &resource),
            ("code_verifier", VERIFIER),
        ];
        replace(&mut form, changes);
        let form: Vec<_> = form
            .iter()
            .map(|(name, value)| format!("{name}={}", quote(value, "")))
            .collect();
        let (status, _, body) = self
            .pipe
            .ask("POST", "/portal/token", &[], &form.join("&"))
            .await;
        let body: Value = serde_json::from_str(&body).unwrap();
        (
            status,
            body["access_token"].as_str().unwrap_or_default().to_owned(),
        )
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
        let asked = Request::get("/.well-known/oauth-authorization-server");
        let asked = asked.body(Body::empty()).unwrap();
        let answer = router.clone().oneshot(asked).await.unwrap();
        assert_eq!(
            answer.status(),
            status,
            "{}",
            String::from_utf8_lossy(&text)
        );
    }
}

#[tokio::test]
async fn a_program_gets_a_token_for_one_service() {
    let pipe = Pipe::new("");
    let session = pipe.sign_in("owner", "own pässword").await;
    let register = |uri: &str| json!({ "redirect_uris": [uri] }).to_string();
    let (status, _, body) = pipe
        .ask("POST", "/portal/register", &[], &register(BACK))
        .await;
    let made: Value = serde_json::from_str(&body).unwrap();
    assert_eq!((status, &made["redirect_uris"]), (201, &json!([BACK])));
    let marked = format!("\u{feff}{}", register(BACK));
    let odd = register(BACK).replace('{', "{\"client_name\": [NaN, \"\\ud800\"], ");
    for taken in [marked, odd] {
        let got = pipe.ask("POST", "/portal/register", &[], &taken).await;
        assert_eq!(got.0, 201, "{taken}");
    }
    for bad in [
        &register("http://app.example.com/cb"),
        "{",
        "[]",
        r#"{"redirect_uris": []}"#,
    ] {
        assert_eq!(
            pipe.ask("POST", "/portal/register", &[], bad).await.0,
            400,
            "{bad}"
        );
    }
    let client = made["client_id"].as_str().unwrap().to_owned();
    let program = Program {
        pipe: &pipe,
        session: session.clone(),
        client,
    };

    let (status, headers, _) = pipe.ask("GET", &program.page(&[]), &[], "").await;
    assert_eq!(
        (status, &headers["location"]),
        (303, &HeaderValue::from_static("/login"))
    );
    let next = latin1(headers.get_all("set-cookie").iter().next_back().unwrap());
    assert!(
        next.starts_with("mios_next=\"/portal/authorize?") && next.contains("; Path=/portal; "),
        "{next}"
    );
    let form = "username=owner&password=own+p%C3%A4ssword";
    let back = [("Cookie", next.split(';').next().unwrap())];
    let (_, headers, _) = pipe.ask("POST", "/portal/login", &back, form).await;
    assert_eq!(latin1(&headers["location"]), program.page(&[]));
    let cookie = [("Cookie", session.as_str())];
    let (status, _, text) = pipe.ask("GET", &program.page(&[]), &cookie, "").await;
    let want =
        format!("<p>A program on this device asks to use <b>{AI}/mcp</b> as <b>owner</b>.</p>");
    assert!(status == 200 && text.contains(&want), "{text}");
    for changes in [
        [("client_id", "")],
        [("client_id", "00000000000000000000000000000000")],
        [("client_id", "\0")],
        [("redirect_uri", "http://127.0.0.1:5999/else")],
        [("code_challenge", "x")],
        [("code_challenge_method", "plain")],
        [("resource", "https://ai.tail0000.ts.net/v1")],
        [("resource", "")],
    ] {
        assert_eq!(program.allow(&changes).await.0, 400, "{changes:?}");
    }

    let (status, code) = program.allow(&[]).await;
    assert_eq!((status, code.len()), (303, 43));
    let (status, token) = program.exchange(&code, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(
        program.exchange(&code, &[]).await.0,
        400,
        "a code works once"
    );
    for changes in [
        [("client_id", "other")],
        [("resource", "")],
        [("redirect_uri", "https://app.example.com/c")],
        [("code_verifier", "x")],
        [("grant_type", "password")],
    ] {
        let code = program.allow(&[]).await.1;
        assert_eq!(
            program.exchange(&code, &changes).await.0,
            400,
            "{changes:?}"
        );
        assert_eq!(
            program.exchange(&code, &[]).await.0,
            400,
            "the refusal spends the code"
        );
    }

    // The services of this machine ask who that is.
    let asked = |path: &str, token: &str| {
        let request = axum::http::Request::get(path)
            .header("authorization", format!("Bearer {token}"))
            .header(
                "cookie",
                if token.is_empty() {
                    session.trim_start_matches("__Host-")
                } else {
                    ""
                },
            )
            .header("host", "127.0.0.1:8700")
            .extension(direct("127.0.0.1:8700", "127.0.0.1:41000"));
        let request = request.body(Body::empty()).unwrap();
        let router = pipe.router.clone();
        async move { parts(router.oneshot(request).await.unwrap()).await }
    };
    let (status, _, body) = asked("/portal/session", "").await;
    assert_eq!(
        (status, body.as_str()),
        (200, r#"{"signed_in":true,"user":"owner","admin":true}"#)
    );
    let service = format!("/portal/session?host={AI}");
    for (path, want) in [
        (format!("{service}/mcp"), 200),
        (format!("{service}/mcp/computer"), 401),
        (service, 401),
        ("/portal/session".into(), 401),
    ] {
        assert_eq!(asked(&path, &token).await.0, want, "{path}");
    }
    assert_eq!(
        pipe.status("/v1", &[("Authorization", &format!("Bearer {token}"))])
            .await,
        401
    );
    for (path, want) in [
        ("/portal/administrator?uid=1000", (200, r#"{"admin":true}"#)),
        (
            "/portal/administrator?uid=1_000.0",
            (200, r#"{"admin":true}"#),
        ),
        (
            "/portal/administrator?uid=99999999999999999999",
            (200, r#"{"admin":false}"#),
        ),
        (
            "/portal/administrator?uid=1006",
            (200, r#"{"admin":false}"#),
        ),
        (
            "/portal/administrator",
            (
                422,
                r#"{"detail":[{"type":"missing","loc":["query","uid"],"msg":"Field required","input":null}]}"#,
            ),
        ),
        (
            "/portal/administrator?uid=x",
            (
                422,
                r#"{"detail":[{"type":"int_parsing","loc":["query","uid"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"x"}]}"#,
            ),
        ),
    ] {
        let (status, _, body) = asked(path, "").await;
        assert_eq!((status, body.as_str()), want, "{path}");
    }
    pipe.down(true);
    assert_eq!(asked("/portal/administrator?uid=1000", "").await.0, 503);
    assert_eq!(asked("/portal/session", "").await.0, 503);
    assert_eq!(program.exchange("x", &[]).await.0, 503);
}

#[tokio::test]
async fn a_row_without_the_signature_signs_nobody_in() {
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
    let owner =
        json!({"name": "owner", "uid": 1000, "enabled": true, "password_hash": OWN_PASSWORD});
    *app.part::<Store>().tables.lock().unwrap() = Some(Tables {
        accounts: vec![owner],
        sessions: vec![row("text.signature"), row(&signed)],
        ..Tables::default()
    });
    assert_eq!(session(&app, "text.signature", host).await, Some(json!({})));
    assert_eq!(session(&app, &signed, "other").await, Some(json!({})));
    assert_eq!(
        session(&app, &signed, host).await.unwrap()["username"],
        "owner"
    );
}

#[tokio::test]
async fn the_credential_layers_refuse_strangers() {
    let app = App::for_test(
        "[security]\napi_require_auth = true",
        &[
            ("MIOS_AGENT_PIPE_BACKEND_KEY", "k1"),
            ("MIOS_CALLER_KEYS_PATH", "/nonexistent"),
        ],
    );
    let seen = any(|request: Request| async move {
        let scope = request
            .extensions()
            .get::<Scope>()
            .cloned()
            .unwrap_or_default();
        scope.principal.unwrap_or_default().to_string()
    });
    let router = Router::new()
        .fallback(seen)
        .layer(from_fn_with_state(app.clone(), inbound_auth_mw))
        .layer(from_fn_with_state(app, peercred_auth_mw));
    let ask = |path: &str, key: &str, scope: Scope| {
        let request = axum::http::Request::get(path)
            .header("authorization", key)
            .extension(scope)
            .body(Body::empty())
            .unwrap();
        let router = router.clone();
        async move {
            let (status, _, body) = parts(router.oneshot(request).await.unwrap()).await;
            (status, body)
        }
    };
    let tcp = Scope::default;
    let unix = |uid| Scope {
        is_unix_socket: true,
        peercred: uid,
        ..Scope::default()
    };
    let refused = r#"{"error":{"message":"unauthorized: a valid credential is required","type":"invalid_request_error","code":"unauthorized"}}"#;
    for (path, key) in [
        ("/v1/chat/completions", ""),
        ("/a2a", "Bearer k2"),
        ("/v1%2Fx", ""),
    ] {
        assert_eq!(ask(path, key, tcp()).await, (401, refused.into()), "{path}");
    }
    let operator = r#"{"principal":"operator","scope":"full","via":"shared-key"}"#;
    assert_eq!(
        ask("/v1/x", "Bearer k1", tcp()).await,
        (200, operator.into())
    );
    for open in ["/v1/models", "/health", "/portal"] {
        assert_eq!(ask(open, "", tcp()).await, (200, "null".into()), "{open}");
    }
    assert_eq!(
        ask("/v1/x", "", unix(Some((5, 815, 815)))).await,
        (200, "\"peercred:uid=815\"".into())
    );
    for (peer, named) in [(Some((5, 1007, 1007)), "1007"), (None, "unknown")] {
        let refused = format!(
            r#"{{"error":{{"message":"unauthorized caller: uid {named} not permitted on unix domain socket","type":"peercred_auth_error","code":401}}}}"#
        );
        assert_eq!(ask("/health", "", unix(peer)).await, (401, refused));
    }
}
