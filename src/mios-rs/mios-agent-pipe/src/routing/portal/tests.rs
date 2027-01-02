// AI-hint: Tests of the Portal's sign-in, tokens, service list, container status and route refusals.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal.rs
use super::*;
use axum::http::HeaderMap;
use futures_util::StreamExt;
use sha2::Digest;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error as WsError, Message as WsMessage},
};
use tower::ServiceExt;

const ENV: [(&str, &str); 3] = [
    ("MIOS_PORTAL_SECRET", "kkkkkkkk"),
    ("MIOS_PORTAL_PASSWORD", "fixture-café-猫-🔑"),
    ("MIOS_PORTAL_USER", "op"),
];

fn app(more: &[(&str, &str)]) -> Arc<App> {
    let app = App::for_test("", &[&ENV[..], more].concat());
    app.preset(PortalServices(vec![
        json!({"name": "Forge", "port": 9302, "kind": "", "local": "http://127.0.0.1:9/"}),
        json!({"name": "Bash", "port": 9305, "kind": "terminal", "local": "http://127.0.0.1:9/"}),
    ]));
    app
}

struct Got {
    status: u16,
    /// Where it leads to; "" for nowhere.
    to: String,
    headers: HeaderMap,
    text: String,
}

impl Got {
    fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("{e}: {}", self.text))
    }

    fn cookie(&self) -> &str {
        self.headers[SET_COOKIE].to_str().unwrap()
    }
}

/// Send a request of this machine; `headers` may name the method as ":method".
async fn ask(app: &Arc<App>, path: &str, headers: &[(&str, &str)], body: impl Into<Body>) -> Got {
    let mut request = Request::builder()
        .uri(path)
        .extension(auth::Scope::default());
    for (name, value) in headers {
        request = match *name {
            ":method" => request.method(*value),
            name => request.header(name, *value),
        };
    }
    let service = router().with_state(app.clone());
    let answer = service.oneshot(request.body(body.into()).unwrap()).await;
    let (parts, body) = answer.unwrap().into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let to = parts.headers.get(LOCATION);
    Got {
        status: parts.status.as_u16(),
        to: to.map_or("", |to| to.to_str().unwrap()).to_owned(),
        headers: parts.headers,
        text: String::from_utf8(body.to_vec()).unwrap(),
    }
}

/// `routes` on a loopback port.
async fn serve(routes: Router) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await });
    address
}

/// A websocket to the Portal with one more header.
async fn open(
    app: &Arc<App>,
    path: &str,
    (name, value): (&'static str, &str),
) -> Result<(WsMessage, String), u16> {
    let routes = router().with_state(app.clone());
    let at = serve(routes.layer(axum::Extension(auth::Scope::default()))).await;
    let mut request = format!("ws://{at}{path}").into_client_request().unwrap();
    let headers = request.headers_mut();
    headers.insert(name, HeaderValue::from_str(value).unwrap());
    match connect_async(request).await {
        Ok((mut socket, answer)) => {
            let protocol = answer.headers()[SEC_WEBSOCKET_PROTOCOL].to_str().unwrap();
            let first = socket.next().await.unwrap().unwrap();
            Ok((first, protocol.to_owned()))
        }
        Err(WsError::Http(refused)) => Err(refused.status().as_u16()),
        Err(other) => panic!("{path}: {other}"),
    }
}

#[test]
fn tokens_settings_and_this_machine_are_read_as_in_python() {
    // Tokens and keys are those that the Python makes.
    assert_eq!(
        token(b"kkkkkkkk", "ann|é", 1_700_604_800),
        "YW5ufMOpfDE3MDA2MDQ4MDA.0db2173f588706534051d493b255fc29"
    );
    let key = pbkdf2(b"pw", b"mios-portal-session|v2", 1000);
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    assert_eq!(
        hex,
        "fa95a5d941541fe504f230a27f03e1da87dc7672290d14d74b260961919e38e6"
    );

    let app = app(&[]);
    let made = |ttl| portal_make_token(&app, "alice", ttl);
    let good = made(None);
    // The Portal's key also signs texts with a "|"; one that reads like a session is still none.
    let other = "alice|99999999999";
    let other = format!("{other}.{}", token_signature(b"kkkkkkkk", other));
    for (row, token, valid) in [
        ("fresh", Some(good.clone()), true),
        ("endless", Some(made(Some(i64::MAX))), true),
        ("ended", Some(made(Some(-1))), false),
        ("another signed text", Some(other), false),
        ("tampered", Some(format!("{good}x")), false),
        ("garbage", Some("not-a-token".into()), false),
        ("a dot", Some(".".into()), false),
        ("empty", Some(String::new()), false),
        ("none", None, false),
    ] {
        assert_eq!(
            portal_token_ok(&app, token.as_deref()),
            valid,
            "{row} token"
        );
    }
    assert!(cteq("fixture-café", "fixture-café") && !cteq("a", "ab"));

    // A request is signed in by cookie, bearer or gate.
    let parts = |headers: &[(&str, &str)], scope: Option<auth::Scope>| {
        let mut request = Request::builder().uri("/");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let (mut parts, ()) = request.body(()).unwrap().into_parts();
        scope.map(|scope| parts.extensions.insert(scope));
        parts
    };
    let here = || Some(auth::Scope::default());
    let gate = || {
        let (signed_in, tailnet) = (true, true);
        Some(auth::Scope {
            signed_in,
            tailnet,
            ..Default::default()
        })
    };
    // The switch opens only this machine. As in Python, [portal].require_login does not switch it off.
    let open = App::for_test("", &[("MIOS_PORTAL_REQUIRE_LOGIN", " Off ")]);
    let asked = App::for_test("[portal]\nrequire_login = false\n", &[]);
    let token = portal_make_token(&app, "op", None);
    let own = format!("mios_portal={token}");
    let after = format!("a=1; {own}");
    let bearer = format!("bEARER  {token}");
    let unclosed = format!("a=1; mios_portal=\"{token}");
    let quoted = format!("mios_portal=\"{}\"", token.replace('.', "\\056"));
    let half = format!("a=\"x; {own}\"");
    let cookies = |values: &[&str]| {
        parts(
            &values.iter().map(|v| ("cookie", *v)).collect::<Vec<_>>(),
            here(),
        )
    };
    let authorization = |value: &str| parts(&[("authorization", value)], here());
    #[rustfmt::skip]
    let requests = [
        ("cookie", &app, cookies(&[&after]), true),
        ("no cookie", &app, cookies(&[]), false),
        ("a proxy passes the cookies on in several headers", &app, cookies(&["a=1; mios_portal=old", &after]), true),
        ("its own header, last", &app, cookies(&["a=b", &own]), true),
        ("its own header, first", &app, cookies(&[&own, "a=b"]), true),
        ("the last cookie of the name counts", &app, cookies(&[&own, "mios_portal=x"]), false),
        ("the last one is quoted", &app, cookies(&["mios_portal=x", &quoted]), true),
        ("a quote hides the cookie", &app, cookies(&["a=b", &half]), false),
        ("a quote that does not end", &app, cookies(&[&unclosed]), false),
        ("bearer", &app, authorization(&bearer), true),
        ("bearer without a token", &app, authorization("bearer"), false),
        ("the gate signed it in", &app, parts(&[], gate()), true),
        ("switched off, this machine", &open, parts(&[], here()), true),
        ("switched off, an unmarked request", &open, parts(&[], None), false),
        ("the setting that Python ignores", &asked, parts(&[], here()), false),
    ];
    for (row, app, request, signed_in) in requests {
        assert_eq!(portal_authed(app, &request), signed_in, "{row}");
    }
    assert!(
        websocket_authed(&app, &cookies(&[&after])),
        "a websocket has the cookie"
    );
    assert!(
        !websocket_authed(&app, &authorization(&bearer)),
        "a websocket takes no bearer"
    );

    let env = [("BLANK", " "), ("BAD", "a"), ("SET", " 9 ")];
    let ports = App::for_test("[ports]\nttyd_bash = 7\nttyd_powershell = 'x'\n", &env);
    for (env, key, want) in [
        ("BLANK", "ttyd_bash", 7),
        ("BAD", "ttyd_bash", 7),
        ("SET", "ttyd_bash", 9),
        ("BAD", "ttyd_powershell", 0),
    ] {
        assert_eq!(portal_port(&ports, env, key), want, "port {env} {key}");
    }

    // Pages are found by their label, once for each port.
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    let label = "Label=io.podman_desktop.openInBrowser=";
    let own = "Label=org.image.title=MiOS o'neil-web2go\nContainerName=box\n";
    std::fs::create_dir_all(at("one")).unwrap();
    std::fs::create_dir_all(at("two")).unwrap();
    for (file, text) in [
        (
            "one/mios-zz-one",
            format!("{label}https://localhost:91/a?b c\n"),
        ),
        (
            "one/mios-api",
            format!("{label}http://localhost:92/v1/models\n"),
        ),
        ("one/mios-none", "ContainerName=none\n".into()),
        ("two/again", format!("{label}http://localhost:91/\n")),
        ("two/own", format!("{own}{label}http://h:93\n")),
        ("two/zero", format!("{label}http://h:097/\n")),
    ] {
        std::fs::write(at(&format!("{file}.container")), text).unwrap();
    }
    let folders = [at("one"), at("two")];
    let found = |ports: Value| discover(&[Path::new(&folders[0]), Path::new(&folders[1])], &ports);
    let row = |name: &str, port: i64, path: &str, container: &str, kind: &str, local: &str| json!({"name": name, "port": port, "path": path, "container_name": container, "kind": kind, "local": local});
    let bash = row(
        "Terminal · Bash",
        95,
        "/",
        "",
        "terminal",
        "http://127.0.0.1:95/",
    );
    let cockpit = row("Cockpit", 94, "/", "", "", "http://127.0.0.1:94/");
    let hermes = row("Hermes Dashboard", 96, "/", "", "", "http://127.0.0.1:96/");
    let box_ = row(
        "Mios O'Neil Web2Go",
        93,
        "/",
        "box",
        "",
        "http://127.0.0.1:93/",
    );
    let one = row(
        "Zz One",
        91,
        "/a?b",
        "mios-zz-one",
        "",
        "https://127.0.0.1:91/a?b",
    );
    // A port keeps the spelling of its label.
    let zero = row("Zero", 97, "/", "zero", "", "http://127.0.0.1:097/");
    let mut ports =
        json!({"cockpit": 94, "code_server": 93, "ttyd_bash": "95", "hermes_dashboard": 0});
    let all = [bash, cockpit, box_, zero, one];
    assert_eq!(found(ports.clone()), all, "pages");
    ports["hermes_dashboard"] = json!(96);
    let [bash, cockpit, box_, zero, one] = all;
    assert_eq!(
        found(ports),
        [bash, cockpit, hermes, box_, zero, one],
        "pages with the agent's dashboard"
    );

    // The login is the applied credential and never a leaked one.
    for (file, text) in [
        ("mios.portal.password", "applied"),
        ("mios.portal.user", "fixop"),
        ("install.env", "# x\n MIOS_PORTAL_PASSWORD = \"pw\"\n"),
    ] {
        std::fs::write(at(file), text).unwrap();
    }
    let paths = format!("[paths]\ninstall_env = \"{}\"\n", at("install.env"));
    let folder = dir.path().to_str().unwrap();
    let pass = [("MIOS_PORTAL_PASSWORD", "pw"), ("MIOS_PORTAL_USER", "op")];
    let imported = [&pass[..], &[("CREDENTIALS_DIRECTORY", folder)]].concat();
    let written = "[portal]\npassword = 'x'\nuser = 'y'\n";
    for (row, toml, env, password, user) in [
        ("applied", paths.as_str(), &imported[..], "applied", "fixop"),
        ("from the environment", "", &pass, "pw", "op"),
        ("leaked by install.env", &paths, &pass, "", ""),
        ("written in the settings", written, &[], "", ""),
        ("none", "", &[], "", ""),
    ] {
        let app = App::for_test(toml, env);
        let login = portal_login(&app, &config::merged(&app));
        assert_eq!(login, (password.to_owned(), user.to_owned()), "{row}");
    }
    // Whom a password alone asks the shared login database for.
    let bare = App::for_test("", &[]);
    let owned = App::for_test("[identity]\nusername = \"captain\"\n", &[]);
    for (app, owner) in [(&app, "op"), (&owned, "captain"), (&bare, "")] {
        assert_eq!(app.part::<Portal>().owner(), owner, "owner {owner}");
    }

    // The machine's key is private and made once.
    let path = dir.path().join("portal-key");
    let key = machine_key(&path).unwrap();
    assert_eq!((key.len(), machine_key(&path).unwrap()), (32, key.clone()));
    let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(&path).unwrap());
    assert_eq!(mode & 0o777, 0o600);
    std::fs::write(&path, "cut short").unwrap();
    let again = machine_key(&path).unwrap();
    assert!(again.len() == 32 && again != key);
    assert_eq!(std::fs::read(&path).unwrap(), again);
    // Without a secret and without a password every start has its own key.
    let short = App::for_test("[portal]\nsession_ttl = 60\n", &[]);
    assert_eq!(short.part::<Portal>().session_ttl, 60);
    assert_ne!(short.part::<Portal>().secret, bare.part::<Portal>().secret);

    // An unusable setting stops the server.
    let check = |toml: &str, env: &[(&str, &str)]| {
        App::for_test(toml, env).part::<Portal>().check().is_ok()
    };
    let vendor = ("MIOS_VENDOR_TOML", "/nonexistent");
    let pass = [&pass[..], &[vendor]].concat();
    for bad in ["true", "600000.0", "599999", "'many'", "0", "-1"] {
        let toml = format!("[portal]\nsession_kdf_iterations = {bad}\n");
        assert!(!check(&toml, &pass), "{bad}");
        assert!(
            check(&toml, &[vendor]),
            "{bad}: nothing is stretched without a password"
        );
    }
    assert!(!check("", &[("MIOS_PORTAL_SESSION_TTL", "a week")]));
    for (rounds, want) in [
        (None, 610_000),
        (Some("620000"), 620_000),
        (Some(""), 610_000),
    ] {
        let env = rounds.map(|rounds| ("MIOS_PORTAL_SESSION_KDF_ITERATIONS", rounds));
        let env: Vec<_> = env.into_iter().collect();
        let app = App::for_test("[portal]\nsession_kdf_iterations = 610000\n", &env);
        let got = kdf_iterations(&app, &config::merged(&app));
        assert_eq!(got, Some(want), "the rounds, {rounds:?} in the environment");
    }

    // Every worker and every start takes the tokens of the others, until the password or the secret changes.
    let worker = |toml: &str, password: &str, secret: &str| {
        let env = [
            vendor,
            ("MIOS_PORTAL_USER", "op"),
            ("MIOS_PORTAL_PASSWORD", password),
            ("MIOS_PORTAL_SECRET", secret),
        ];
        App::for_test(toml, &env)
    };
    let (first, second) = (worker("", "pw", ""), worker("", "pw", ""));
    let given = portal_make_token(&first, "mios", None);
    let (text, last) = given.split_at(given.len() - 1);
    let last_changed = format!("{text}{}", if last == "0" { "1" } else { "0" });
    let legacy = super::token(&Sha256::digest("mios-portal-session|pw"), "mios", 1 << 40);
    let kept = worker("[portal]\nsecret = 'kept'\n", "pw", "");
    let by_secret = portal_make_token(&kept, "mios", None);
    let other_password = worker("[portal]\nsecret = 'kept'\n", "new", "");
    let environment = worker("[portal]\nsecret = 'ignored'\n", "pw", "kept");
    let other_secret = worker("[portal]\nsecret = 'kept'\n", "pw", "other");
    for (row, app, token, valid) in [
        ("another worker", &second, &given, true),
        ("another password", &worker("", "new", ""), &given, false),
        ("signed with the legacy key", &second, &legacy, false),
        (
            "only its last character changed",
            &second,
            &last_changed,
            false,
        ),
        (
            "a secret, after a new password",
            &other_password,
            &by_secret,
            true,
        ),
        (
            "the secret of the environment",
            &environment,
            &by_secret,
            true,
        ),
        ("which wins", &other_secret, &by_secret, false),
    ] {
        assert_eq!(portal_token_ok(app, Some(token)), valid, "{row}");
    }

    // A published password is known from the shipped settings alone.
    let vendor = at("vendor.toml");
    std::fs::write(&vendor, "[identity]\ndefault_password = 'shipped'\n").unwrap();
    let env = [
        ("MIOS_VENDOR_TOML", vendor.as_str()),
        ("MIOS_VENDOR_TOML_D", "/nonexistent"),
    ];
    let mine = App::for_test("[portal]\npassword = 'mine'\n", &env);
    for (password, published) in [("shipped", true), ("mios", true), ("mine", false)] {
        assert_eq!(is_published(&mine, password), published, "{password}");
    }

    let stats = host_stats();
    assert!(
        stats["cpu"].as_i64() > Some(0) && stats["uptime_s"].is_i64(),
        "{stats}"
    );
    assert_eq!(stats["load"].as_array().unwrap().len(), 3);
    assert!(
        (0..=100).contains(&stats["mem_used_pct"].as_i64().unwrap()),
        "{stats}"
    );
    assert!(stats["mem_total_gb"].as_f64() > Some(0.0), "{stats}");

    let form = "a=1+%2b%zz&b&a=%FF&%61=";
    assert_eq!(form_values(form, "a"), ["1 +%zz", "\u{fffd}", ""]);
    assert_eq!(form_values("b", "b"), [""]);
    let palette = portal_glass::palette(&json!({"colors": {"bg": "#000", "other": "x"}}));
    assert_eq!(
        (&palette["bg"], &palette["fg"]),
        (&json!("#000"), &json!(portal_glass::default_color("fg")))
    );
    assert!(palette.get("other").is_none() && palette.len() == 28);
    assert!(is_hex_color("#282262") && !is_hex_color("#12") && !is_hex_color("#28226g"));
}

#[tokio::test]
async fn routes_open_for_a_signed_in_person_and_show_what_answers() {
    let closed = app(&[]);
    let app = &closed;
    let post = [(":method", "POST")];
    let json = [post[0], ("accept", "application/json")];
    let right = "username=&password=&password=fixture-caf%C3%A9-%e7%8c%AB-%F0%9F%94%91";
    let form = ask(app, "/portal/login", &post, right).await;
    assert_eq!((form.status, form.to.as_str()), (303, "/"), "the password");
    let (token, rest) = form.cookie().split_once(';').unwrap();
    assert_eq!(rest, " HttpOnly; Max-Age=604800; Path=/; SameSite=lax");
    assert!(portal_token_ok(app, token.strip_prefix("mios_portal=")));
    let given = ask(app, "/portal/login", &json, right).await;
    assert_eq!(given.status, 200, "the password, as JSON: {}", given.text);
    let session = given.json();
    let who = (&session["user"], &session["expires_in"]);
    assert_eq!(who, (&json!("op"), &json!(604800)), "the password, as JSON");
    assert!(portal_token_ok(app, session["token"].as_str()));

    // Without any credential on this machine an empty password is refused too.
    let bare = App::for_test("", &[]);
    for (row, app) in [("a login", app), ("no login", &bare)] {
        for wrong in [
            &b"password=definitely-wrong"[..],
            "password=fixture-cafè-猫-🔑".as_bytes(),
            b"password=fixture-\xff",
            b"password=fixture-%FF",
            b"password=",
            b"unrelated=field",
            b"",
        ] {
            let what = format!("{row}: {}", String::from_utf8_lossy(wrong));
            let form = ask(app, "/portal/login", &post, wrong).await;
            assert_eq!(
                (form.status, form.to.as_str()),
                (303, "/login?e=1"),
                "{what}"
            );
            assert!(!form.headers.contains_key(SET_COOKIE), "{what}");
            let refused = ask(app, "/portal/login", &json, wrong).await;
            assert_eq!(refused.status, 401, "{what}");
            assert_eq!(refused.text, r#"{"error":"incorrect password"}"#, "{what}");
        }
    }
    let away = App::for_test("", &[]);
    let servers = std::sync::Mutex::new(vec!["unknown".to_owned()]);
    assert!(away.preset(crate::shared_login::SharedLogin { servers }));
    for (wrong, status, says) in [
        (
            "password=x",
            503,
            "the login database is not answering, try again",
        ),
        ("password=", 401, "incorrect password"),
    ] {
        let got = ask(&away, "/portal/login", &json, wrong).await;
        assert_eq!(
            (got.status, got.json()),
            (status, json!({"error": says})),
            "shared logins: {wrong}"
        );
    }
    let out = ask(app, "/portal/logout", &[], "").await;
    assert_eq!((out.status, out.to.as_str()), (303, "/login"));
    let gone = out.cookie();
    assert!(gone.starts_with("mios_portal=\"\"; expires="), "{gone}");
    assert!(
        gone.ends_with(" GMT; Max-Age=0; Path=/; SameSite=lax"),
        "{gone}"
    );

    // What each address answers a stranger, and then the person who is signed in.
    let bearer = format!("Bearer {}", portal_make_token(app, "op", None));
    let cookie = format!("mios_portal={}", portal_make_token(app, "op", None));
    let own = [("authorization", bearer.as_str())];
    let first = [("cookie", cookie.as_str()), ("cookie", "mios_portal=x")];
    let last = [("cookie", "mios_portal=x"), ("cookie", cookie.as_str())];
    let (needed, nothing) = (r#"{"error":"auth required"}"#, r#"{"detail":"Not Found"}"#);
    let unread = |name: &str, place: &str, got: &str| {
        format!(
            r#"{{"detail":[{{"type":"int_parsing","loc":["{place}","{name}"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"{got}"}}]}}"#
        )
    };
    let number = unread("port", "path", "abc");
    type Row<'a> = (&'a str, &'a [(&'a str, &'a str)], u16, &'a str, &'a str);
    #[rustfmt::skip]
    let rows: [Row; 42] = [
        ("/portal/stats", &[], 401, "", needed),
        ("/portal/swarm", &[], 401, "", needed),
        ("/portal/service/9302", &[], 401, "", needed),
        ("/portal/proxy/9302/", &[], 401, "", needed),
        ("/portal/proxy/9302/a", &[], 401, "", needed),
        ("/portal/config", &[], 401, "", needed),
        ("/portal/config/status", &[], 401, "", needed),
        ("/", &[], 303, "/login", ""),
        ("/configure", &[], 303, "/login", ""),
        ("/mios.html", &[], 303, "/login", ""),
        ("/portal/configurator", &[], 303, "/login", ""),
        ("/portal/terminal/9305", &[], 303, "/login", ""),
        ("/portal/search?q=x", &[], 303, "/login", ""),
        ("/portal/proxy/9302", &[], 303, "/login", ""),
        ("/", &own, 200, "", "<!DOCTYPE html>"),
        ("/configure", &own, 200, "", "<!DOCTYPE html>"),
        ("/mios.html", &own, 303, "/configure", ""),
        ("/portal/configurator", &own, 303, "/configure", ""),
        ("/portal/proxy/9302", &own, 307, "/portal/proxy/9302/", ""),
        ("/portal/proxy/9302.0", &own, 307, "/portal/proxy/9302/", ""),
        ("/login?e=1", &own, 303, "/", ""),
        // The last cookie of a name counts, in whichever Cookie header it is.
        ("/portal/proxy/1/x", &first, 401, "", ""),
        ("/portal/proxy/1/x", &last, 404, "", ""),
        ("/portal/proxy//x", &own, 404, "", nothing),
        ("/portal/proxy/9302/a%0Ab", &own, 404, "", nothing),
        ("/portal/terminal/9302", &own, 404, "", "unknown terminal"),
        ("/portal/service/1", &own, 404, "", "unknown service"),
        ("/portal/service/abc", &[], 422, "", &number),
        // A number as pydantic reads it, which is then no terminal.
        ("/portal/terminal/8_310.0", &[], 303, "/login", ""),
        ("/portal/terminal/99999999999999999999", &[], 303, "/login", ""),
        ("/login?e=", &[], 422, "", ""),
        ("/login?e=1.5", &[], 422, "", ""),
        ("/login?e=1.0", &[], 200, "", "Incorrect password"),
        ("/login?e=1_0", &[], 200, "", "Incorrect password"),
        ("/login?e=99999999999999999999", &[], 200, "", "Incorrect password"),
        // The terminal is a websocket only.
        ("/portal/term/9305", &[], 404, "", nothing),
        ("/portal/icon.svg", &[], 200, "", "<svg"),
        ("/portal/icon-maskable.svg", &[], 200, "", "scale(.8)"),
        ("/portal/icon-monochrome.svg", &[], 200, "", "<svg"),
        ("/portal/manifest.webmanifest", &[], 200, "", "\"start_url\": \"/\""),
        ("/portal/offline", &[], 200, "", "No connection to MiOS"),
        ("/sw.js", &[], 200, "", "addEventListener"),
    ];
    for (path, headers, status, to, says) in rows {
        let got = ask(app, path, headers, "").await;
        let row = format!("{path} {}", headers.len());
        assert_eq!(
            (got.status, got.to.as_str()),
            (status, to),
            "{row}: {}",
            got.text
        );
        assert!(got.text.contains(says), "{row}: {}", got.text);
        assert!(
            status != 422 || !got.text.contains("Incorrect password"),
            "{row}"
        );
    }
    // One page for both; its script opens the settings at the second address.
    let page = |path| ask(app, path, &own, "");
    assert_eq!(page("/configure").await.text, page("/").await.text);

    let closed = App::for_test("[colors]\nbg = '#010203'\n", &[]);
    let page = ask(&closed, "/login?e=1", &[], "").await;
    assert_eq!(page.headers[CACHE_CONTROL], NO_STORE);
    for (part, there) in [
        ("action=\"/portal/login\"", true),
        ("Incorrect password", true),
        ("<html lang=\"en\" data-theme=\"", true),
        ("content=\"#010203\"", true),
        ("{ERR}", false),
        ("{OTHER}", false),
        ("name=\"username\"", false),
    ] {
        assert_eq!(page.text.contains(part), there, "sign-in page: {part}");
    }
    // Another machine asks who it is, also when this machine needs no login.
    let no_login = ("MIOS_PORTAL_REQUIRE_LOGIN", "0");
    let away = auth::Scope {
        tailnet: true,
        people: true,
        offer: "<p>Another way in</p>".into(),
        ..Default::default()
    };
    for (row, app) in [
        ("login", &closed),
        ("no login", &App::for_test("", &[no_login])),
    ] {
        let mut request = Request::get("/login").body(Body::empty()).unwrap();
        request.extensions_mut().insert(away.clone());
        let page = router().with_state(app.clone()).oneshot(request).await;
        let page = page.unwrap();
        assert_eq!(page.status(), 200, "another machine, {row}");
        let page = axum::body::to_bytes(page.into_body(), usize::MAX).await;
        let page = String::from_utf8(page.unwrap().to_vec()).unwrap();
        for part in ["name=\"username\"", "<p>Another way in</p>"] {
            assert!(page.contains(part), "another machine, {row}: {part}");
        }
    }

    // A websocket needs the cookie and a port of the Portal.
    let free = self::app(&[no_login, ("MIOS_PORTS_TTYD_BASH", "9305")]);
    for (app, path) in [
        (app, "/portal/term/9305"),
        (app, "/portal/proxy/9302/ws"),
        (&free, "/portal/term/9302"),
        (&free, "/portal/term/1"),
        (&free, "/portal/term/x"),
        (&free, "/portal/proxy/x/ws"),
    ] {
        assert_eq!(open(app, path, own[0]).await, Err(403), "{path}");
    }
    // A terminal that does not run closes it as an error.
    let tty = ("sec-websocket-protocol", "tty");
    match open(&free, "/portal/term/9_305.0", tty).await {
        Ok((WsMessage::Close(Some(close)), protocol)) => {
            assert_eq!((u16::from(close.code), protocol.as_str()), (1011, "tty"));
        }
        other => panic!("{other:?}"),
    }

    // The terminal is opened on its private socket.
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("ttyd.sock");
    let path = socket.to_str().unwrap().to_owned();
    let refused = open_terminal(path.clone()).await.unwrap_err();
    assert!(refused.contains("No such file"), "{refused}");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let ttyd = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut asked = Vec::new();
        while !asked.ends_with(b"\r\n\r\n") {
            asked.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(b"HTTP/1.1 404 No\r\n\r\n").await.unwrap();
        String::from_utf8(asked).unwrap().to_lowercase()
    });
    assert!(open_terminal(path).await.is_err());
    let asked = ttyd.await.unwrap();
    assert!(asked.starts_with("get /ws http/1.1\r\n"), "{asked}");
    assert!(asked.contains("sec-websocket-protocol: tty\r\n"), "{asked}");
    assert!(
        asked.contains("host: localhost\r\n") && !asked.contains("authorization"),
        "{asked}"
    );

    // Containers are found by port and name.
    let list = dir.path().join("ps.json");
    let ps = json!([
        {"Names": ["owui", "alias"], "State": "Running", "Image": "img", "Ports": [{"host_port": 1}, {"host_port": 0}]},
        {"Id": "0123456789abcdef", "Names": null, "Ports": [{"host_port": 81}, "x"]},
        {"Names": ["lost"], "State": null, "Ports": [{"host_port": 82}]},
    ]);
    std::fs::write(&list, ps.to_string()).unwrap();
    let snapshot = ("MIOS_PODMAN_PS_SNAPSHOT", list.to_str().unwrap());
    let found = podman_ps(&App::for_test("", &[snapshot])).await;
    let owui = json!({"container": "owui", "state": "running", "image": "img"});
    let bare = json!({"container": "0123456789ab", "state": "", "image": ""});
    let lost = json!({"container": "lost", "state": "none", "image": ""});
    assert_eq!(
        found,
        json!({"port": {"1": owui, "81": bare, "82": lost}, "name": {"owui": owui, "alias": owui, "lost": lost}})
    );
    for (port, name, want) in [(1, "", &owui), (3, "alias", &owui), (3, "", &json!({}))] {
        let svc = json!({"port": port, "container_name": name});
        assert_eq!(container_of(&found, &svc), *want, "{svc}");
    }
    // Only a list that says nothing at all is an answer by itself; for the others podman is asked.
    for (text, want) in [
        (&b""[..], Some(json!([]))),
        (b"\xef\xbb\xbf[5]", Some(json!([5]))),
        (b"null", None),
        (b" ", None),
    ] {
        assert_eq!(container_list(text), want, "{text:?}");
    }

    // A command that does not end is killed.
    let both = ["sh", "-c", "echo out; echo err >&2"];
    for (argv, errors, want) in [
        (&both[..], true, Some(&b"out\nerr\n"[..])),
        (&both, false, Some(b"out\n")),
        (&["sleep", "20"], true, None),
        (&["/nonexistent/x"], true, None),
    ] {
        let got = output(argv, errors, Duration::from_millis(300)).await;
        assert_eq!(got.as_deref(), want, "{argv:?} {errors}");
    }

    // The dashboard. Anything but /v1/models is a server error.
    let models = "\u{feff}{\"data\":[{\"id\":\"m1\"},{\"id\":\"\"},7,{\"id\":\"m2\"}]}";
    let service = Router::new()
        .route("/v1/models", get(move || async move { models }))
        .fallback(|| async { StatusCode::BAD_GATEWAY });
    let up = serve(service).await;
    let _ttyd = tokio::net::UnixListener::bind(dir.path().join("bash.sock")).unwrap();
    let toml = format!(
        "[ports]\nttyd_bash = 9305\n[ttyd]\nsocket = '{}/{{variant}}.sock'\n[agents.n1]\nendpoint = 'http://{up}/v1/'\n\
         role = 'council'\nmodel = 'm'\ndefault = true\nlane = 'gpu'\nstrengths = ['a']\n\
         [agents.gone]\nendpoint = 'http://127.0.0.1:9/v1'\nfanout = false\n",
        dir.path().display()
    );
    let app = App::for_test(&toml, &[no_login, snapshot]);
    let models = format!("http://{up}/v1/models");
    app.preset(PortalServices(vec![
        json!({"name": "Bash", "port": 9305, "kind": "terminal", "local": "http://127.0.0.1:9/"}),
        json!({"name": "OWUI", "port": 1, "kind": "", "path": "/", "local": models}),
        json!({"name": "Down", "port": 2, "kind": "", "path": "/", "local": format!("http://{up}/")}),
        json!({"name": "Bare", "port": 3, "kind": "", "path": "/", "local": models}),
    ]));
    let stats = ask(&app, "/portal/stats", &[], "").await.json();
    for (row, name, ok, container, state, url) in [
        (0, "Bash", true, "", "", "http://localhost:9305/"),
        (1, "OWUI", true, "owui", "running", "http://localhost:1/"),
        (2, "Down", false, "", "", "http://localhost:2/"),
        (3, "Bare", true, "", "", "http://localhost:3/"),
    ] {
        let got = &stats["services"][row];
        let got = ["name", "ok", "container", "state", "url"].map(|key| got[key].clone());
        assert_eq!(
            json!(got),
            json!([name, ok, container, state, url]),
            "{stats}"
        );
    }
    assert!(
        stats["host"]["cpu"].is_i64() && stats["ts"].is_i64(),
        "{stats}"
    );
    for (port, name, ok) in [(2, "Down", false), (3, "Bare", true)] {
        let detail = ask(&app, &format!("/portal/service/{port}"), &[], "")
            .await
            .json();
        let got = ["name", "port", "ok", "logs"].map(|key| detail[key].clone());
        assert_eq!(json!(got), json!([name, port, ok, ""]), "{detail}");
    }
    let mut swarm = ask(&app, "/portal/swarm", &[], "").await.json();
    assert_eq!(
        (&swarm["up"], &swarm["total"]),
        (&json!(1), &json!(2)),
        "{swarm}"
    );
    assert!(swarm["agents"][0]["ms"].take().is_u64(), "{swarm}");
    assert_eq!(
        swarm["agents"][0],
        json!({"name": "n1", "role": "council", "lane": "gpu", "endpoint": format!("http://{up}/v1"), "model": "m",
               "live_models": ["m1", "m2"], "reachable": true, "ms": null, "default": true, "fanout": true,
               "health_gate": false, "strengths": ["a"]}),
        "an agent that answers comes first"
    );
    let gone = ["name", "reachable", "default", "fanout", "strengths"]
        .map(|key| swarm["agents"][1][key].clone());
    assert_eq!(
        json!(gone),
        json!(["gone", false, false, false, []]),
        "{swarm}"
    );
}
