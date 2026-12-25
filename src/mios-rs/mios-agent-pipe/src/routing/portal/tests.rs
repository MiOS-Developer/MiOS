// AI-hint: Tests of the Portal's sign-in, tokens, service list, container status and route refusals.
// AI-related: src/mios-rs/mios-agent-pipe/src/routing/portal.rs
use super::*;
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

/// Send a request of this machine; `headers` may name the method as ":method".
async fn ask(app: &Arc<App>, path: &str, headers: &[(&str, &str)], body: &str) -> Response {
    let mut request = Request::builder()
        .uri(path)
        .extension(auth::Scope::default());
    for (name, value) in headers {
        request = match *name {
            ":method" => request.method(*value),
            name => request.header(name, *value),
        };
    }
    let request = request.body(Body::from(body.to_owned())).unwrap();
    router()
        .with_state(app.clone())
        .oneshot(request)
        .await
        .unwrap()
}

async fn text(response: Response) -> String {
    let body = axum::body::to_bytes(response.into_body(), usize::MAX);
    String::from_utf8(body.await.unwrap().to_vec()).unwrap()
}

fn place(response: &Response) -> (u16, &str) {
    let to = response.headers().get(LOCATION);
    (
        response.status().as_u16(),
        to.map_or("", |to| to.to_str().unwrap()),
    )
}

#[test]
fn tokens_and_keys_are_those_the_python_makes() {
    assert_eq!(
        token(b"kkkkkkkk", "ann|é", 1_700_604_800),
        "YW5ufMOpfDE3MDA2MDQ4MDA.0db2173f588706534051d493b255fc29"
    );
    let hex: String = pbkdf2(b"pw", b"mios-portal-session|v2", 1000)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(
        hex,
        "fa95a5d941541fe504f230a27f03e1da87dc7672290d14d74b260961919e38e6"
    );
}

#[test]
fn only_a_signed_token_that_has_not_ended_counts() {
    let app = app(&[]);
    let good = portal_make_token(&app, "alice", None);
    assert!(portal_token_ok(&app, Some(&good)));
    let endless = portal_make_token(&app, "alice", Some(i64::MAX));
    assert!(portal_token_ok(&app, Some(&endless)));
    let ended = portal_make_token(&app, "alice", Some(-1));
    // The Portal's key also signs texts with a "|"; one that reads like a session is still none.
    let other = "alice|99999999999";
    let other = format!("{other}.{}", token_signature(b"kkkkkkkk", other));
    for bad in ["", ".", "not-a-token", &format!("{good}x"), &ended, &other] {
        assert!(!portal_token_ok(&app, Some(bad)), "{bad}");
    }
    assert!(!portal_token_ok(&app, None));
    assert!(cteq("fixture-café", "fixture-café") && !cteq("a", "ab"));
}

#[test]
fn a_request_is_signed_in_by_cookie_bearer_or_gate() {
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
    let app = app(&[]);
    let token = portal_make_token(&app, "op", None);
    let cookie = format!("a=1; mios_portal={token}");
    let bearer = format!("bEARER  {token}");
    let with_cookie = parts(&[("cookie", &cookie)], here());
    let with_bearer = parts(&[("authorization", &bearer)], here());
    assert!(portal_authed(&app, &with_cookie) && websocket_authed(&app, &with_cookie));
    // A proxy may pass the cookies on in several headers.
    let several = [("cookie", "a=1; mios_portal=old"), ("cookie", &cookie)];
    assert!(portal_authed(&app, &parts(&several, here())));
    let unclosed = cookie.replace("mios_portal=", "mios_portal=\"");
    assert!(!portal_authed(
        &app,
        &parts(&[("cookie", &unclosed)], here())
    ));
    assert!(portal_authed(&app, &with_bearer) && !websocket_authed(&app, &with_bearer));
    // Of several Cookie headers the last cookie counts; a quote in the header hides the cookie before it.
    let own = format!("mios_portal={token}");
    let quoted = format!("mios_portal=\"{}\"", token.replace('.', "\\056"));
    let half = format!("a=\"x; {own}\"");
    for (cookies, signed_in) in [
        (["a=b", own.as_str()], true),
        ([own.as_str(), "a=b"], true),
        ([own.as_str(), "mios_portal=x"], false),
        (["mios_portal=x", quoted.as_str()], true),
        (["a=b", half.as_str()], false),
    ] {
        let asks = parts(&cookies.map(|value| ("cookie", value)), here());
        assert_eq!(portal_authed(&app, &asks), signed_in, "{cookies:?}");
    }
    assert!(!portal_authed(
        &app,
        &parts(&[("authorization", "bearer")], here())
    ));
    let gate = auth::Scope {
        signed_in: true,
        tailnet: true,
        ..Default::default()
    };
    assert!(portal_authed(&app, &parts(&[], Some(gate))));

    // The switch opens only this machine: another one, or an unmarked request, signs in.
    let open = App::for_test("", &[("MIOS_PORTAL_REQUIRE_LOGIN", " Off ")]);
    assert!(portal_authed(&open, &parts(&[], here())));
    assert!(!portal_authed(&open, &parts(&[], None)));
    // As in Python, [portal].require_login does not switch it off.
    let asked = App::for_test("[portal]\nrequire_login = false\n", &[]);
    assert!(!portal_authed(&asked, &parts(&[], here())));
}

#[tokio::test]
async fn the_password_gives_a_session_and_nothing_else_does() {
    let app = app(&[]);
    let post = [(":method", "POST")];
    let json = [post[0], ("accept", "application/json")];
    let right = "username=&password=&password=fixture-caf%C3%A9-%e7%8c%AB-%F0%9F%94%91";
    let form = ask(&app, "/portal/login", &post, right).await;
    assert_eq!(place(&form), (303, "/"));
    let cookie = form.headers()[SET_COOKIE].to_str().unwrap();
    let (token, rest) = cookie.split_once(';').unwrap();
    assert_eq!(rest, " HttpOnly; Max-Age=604800; Path=/; SameSite=lax");
    assert!(portal_token_ok(&app, token.strip_prefix("mios_portal=")));
    let given = ask(&app, "/portal/login", &json, right).await;
    let given: Value = serde_json::from_str(&text(given).await).unwrap();
    assert_eq!(
        (&given["user"], &given["expires_in"]),
        (&json!("op"), &json!(604800))
    );
    assert!(portal_token_ok(&app, given["token"].as_str()));

    // Without any credential on this machine an empty password is refused too.
    let bare = App::for_test("", &[]);
    for app in [&app, &bare] {
        for wrong in ["password=", "unrelated=field", ""] {
            let form = ask(app, "/portal/login", &post, wrong).await;
            assert_eq!(place(&form), (303, "/login?e=1"));
            let refused = ask(app, "/portal/login", &json, wrong).await;
            assert_eq!(refused.status(), 401);
            assert_eq!(text(refused).await, r#"{"error":"incorrect password"}"#);
        }
    }
    // Whom a password alone asks the shared login database for.
    let owned = App::for_test("[identity]\nusername = \"captain\"\n", &[]);
    for (app, owner) in [(&app, "op"), (&owned, "captain"), (&bare, "")] {
        assert_eq!(app.part::<Portal>().owner(), owner);
    }
    let out = ask(&app, "/portal/logout", &[], "").await;
    assert_eq!(place(&out), (303, "/login"));
    let gone = out.headers()[SET_COOKIE].to_str().unwrap();
    assert!(gone.starts_with("mios_portal=\"\"; expires="), "{gone}");
    assert!(gone.ends_with(" GMT; Max-Age=0; Path=/; SameSite=lax"));
}

#[tokio::test]
async fn nothing_private_opens_without_a_sign_in() {
    let app = app(&[]);
    for path in [
        "stats",
        "swarm",
        "service/9302",
        "proxy/9302/",
        "proxy/9302/a",
        "config",
        "config/status",
    ] {
        let refused = ask(&app, &format!("/portal/{path}"), &[], "").await;
        assert_eq!(refused.status(), 401, "{path}");
        assert_eq!(text(refused).await, r#"{"error":"auth required"}"#);
    }
    for path in [
        "/mios.html",
        "/portal/configurator",
        "/portal/terminal/9305",
        "/portal/search?q=x",
        "/portal/proxy/9302",
    ] {
        let refused = ask(&app, path, &[], "").await;
        assert_eq!(place(&refused), (303, "/login"), "{path}");
    }
    let token = format!("Bearer {}", portal_make_token(&app, "op", None));
    let own = [("authorization", token.as_str())];
    assert_eq!(
        place(&ask(&app, "/mios.html", &own, "").await),
        (303, "/configure")
    );
    assert_eq!(
        place(&ask(&app, "/portal/proxy/9302", &own, "").await),
        (307, "/portal/proxy/9302/")
    );
    assert_eq!(
        place(&ask(&app, "/portal/proxy/9302.0", &own, "").await),
        (307, "/portal/proxy/9302/")
    );
    // The last cookie of a name counts, in whichever Cookie header it is.
    let good = format!("mios_portal={}", portal_make_token(&app, "op", None));
    for (cookies, status) in [
        ([good.as_str(), "mios_portal=x"], 401),
        (["mios_portal=x", &good], 404),
    ] {
        let own = cookies.map(|cookie| ("cookie", cookie));
        let answer = ask(&app, "/portal/proxy/1/x", &own, "").await;
        assert_eq!(answer.status(), status);
    }
    for path in ["/portal/proxy//x", "/portal/proxy/9302/a%0Ab"] {
        let nothing = ask(&app, path, &own, "").await;
        assert_eq!(text(nothing).await, r#"{"detail":"Not Found"}"#, "{path}");
    }
    assert_eq!(place(&ask(&app, "/login?e=1", &own, "").await), (303, "/"));
    for path in ["/portal/terminal/9302", "/portal/service/1"] {
        assert_eq!(ask(&app, path, &own, "").await.status(), 404, "{path}");
    }
}

#[tokio::test]
async fn a_parameter_that_is_no_number_is_refused_as_fastapi_does() {
    let app = app(&[]);
    let refused = ask(&app, "/portal/service/abc", &[], "").await;
    assert_eq!(refused.status(), 422);
    assert_eq!(
        text(refused).await,
        r#"{"detail":[{"type":"int_parsing","loc":["path","port"],"msg":"Input should be a valid integer, unable to parse string as an integer","input":"abc"}]}"#
    );
    // A number as pydantic reads it, which is then no terminal.
    for port in ["8_310.0", "99999999999999999999"] {
        let page = ask(&app, &format!("/portal/terminal/{port}"), &[], "").await;
        assert_eq!(place(&page), (303, "/login"), "{port}");
    }
    for (e, status) in [
        ("", 422),
        ("1.5", 422),
        ("1.0", 200),
        ("1_0", 200),
        ("99999999999999999999", 200),
    ] {
        let page = ask(&app, &format!("/login?e={e}"), &[], "").await;
        assert_eq!(page.status(), status, "{e}");
        assert_eq!(
            text(page).await.contains("Incorrect password"),
            status == 200,
            "{e}"
        );
    }
    let page = ask(&app, "/portal/term/9305", &[], "").await;
    assert_eq!(page.status(), 404); // the terminal is a websocket only
    assert_eq!(text(page).await, r#"{"detail":"Not Found"}"#);
}

/// The router on a loopback port.
async fn serve(app: &Arc<App>) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let service = router()
        .with_state(app.clone())
        .layer(axum::Extension(auth::Scope::default()));
    tokio::spawn(async move { axum::serve(listener, service).await });
    address
}

#[tokio::test]
async fn a_websocket_needs_the_cookie_and_a_port_of_the_portal() {
    let closed = app(&[]);
    let open = app(&[("MIOS_PORTAL_REQUIRE_LOGIN", "0")]);
    let bearer = format!("Bearer {}", portal_make_token(&closed, "op", None));
    for (app, path) in [
        (&closed, "/portal/term/9305"),
        (&closed, "/portal/proxy/9302/ws"),
        (&open, "/portal/term/9302"),
        (&open, "/portal/term/1"),
        (&open, "/portal/term/x"),
        (&open, "/portal/proxy/x/ws"),
    ] {
        let url = format!("ws://{}{path}", serve(app).await);
        let mut request = url.into_client_request().unwrap();
        let own = HeaderValue::from_str(&bearer).unwrap();
        request.headers_mut().insert("authorization", own);
        match tokio_tungstenite::connect_async(request).await {
            Err(tokio_tungstenite::tungstenite::Error::Http(refused)) => {
                assert_eq!(refused.status(), 403, "{path}");
            }
            other => panic!("{path}: {:?}", other.map(|_| "opened")),
        }
    }
}

#[tokio::test]
async fn the_terminal_is_opened_on_its_private_socket() {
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
        String::from_utf8(asked).unwrap()
    });
    assert!(open_terminal(path).await.is_err());
    let asked = ttyd.await.unwrap().to_lowercase();
    assert!(asked.starts_with("get /ws http/1.1\r\n"), "{asked}");
    assert!(asked.contains("sec-websocket-protocol: tty\r\n"));
    assert!(asked.contains("host: localhost\r\n") && !asked.contains("authorization"));
}

#[test]
fn ports_come_from_the_first_value_that_reads() {
    let app = App::for_test(
        "[ports]\nttyd_bash = 7\nttyd_powershell = 'x'\n",
        &[("BLANK", " "), ("BAD", "a"), ("SET", " 9 ")],
    );
    let port = |env: &str, key: &str| portal_port(&app, env, key);
    assert_eq!(
        (port("BLANK", "ttyd_bash"), port("BAD", "ttyd_bash")),
        (7, 7)
    );
    assert_eq!(
        (port("SET", "ttyd_bash"), port("BAD", "ttyd_powershell")),
        (9, 0)
    );
}

#[test]
fn pages_are_found_by_their_label_once_for_each_port() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let put = |dir: &tempfile::TempDir, name: &str, text: &str| {
        std::fs::write(dir.path().join(name), text).unwrap();
    };
    let label = "Label=io.podman_desktop.openInBrowser=";
    put(
        &first,
        "mios-zz-one.container",
        &format!("{label}https://localhost:91/a?b c\n"),
    );
    put(
        &first,
        "mios-api.container",
        &format!("{label}http://localhost:92/v1/models\n"),
    );
    put(&first, "mios-none.container", "ContainerName=none\n");
    put(
        &second,
        "again.container",
        &format!("{label}http://localhost:91/\n"),
    );
    put(
        &second,
        "own.container",
        &format!(
            "Label=org.image.title=MiOS o'neil-web2go\nContainerName=box\n{label}http://h:93\n"
        ),
    );
    let ports = json!({"cockpit": 94, "code_server": 93, "ttyd_bash": "95", "hermes_dashboard": 0});
    let found = discover(&[first.path(), second.path()], &ports);
    let row = |name: &str, port: i64, path: &str, container: &str, kind: &str, local: &str| json!({"name": name, "port": port, "path": path, "container_name": container, "kind": kind, "local": local});
    assert_eq!(
        found,
        [
            row(
                "Terminal · Bash",
                95,
                "/",
                "",
                "terminal",
                "http://127.0.0.1:95/"
            ),
            row("Cockpit", 94, "/", "", "", "http://127.0.0.1:94/"),
            row(
                "Mios O'Neil Web2Go",
                93,
                "/",
                "box",
                "",
                "http://127.0.0.1:93/"
            ),
            row(
                "Zz One",
                91,
                "/a?b",
                "mios-zz-one",
                "",
                "https://127.0.0.1:91/a?b"
            ),
        ]
    );
}

#[tokio::test]
async fn containers_are_found_by_port_and_name() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let list = json!([
        {"Names": ["owui", "alias"], "State": "Running", "Image": "img", "Ports": [{"host_port": 3030}, {"host_port": 0}]},
        {"Id": "0123456789abcdef", "Names": null, "Ports": [{"host_port": 81}, "x"]},
        {"Names": ["lost"], "State": null, "Ports": [{"host_port": 82}]},
    ]);
    std::fs::write(file.path(), list.to_string()).unwrap();
    let app = App::for_test(
        "",
        &[("MIOS_PODMAN_PS_SNAPSHOT", file.path().to_str().unwrap())],
    );
    let found = podman_ps(&app).await;
    let owui = json!({"container": "owui", "state": "running", "image": "img"});
    let bare = json!({"container": "0123456789ab", "state": "", "image": ""});
    let lost = json!({"container": "lost", "state": "none", "image": ""});
    assert_eq!(
        found,
        json!({"port": {"3030": owui, "81": bare, "82": lost}, "name": {"owui": owui, "alias": owui, "lost": lost}})
    );
    let of = |svc: Value| container_of(&found, &svc);
    assert_eq!(of(json!({"port": 3030, "container_name": ""})), owui);
    assert_eq!(of(json!({"port": 1, "container_name": "alias"})), owui);
    assert_eq!(of(json!({"port": 1, "container_name": ""})), json!({}));
    // Only a list that says nothing at all is an answer by itself; for the others podman is asked.
    assert_eq!(container_list(b""), Some(json!([])));
    assert_eq!(container_list(b"\xef\xbb\xbf[5]"), Some(json!([5])));
    assert_eq!(container_list(b"null"), None);
    assert_eq!(container_list(b" "), None);
}

#[tokio::test]
async fn a_command_that_does_not_end_is_killed() {
    let limit = Duration::from_millis(300);
    let both = ["sh", "-c", "echo out; echo err >&2"];
    assert_eq!(output(&both, true, limit).await.unwrap(), b"out\nerr\n");
    assert_eq!(output(&both, false, limit).await.unwrap(), b"out\n");
    assert_eq!(output(&["sleep", "20"], true, limit).await, None);
    assert_eq!(output(&["/nonexistent/x"], true, limit).await, None);
}

#[test]
fn the_login_is_the_applied_credential_and_never_a_leaked_one() {
    let dir = tempfile::tempdir().unwrap();
    let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
    std::fs::write(at("mios.portal.password"), "applied").unwrap();
    std::fs::write(at("mios.portal.user"), "fixop").unwrap();
    std::fs::write(at("install.env"), "# x\n MIOS_PORTAL_PASSWORD = \"pw\"\n").unwrap();
    let login = |toml: &str, env: &[(&str, &str)]| {
        let app = App::for_test(toml, env);
        portal_login(&app, &config::merged(&app))
    };
    let pair = |password: &str, user: &str| (password.to_owned(), user.to_owned());
    let from_env = [("MIOS_PORTAL_PASSWORD", "pw"), ("MIOS_PORTAL_USER", "op")];
    let folder = dir.path().to_str().unwrap();
    let imported = [&from_env[..], &[("CREDENTIALS_DIRECTORY", folder)]].concat();
    let paths = format!("[paths]\ninstall_env = \"{}\"\n", at("install.env"));
    assert_eq!(login(&paths, &imported), pair("applied", "fixop"));
    assert_eq!(login("", &from_env), pair("pw", "op"));
    assert_eq!(login(&paths, &from_env), pair("", ""));
    assert_eq!(
        login("[portal]\npassword = 'x'\nuser = 'y'\n", &[]),
        pair("", "")
    );
}

#[test]
fn a_machine_key_is_private_and_made_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("portal-key");
    let key = machine_key(&path).unwrap();
    assert_eq!((key.len(), machine_key(&path).unwrap()), (32, key.clone()));
    let mode = std::os::unix::fs::MetadataExt::mode(&std::fs::metadata(&path).unwrap());
    assert_eq!(mode & 0o777, 0o600);
    std::fs::write(&path, "cut short").unwrap();
    let again = machine_key(&path).unwrap();
    assert!(again.len() == 32 && again != key);
    assert_eq!(std::fs::read(&path).unwrap(), again);
}

#[test]
fn an_unusable_setting_stops_the_server() {
    let check = |toml: &str, env: &[(&str, &str)]| {
        App::for_test(toml, env).part::<Portal>().check().is_ok()
    };
    let pass = [("MIOS_PORTAL_PASSWORD", "pw"), ("MIOS_PORTAL_USER", "op")];
    let vendor = ("MIOS_VENDOR_TOML", "/nonexistent");
    let pass = [&pass[..], &[vendor]].concat();
    for bad in ["true", "600000.0", "599999", "'many'"] {
        let toml = format!("[portal]\nsession_kdf_iterations = {bad}\n");
        assert!(!check(&toml, &pass), "{bad}");
        // Nothing is stretched without a password.
        assert!(check(&toml, &[vendor]), "{bad}");
    }
    assert!(!check("", &[("MIOS_PORTAL_SESSION_TTL", "a week")]));
    let app = App::for_test("[portal]\nsession_ttl = 60\n", &[]);
    assert_eq!(app.part::<Portal>().session_ttl, 60);
    // Without a secret and without a password every start has its own key.
    let other = App::for_test("", &[]);
    assert_ne!(app.part::<Portal>().secret, other.part::<Portal>().secret);
}

#[test]
fn a_published_password_is_known_from_the_shipped_settings_alone() {
    let dir = tempfile::tempdir().unwrap();
    let vendor = dir.path().join("vendor.toml");
    std::fs::write(&vendor, "[identity]\ndefault_password = 'shipped'\n").unwrap();
    let app = App::for_test(
        "[portal]\npassword = 'mine'\n",
        &[
            ("MIOS_VENDOR_TOML", vendor.to_str().unwrap()),
            ("MIOS_VENDOR_TOML_D", "/nonexistent"),
        ],
    );
    assert!(is_published(&app, "shipped") && is_published(&app, "mios"));
    assert!(!is_published(&app, "mine"));
}

#[test]
fn this_machine_describes_itself() {
    let stats = host_stats();
    assert!(stats["cpu"].as_i64() > Some(0) && stats["uptime_s"].is_i64());
    assert_eq!(stats["load"].as_array().unwrap().len(), 3);
    assert!((0..=100).contains(&stats["mem_used_pct"].as_i64().unwrap()));
    assert!(stats["mem_total_gb"].as_f64() > Some(0.0));
}

#[test]
fn forms_and_colours_read_as_in_python() {
    assert_eq!(
        form_values("a=1+%2b%zz&b&a=%FF&%61=", "a"),
        ["1 +%zz", "\u{fffd}", ""]
    );
    assert_eq!(form_values("b", "b"), [""]);
    let palette = colors(&json!({"colors": {"bg": "#000", "other": "x"}}));
    assert_eq!(
        (&palette["bg"], &palette["fg"]),
        (&json!("#000"), &json!("#E7DFD3"))
    );
    assert!(palette.get("other").is_none() && palette.as_object().unwrap().len() == 28);
    assert!(is_hex_color("#282262") && !is_hex_color("#12") && !is_hex_color("#28226g"));
}

#[tokio::test]
async fn the_dashboard_shows_what_answers() {
    // Anything but /v1/models is a server error.
    let service = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                "\u{feff}{\"data\":[{\"id\":\"m1\"},{\"id\":\"\"},7,{\"id\":\"m2\"}]}"
            }),
        )
        .fallback(|| async { StatusCode::BAD_GATEWAY });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, service).await });
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("bash.sock");
    let _ttyd = tokio::net::UnixListener::bind(&socket).unwrap();
    let list = dir.path().join("ps.json");
    let owui = json!([{"Names": ["owui"], "State": "running", "Image": "img", "Ports": [{"host_port": 1}]}]);
    std::fs::write(&list, owui.to_string()).unwrap();

    let toml = format!(
        "[ports]\nttyd_bash = 9305\n[ttyd]\nsocket = '{}/{{variant}}.sock'\n[agents.n1]\nendpoint = 'http://{up}/v1/'\n\
         role = 'council'\nmodel = 'm'\n[agents.gone]\nendpoint = 'http://127.0.0.1:9/v1'\n",
        dir.path().display()
    );
    let env = [
        ("MIOS_PORTAL_REQUIRE_LOGIN", "0"),
        ("MIOS_PODMAN_PS_SNAPSHOT", list.to_str().unwrap()),
    ];
    let app = App::for_test(&toml, &env);
    app.preset(PortalServices(vec![
        json!({"name": "Bash", "port": 9305, "kind": "terminal", "local": "http://127.0.0.1:9/"}),
        json!({"name": "OWUI", "port": 1, "kind": "", "path": "/", "local": format!("http://{up}/v1/models")}),
        json!({"name": "Down", "port": 2, "kind": "", "path": "/", "local": format!("http://{up}/")}),
    ]));
    let get = |path: &'static str| {
        let app = app.clone();
        async move {
            serde_json::from_str::<Value>(&text(ask(&app, path, &[], "").await).await).unwrap()
        }
    };
    let stats = get("/portal/stats").await;
    let rows = stats["services"].as_array().unwrap();
    let ok: Vec<_> = rows
        .iter()
        .map(|row| row["ok"].as_bool().unwrap())
        .collect();
    assert_eq!(ok, [true, true, false], "{stats}");
    assert_eq!(
        (&rows[1]["container"], &rows[1]["state"]),
        (&json!("owui"), &json!("running"))
    );
    assert_eq!(rows[1]["url"], "http://localhost:1/");
    assert!(stats["host"]["cpu"].is_i64() && stats["ts"].is_i64());

    let detail = get("/portal/service/2").await;
    assert_eq!(
        (&detail["ok"], &detail["logs"]),
        (&json!(false), &json!(""))
    );

    let swarm = get("/portal/swarm").await;
    assert_eq!(
        (&swarm["up"], &swarm["total"]),
        (&json!(1), &json!(2)),
        "{swarm}"
    );
    let first = &swarm["agents"][0];
    assert_eq!(
        (&first["name"], &first["reachable"]),
        (&json!("n1"), &json!(true))
    );
    assert_eq!(first["live_models"], json!(["m1", "m2"]));

    let closed = App::for_test("[colors]\nbg = '#010203'\n", &[]);
    let page = ask(&closed, "/login?e=1", &[], "").await;
    assert_eq!(page.headers()[CACHE_CONTROL], NO_STORE);
    let page = text(page).await;
    for part in [
        "action=\"/portal/login\"",
        "Incorrect password",
        "<html lang=\"en\" data-theme=\"",
        "content=\"#010203\"",
    ] {
        assert!(page.contains(part), "{part}");
    }
    assert!(
        !page.contains("{ERR}") && !page.contains("{OTHER}") && !page.contains("name=\"username\"")
    );
}

#[tokio::test]
async fn a_terminal_that_does_not_run_closes_the_websocket_as_an_error() {
    use futures_util::StreamExt;
    let app = app(&[
        ("MIOS_PORTAL_REQUIRE_LOGIN", "0"),
        ("MIOS_PORTS_TTYD_BASH", "9305"),
    ]);
    let url = format!("ws://{}/portal/term/9_305.0", serve(&app).await);
    let mut request = url.into_client_request().unwrap();
    let protocol = HeaderValue::from_static("tty");
    request
        .headers_mut()
        .insert("sec-websocket-protocol", protocol);
    let (mut socket, answer) = tokio_tungstenite::connect_async(request).await.unwrap();
    assert_eq!(answer.headers()["sec-websocket-protocol"], "tty");
    match socket.next().await {
        Some(Ok(tokio_tungstenite::tungstenite::Message::Close(Some(close)))) => {
            assert_eq!(u16::from(close.code), 1011);
        }
        other => panic!("{other:?}"),
    }
}
