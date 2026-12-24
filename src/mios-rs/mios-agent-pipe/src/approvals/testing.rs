// AI-hint: Tests of the second factor: who may ask and answer, that every wrong, late or repeated answer is a no, and that a code opens once.
// AI-related: src/mios-rs/mios-agent-pipe/src/approvals.rs, usr/lib/mios/agent-pipe/mios_pipe/approvals.py
use super::{
    codes::{qr_svg, step_of_code, Codes},
    *,
};
use crate::{auth::Scope, memory::pg, routing::portal::Portal, shared_login::SharedLogin};
use std::os::unix::fs::{symlink, PermissionsExt};
use tower::ServiceExt;

const HOST: &str = "portal.tail0000.ts.net";
const ORIGIN: &str = "https://portal.tail0000.ts.net";
/// What attempts through the stand-in for the tailnet's proxy count under.
const COUNTED: &str = "127.0.0.1";
/// Every Linux has this account, and it counts as a person's.
const PERSON: &str = "nobody";
const PERSON_UID: u32 = 65534;
/// "12345678901234567890", the key of RFC 6238's examples.
const SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
/// `_sha512_crypt("own pässword")` of the Python.
const PASSWORD_HASH: &str = "$6$saltsalt$kiU7aboT9f2Y10tZWIvHh1E129NyxYtjkYOHlYNG0KBR8bF.av7FNmWcVQyMpgL6/rwJ1bFtUNuusLBSmxQFa/";

/// [security.sign_in] as shipped, in another mode.
pub(crate) fn settings(mode: &str, without_number: bool) -> String {
    format!(
        "[security.sign_in]\nmode = \"{mode}\"\nservices = [\"login\", \"mios-rdp\", \"portal\"]\n\
         methods = [\"fido2\", \"totp\", \"approval\"]\nssh_password = false\napproval_timeout_s = 60\n\
         approval_max_pending = 3\napproval_without_number = {without_number}\nnotify_connections = true\n\
         totp = {{ digits = 6, period_s = 30, window = 1 }}\n\
         fido2 = {{ origin = \"pam://mios\", user_presence = true, pin = false }}\n"
    )
}

/// Those, as the server reads them.
fn checked() -> Settings {
    let data: toml::Value = toml::from_str(&settings("on", true)).unwrap();
    mios_sign_in::settings(&data).unwrap_or_else(|why| panic!("{why}"))
}

/// A folder with the settings, a stand-in for loginctl that shows `desktop`, and the store of codes.
struct Machine(tempfile::TempDir);

impl Machine {
    fn new(sign_in: &str) -> Machine {
        let machine = Machine(tempfile::tempdir().unwrap());
        std::fs::write(machine.0.path().join("mios.toml"), sign_in).unwrap();
        machine.show(true);
        machine
    }

    /// The person's desktop is unlocked, or locked.
    fn show(&self, open: bool) {
        let program = self.0.path().join("loginctl");
        let hint = if open { "no" } else { "yes" };
        let text = format!(
            "#!/bin/sh\n[ $1 = list-sessions ] && echo '  c1 {PERSON_UID} {PERSON} seat0 tty2' && exit\n\
             printf 'Type=wayland\\nRemote=no\\nActive=yes\\nLockedHint={hint}\\n'\n"
        );
        std::fs::write(&program, text).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn env(&self) -> [(&'static str, String); 4] {
        let path = |name: &str| self.0.path().join(name).to_str().unwrap().to_owned();
        let programs = format!("{}:{}", path(""), std::env::var("PATH").unwrap());
        [
            ("MIOS_TOML_ROOT", path("")),
            ("MIOS_VENDOR_TOML", path("mios.toml")),
            ("MIOS_HOST_TOML", String::new()),
            ("PATH", programs),
        ]
    }

    fn store(&self) -> std::path::PathBuf {
        self.0.path().join("totp")
    }

    fn preset(&self, app: &App) {
        let codes = Codes::at(self.store());
        assert!(app.preset(Approvals {
            codes: Arc::new(codes),
            ..Approvals::default()
        }));
    }

    fn app(&self) -> Arc<App> {
        let env = self.env();
        let env: Vec<_> = env
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let app = App::for_test("", &env);
        self.preset(&app);
        app
    }
}

fn unix(uid: u32) -> Scope {
    Scope {
        scheme: "http".into(),
        is_unix_socket: true,
        peercred: Some((1, uid, uid)),
        ..Scope::default()
    }
}

async fn ask(
    router: &Router,
    scope: Option<Scope>,
    (method, path): (&str, &str),
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, header::HeaderMap, String) {
    let mut request = Request::builder().method(method).uri(path);
    if !headers.iter().any(|(name, _)| *name == "host") {
        request = request.header("host", "127.0.0.1:8700");
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut request = request.body(Body::from(body.to_owned())).unwrap();
    if let Some(scope) = scope {
        request.extensions_mut().insert(scope);
    }
    let answer = router.clone().oneshot(request).await.unwrap();
    let (head, body) = answer.into_parts();
    let body = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let body = String::from_utf8(body.to_vec()).unwrap();
    (head.status.as_u16(), head.headers, body)
}

#[tokio::test]
async fn only_root_asks_and_only_the_persons_own_desktop_answers() {
    let of_the_tailnet = |uid| Scope {
        tailnet: true,
        ..unix(uid)
    };
    let tcp = Scope {
        peercred: Some((1, 0, 0)),
        ..Scope::default()
    };
    let machine = Machine::new(&settings("off", true));
    let routed = router().with_state(machine.app());
    for path in [
        "approvals/open",
        "approvals/wait",
        "approvals/connected",
        "sign-in/second-factor",
    ] {
        for (case, scope) in [
            ("the owner", Some(unix(1000))),
            ("the service", Some(unix(815))),
            ("root over TCP", Some(tcp.clone())),
            ("root through the tailnet", Some(of_the_tailnet(0))),
            ("unknown", None),
        ] {
            let asked = ("POST", &*format!("/portal/{path}"));
            let (status, _, body) = ask(&routed, scope, asked, &[], "user=nobody&sync=1").await;
            assert_eq!(
                (status, body.as_str()),
                (403, "refused root only\n"),
                "{case}: {path}"
            );
        }
    }
    for (case, scope, header, want) in [
        (
            "their desktop",
            Some(unix(PERSON_UID)),
            ("accept", "*/*"),
            200,
        ),
        (
            "the dialog's own scheme",
            Some(unix(PERSON_UID)),
            ("origin", "qrc://x"),
            200,
        ),
        (
            "a page of this machine",
            Some(unix(PERSON_UID)),
            ("origin", "http://localhost:1"),
            200,
        ),
        ("root", Some(unix(0)), ("accept", "*/*"), 403),
        ("a service", Some(unix(815)), ("accept", "*/*"), 403),
        (
            "the tailnet",
            Some(of_the_tailnet(PERSON_UID)),
            ("accept", "*/*"),
            403,
        ),
        ("unknown", None, ("accept", "*/*"), 403),
        (
            "another name of this machine",
            Some(unix(PERSON_UID)),
            ("host", "evil.example"),
            403,
        ),
        (
            "a website",
            Some(unix(PERSON_UID)),
            ("origin", "https://evil.example"),
            403,
        ),
        (
            "a hidden website",
            Some(unix(PERSON_UID)),
            ("origin", "null"),
            403,
        ),
    ] {
        let (status, _, body) = ask(
            &routed,
            scope.clone(),
            ("GET", "/portal/approvals"),
            &[header],
            "",
        )
        .await;
        assert_eq!(status, want, "{case}: {body}");
        if want == 403 {
            let asked = ("POST", "/portal/approvals/answer");
            assert_eq!(
                ask(&routed, scope, asked, &[header], "").await.0,
                403,
                "{case}: an answer"
            );
        }
    }

    let no_approval = settings("on", true).replace(", \"approval\"]", "]");
    for (case, toml, form, want) in [
        ("no settings", String::new(), "user=nobody", "refused the sign-in settings do not load"),
        ("broken settings", "[security".into(), "user=nobody", "refused the sign-in settings do not load"),
        ("off", settings("off", true), "user=nobody",
         "refused the second factor is off on this machine ([security.sign_in].mode)"),
        ("not a method", no_approval, "user=nobody", "refused approval is not a method here"),
        ("no number", settings("on", false), "user=nobody&numbers=0",
         "refused a sign-in that cannot show a number is not asked (approval_without_number = false)"),
        ("root's own account", settings("on", true), "user=root", "refused not a person's account"),
        ("no database", settings("on", true), "user=nobody", "refused the login database does not answer"),
    ] {
        let machine = Machine::new(&toml);
        let routed = router().with_state(machine.app());
        let asked = ("POST", "/portal/approvals/open");
        let (status, _, body) = ask(&routed, Some(unix(0)), asked, &[], form).await;
        assert_eq!((status, body), (200, format!("{want}\n")), "{case}");
    }
}

#[test]
fn a_code_opens_once_and_only_in_its_time() {
    let rules = checked();
    let folder = tempfile::tempdir().unwrap();
    let codes = Codes::at(folder.path().join("totp"));
    let start = json!({"secret": SECRET, "since": 0, "last": -1, "kept": "é"});
    codes.write(PERSON, &start).unwrap();
    let file = folder.path().join("totp/nobody.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    symlink(&file, folder.path().join("totp/linked.json")).unwrap();
    codes
        .write("short", &json!({"secret": &SECRET[..17]}))
        .unwrap();
    codes
        .write("odd", &json!({"secret": SECRET, "last": "x"}))
        .unwrap();
    // The codes are RFC 6238's, and the Python's for the same key.
    for (case, user, code, now, want) in [
        ("wrong", PERSON, "287083", 59.0, false),
        ("empty", PERSON, "", 59.0, false),
        ("too long", PERSON, "0287082", 59.0, false),
        ("other digits", PERSON, "２８７０８２", 59.0, false),
        ("two periods late", PERSON, "287082", 90.0, false),
        ("two periods early", PERSON, "081804", 1111111049.0, false),
        ("through a link", "linked", "287082", 59.0, false),
        ("nobody's", "somebody", "287082", 59.0, false),
        ("no account name", "../totp/nobody", "287082", 59.0, false),
        ("a broken secret", "short", "287082", 59.0, false),
        ("a broken record", "odd", "287082", 59.0, false),
        (
            "right, written with spaces",
            PERSON,
            " 287 082 ",
            59.0,
            true,
        ),
        ("again", PERSON, "287082", 59.0, false),
        ("again, a period later", PERSON, "287082", 89.0, false),
        ("a period late", PERSON, "081804", 1111111139.0, true),
        ("an older one after a newer", PERSON, "287082", 59.0, false),
    ] {
        assert_eq!(codes.take(user, code, &rules, now), want, "{case}");
    }
    let stored = codes.read(PERSON).unwrap();
    assert_eq!(
        (&stored["last"], &stored["kept"]),
        (&json!(37037036), &json!("é"))
    );
    assert_eq!(
        step_of_code(SECRET, "353130", &rules, 2e10),
        Some(666_666_666)
    );
}

/// The Python drew the same picture of this text, and a QR reader read the text back from it.
#[test]
fn the_picture_holds_the_text() {
    let text = format!("otpauth://totp/MiOS:{PERSON}?secret={SECRET}&issuer=MiOS&digits=6&period=30&algorithm=SHA1");
    let svg = qr_svg(&text);
    assert!(
        svg.starts_with(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 49 49" width="240""#
        ),
        "{svg}"
    );
    assert_eq!(
        auth::hash(&svg),
        "ab1bf2bb9de0ebad1be9ea46f9ee95df49bb7395278b100f9afdaa7e86130b44"
    );
    assert_eq!(qr_svg(&"x".repeat(5000)), "");
}

struct Portals {
    app: Arc<App>,
    machine: Machine,
    /// The routes behind the gate for other machines, as in the server.
    outside: Router,
    inside: Router,
}

impl Portals {
    fn new(database: &pg::testing::Database, sign_in: &str) -> Portals {
        let machine = Machine::new(&format!("{sign_in}\n[ports]\nagent_pipe = 8700\n"));
        let env = machine.env();
        let env: Vec<_> = env
            .iter()
            .map(|(name, value)| (*name, value.as_str()))
            .collect();
        let app = database.app("[ports]\nagent_pipe = 8700", &env);
        machine.preset(&app);
        let servers = Mutex::new(vec![pg::dsn(&app).unwrap()]);
        assert!(app.preset(SharedLogin { servers }));
        assert!(app.preset(Portal {
            toml: Arc::new(json!({})),
            public_host: String::new(),
            password: "planted login".into(),
            user: PERSON.into(),
            require_login: true,
            session_ttl: 604_800,
            secret: b"the key of this test".to_vec(),
            problem: None,
        }));
        let inside = router().with_state(app.clone());
        let outside = auth::tailnet_sign_in(&app, inside.clone());
        Portals {
            app,
            machine,
            outside,
            inside,
        }
    }

    async fn root(&self, path: &str, form: &str) -> String {
        let path = format!("/portal/approvals/{path}");
        let (status, _, body) = ask(&self.inside, Some(unix(0)), ("POST", &path), &[], form).await;
        assert_eq!(status, 200, "{body}");
        body.trim_end().to_owned()
    }

    async fn list(&self) -> Value {
        let asked = ("GET", "/portal/approvals");
        let (status, _, body) = ask(&self.inside, Some(unix(PERSON_UID)), asked, &[], "").await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn answer(&self, id: &str, said: &str, number: &str) -> String {
        let form = format!("id={id}&answer={said}&number={number}");
        let asked = ("POST", "/portal/approvals/answer");
        let (_, _, body) = ask(&self.inside, Some(unix(PERSON_UID)), asked, &[], &form).await;
        let body: Value = serde_json::from_str(&body).unwrap();
        body["result"].as_str().unwrap_or("no answer").to_owned()
    }

    /// From a phone on the tailnet: the status, the cookies and the page.
    async fn phone(
        &self,
        method: &str,
        path: &str,
        cookie: &str,
        form: &str,
        accept: &str,
    ) -> (u16, Vec<String>, String) {
        let scope = Scope {
            scheme: "http".into(),
            server: Some("127.0.0.1:8730".parse().unwrap()),
            peer: Some("127.0.0.1:1".parse().unwrap()), // no program has it: the kernel names nobody
            ..Scope::default()
        };
        let headers = [
            ("host", HOST),
            ("origin", ORIGIN),
            ("x-forwarded-proto", "https"),
            ("x-forwarded-for", "100.64.0.9"),
            ("cookie", cookie),
            ("accept", accept),
        ];
        let (status, headers, body) =
            ask(&self.outside, Some(scope), (method, path), &headers, form).await;
        let cookies = headers.get_all("set-cookie").iter();
        let cookies = cookies.map(|cookie| cookie.to_str().unwrap().to_owned());
        (status, cookies.collect(), body)
    }

    /// Types the right password; the cookie of the second step.
    async fn password(&self) -> String {
        let form = "username=nobody&password=own+p%C3%A4ssword";
        let (status, cookies, body) = self
            .phone("POST", "/portal/login", "", form, "text/html")
            .await;
        assert_eq!((status, cookies.len()), (303, 1), "{body}");
        assert!(cookies[0].starts_with("__Host-mios_step="), "{cookies:?}");
        assert!(
            cookies[0].ends_with("; HttpOnly; Max-Age=300; Path=/; SameSite=strict; Secure"),
            "{cookies:?}"
        );
        cookies[0].split(';').next().unwrap().to_owned()
    }

    async fn step(&self, cookie: &str, form: &str) -> (u16, Vec<String>, String) {
        let method = if form.is_empty() { "GET" } else { "POST" };
        self.phone(method, "/portal/second-step", cookie, form, "text/html")
            .await
    }

    /// A code of the person's app, whose store has seen no code.
    fn code(&self) -> String {
        let codes = &self.app.part::<Approvals>().codes;
        let new = json!({"secret": SECRET, "since": 0, "last": -1});
        codes.write(PERSON, &new).unwrap();
        codes::code_at(b"12345678901234567890", (py::now() / 30.0) as i64).unwrap()
    }
}

async fn database(test: &str) -> pg::testing::Database {
    let database = pg::testing::Database::with_schema(test).await;
    let sql = &database.client;
    let person = format!(
        "CREATE TABLE second_factor (name text PRIMARY KEY, secret text, since double precision);
         INSERT INTO account (name, kind, uid, enabled, is_admin, password_hash, meta)
         VALUES ('{PERSON}', 'user', {PERSON_UID}, true, true, '{PASSWORD_HASH}', '{{\"services\": [\"portal\"]}}')"
    );
    sql.batch_execute(&person).await.unwrap();
    database
}

#[tokio::test]
#[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
async fn everything_but_a_right_yes_is_a_no() {
    let database = database("approval_answers").await;
    let portals = Portals::new(&database, &settings("on", true));
    let nobody_looks = portals
        .root("open", "user=nobody&service=login&tty=tty1")
        .await;
    assert_eq!(
        nobody_looks,
        "refused no MiOS screen of yours is open and unlocked"
    );
    assert_eq!(portals.root("wait", "id=unknown").await, "deny");

    for (case, service, answers, want) in [
        (
            "yes",
            "login",
            &[("allow", "right", "allowed"), ("allow", "right", "gone")][..],
            "allow",
        ),
        (
            "a wrong number, then the right one",
            "login",
            &[("allow", "wrong", "denied"), ("allow", "right", "gone")],
            "deny",
        ),
        ("no", "login", &[("deny", "right", "denied")], "deny"),
        ("no word", "login", &[("", "right", "denied")], "deny"),
        ("no number", "login", &[("allow", "", "denied")], "deny"),
        (
            "\"none\" where there is one",
            "login",
            &[("allow", "none", "denied")],
            "deny",
        ),
        (
            "yes to a client without numbers",
            "mios-rdp",
            &[("allow", "none", "allowed")],
            "allow",
        ),
        (
            "a guess there",
            "mios-rdp",
            &[("allow", "10", "denied")],
            "deny",
        ),
        ("nothing in time", "login", &[], "timeout"),
    ] {
        portals.list().await;
        let numbers = i32::from(service == "login");
        let form = format!("user=nobody&service={service}&rhost=100.64.0.7&numbers={numbers}");
        let opened = portals.root("open", &form).await;
        let [ok, id, number] = opened.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{case}: {opened}")
        };
        assert_eq!((ok, number == "-"), ("ok", numbers == 0), "{case}");
        let shown = portals.list().await;
        let shown = &shown["requests"][0];
        assert_eq!(
            (&shown["service"], &shown["device"]),
            (&json!(service), &json!("100.64.0.7")),
            "{case}"
        );
        let choices = shown["choices"].as_array().unwrap();
        assert_eq!(choices.len(), if numbers == 1 { 3 } else { 0 }, "{case}");
        assert_eq!(numbers == 1, choices.contains(&number.into()), "{case}");
        let shown_id = shown["id"].as_str().unwrap();
        assert_ne!(
            shown_id, id,
            "{case}: a desktop never learns what ends the wait"
        );
        for (said, typed, got) in answers {
            let typed = match *typed {
                "right" => number,
                "wrong" => choices
                    .iter()
                    .find(|c| *c != number)
                    .unwrap()
                    .as_str()
                    .unwrap(),
                typed => typed,
            };
            assert_eq!(portals.answer(shown_id, said, typed).await, *got, "{case}");
        }
        if answers.is_empty() {
            let late = "UPDATE portal_code SET expires = 1 WHERE resource = 'approval'";
            database.client.batch_execute(late).await.unwrap();
            assert_eq!(
                portals.answer(shown_id, "allow", number).await,
                "gone",
                "{case}"
            );
        }
        assert_eq!(
            portals.root("wait", &format!("id={id}")).await,
            want,
            "{case}"
        );
        assert_eq!(
            portals.root("wait", &format!("id={id}")).await,
            "deny",
            "{case}: once"
        );
    }
    // Several sign-ins that wait for the same yes at the same moment: one gets it.
    for _ in 0..5 {
        portals.list().await;
        let opened = portals.root("open", "user=nobody&service=login").await;
        let [_, id, number] = opened.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{opened}")
        };
        let said = portals.answer(&auth::hash(id), "allow", number).await;
        assert_eq!(said, "allowed");
        let form = format!("id={id}");
        let waiting = (0..4).map(|_| portals.root("wait", &form));
        let mut got = futures_util::future::join_all(waiting).await;
        got.sort();
        assert_eq!(got, ["allow", "deny", "deny", "deny"]);
    }

    // Only the client without a session of its own in PAM leaves a notice by its allowed sign-in.
    let notices = portals.list().await["connections"].clone();
    assert_eq!(
        (notices.as_array().unwrap().len(), &notices[0]["service"]),
        (1, &json!("mios-rdp"))
    );

    let ask = "user=nobody&service=login&rhost=100.64.0.8";
    let opened = portals.root("open", ask).await;
    let id = portals.list().await["requests"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let theirs = "UPDATE portal_code SET redirect_uri = replace(redirect_uri, 'nobody', 'anna') WHERE resource = 'approval'";
    database.client.batch_execute(theirs).await.unwrap();
    let number = opened.rsplit(' ').next().unwrap();
    assert_eq!(
        portals.answer(&id, "allow", number).await,
        "gone",
        "another person's request"
    );
    assert_eq!(portals.list().await["count"], 0, "another person's request");
    for more in [
        "ok",
        "ok",
        "refused too many sign-ins are waiting from this source",
    ] {
        let opened = portals.root("open", ask).await;
        assert!(opened.starts_with(more), "{more}: {opened}");
    }
    let id = portals.list().await["requests"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    portals.machine.show(false);
    assert_eq!(portals.answer(&id, "allow", "10").await, "locked");
    let locked = json!({"locked": true, "count": 2, "requests": [], "connections": []});
    assert_eq!(portals.list().await, locked);
    let nobody_looks = portals.root("open", "user=nobody&service=login").await;
    assert_eq!(
        nobody_looks, "refused no MiOS screen of yours is open and unlocked",
        "locked"
    );
}

#[tokio::test]
#[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
async fn the_portal_asks_for_a_second_step() {
    let database = database("approval_steps").await;
    let sessions = "SELECT count(*) FROM portal_session";
    let mut signed_in = 0;
    for (mode, steps) in [
        (
            "on",
            &[
                ("a right code", "code", 303),
                ("the same code again", "again", 200),
                ("a wrong code", "code=000000", 200),
                ("nothing", "skip=1", 200),
            ][..],
        ),
        (
            "dry-run",
            &[
                ("a wrong code", "code=000000", 303),
                ("nothing", "skip=1", 303),
            ],
        ),
    ] {
        let portals = Portals::new(&database, &settings(mode, true));
        let mut code = String::new();
        for (case, form, want) in steps {
            auth::forgive_attempts(&portals.app, COUNTED);
            let cookie = portals.password().await;
            let form = match *form {
                "code" => {
                    code = portals.code();
                    format!("code={code}")
                }
                "again" => format!("code={code}"),
                form => form.to_owned(),
            };
            let (status, cookies, page) = portals.step(&cookie, &form).await;
            assert_eq!(status, *want, "{mode}, {case}: {page}");
            if *want != 303 {
                assert!(cookies.is_empty(), "{mode}, {case}");
                continue;
            }
            signed_in += 1;
            assert!(
                cookies[0].starts_with("__Host-mios_portal="),
                "{mode}, {case}"
            );
            assert!(
                cookies[1].starts_with("__Host-mios_step=\"\"; "),
                "{mode}, {case}"
            );
            assert_eq!(
                portals.step(&cookie, &form).await.0,
                403,
                "{mode}, {case}: a step ends"
            );
        }
        database.until(sessions, signed_in).await;
    }

    let portals = Portals::new(&database, &settings("on", true));
    // A program sends the code with the password.
    let code = portals.code();
    for (case, code, want) in [
        ("none", "", 401),
        ("wrong", "000000", 401),
        ("right", &code, 200),
        ("used", &code, 401),
    ] {
        let form = format!("username=nobody&password=own+p%C3%A4ssword&code={code}");
        let (status, _, body) = portals
            .phone("POST", "/portal/login", "", &form, "application/json")
            .await;
        assert_eq!(status, want, "a program's code, {case}: {body}");
    }
    auth::forgive_attempts(&portals.app, COUNTED);
    // The step continues only where the password was typed.
    let cookie = portals.password().await;
    let elsewhere = "UPDATE portal_code SET redirect_uri = replace(redirect_uri, '\"addresses\": [\"', '\"addresses\": [\"x')";
    database.client.batch_execute(elsewhere).await.unwrap();
    assert_eq!(portals.step(&cookie, "").await.0, 403);

    // Another screen says yes, or no.
    for (said, want) in [("allow", 303), ("deny", 403)] {
        portals.list().await;
        let cookie = portals.password().await;
        let (_, _, page) = portals.step(&cookie, "ask=1").await;
        let number = page.split("4em\">").nth(1).expect(&page)[..2].to_owned();
        assert_eq!(
            portals.step(&cookie, "").await.0,
            200,
            "{said}: still waiting"
        );
        let id = portals.list().await["requests"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        portals.answer(&id, said, &number).await;
        assert_eq!(portals.step(&cookie, "").await.0, want, "{said}");
        assert_eq!(portals.step(&cookie, "").await.0, 403, "{said}: once");
    }
    // Codes cannot be guessed: the password and four codes, then no more.
    auth::forgive_attempts(&portals.app, COUNTED);
    let cookie = portals.password().await;
    let mut seen = vec![];
    for _ in 0..5 {
        seen.push(portals.step(&cookie, "code=000000").await.0);
    }
    assert_eq!(seen, [200, 200, 200, 200, 429]);
    let code = portals.code();
    assert_eq!(
        portals.step(&cookie, &format!("code={code}")).await.0,
        429,
        "a right one comes too late"
    );
}

#[tokio::test]
#[ignore = "needs a server in MIOS_TEST_POSTGRES, see memory::pg::testing"]
async fn a_code_app_is_set_up_in_front_of_a_machine() {
    let database = database("approval_codes").await;
    let portals = Portals::new(&database, &settings("on", true));
    let session = auth::log_in(&portals.app, PERSON, PASSWORD_HASH, "phone", &[], 3600)
        .await
        .unwrap();
    let cookie = format!("__Host-mios_portal={session}");
    let page = |form: &'static str| {
        let cookie = cookie.clone();
        let portals = &portals;
        async move {
            portals
                .phone("POST", "/portal/second-factor", &cookie, form, "text/html")
                .await
        }
    };
    // An app being set up in front of the machine: a sign-in from elsewhere neither sees nor finishes it.
    let codes = &portals.app.part::<Approvals>().codes;
    let being_set_up = (SECRET.to_owned(), py::now() + 600.0);
    held(&codes.new).insert((PERSON.to_owned(), String::new()), being_set_up);
    let code = codes::code_at(b"12345678901234567890", (py::now() / 30.0) as i64).unwrap();
    let (_, _, text) = page(Box::leak(format!("code={code}").into_boxed_str())).await;
    assert!(text.contains("No code app is set up"), "{text}");
    let (status, _, text) = page("do=new").await;
    assert_eq!(status, 200);
    assert!(
        text.contains("Set up your first code app in front of one"),
        "{text}"
    );
    assert!(!text.contains("<svg"), "{text}");
    // The app set up on another machine comes from the shared database, and is replaced only with its code.
    let other = format!("INSERT INTO second_factor VALUES ('{PERSON}', '{SECRET}', 1700000000)");
    database.client.batch_execute(&other).await.unwrap();
    for _ in 0..5 {
        let (_, _, text) = page("do=new&current=000000").await;
        assert!(
            text.contains("type the code your current app shows now"),
            "{text}"
        );
        assert!(text.contains("set up since 14 November 2023"), "{text}");
    }
    assert_eq!(
        page("do=new&current=000000").await.0,
        429,
        "codes cannot be guessed here either"
    );
    auth::forgive_attempts(&portals.app, COUNTED);
    let form = format!("do=new&current={}", portals.code());
    let (_, _, text) = page(Box::leak(form.into_boxed_str())).await;
    assert!(text.contains("<svg"), "{text}");
    assert!(page("code=000000")
        .await
        .2
        .contains("That code is not right"));
    let new = text
        .split("letter-spacing:.1em\">")
        .nth(1)
        .unwrap()
        .split("</code>")
        .next()
        .unwrap()
        .replace(' ', "");
    let rules = checked();
    let right = (0..1_000_000).map(|n| format!("{n:06}"));
    let right = right
        .into_iter()
        .find(|code| step_of_code(&new, code, &rules, py::now()).is_some());
    let (_, _, text) = page(Box::leak(
        format!("code={}", right.unwrap()).into_boxed_str(),
    ))
    .await;
    assert!(text.contains("Your code app is set up"), "{text}");
    let shared = format!("SELECT count(*) FROM second_factor WHERE secret = '{new}'");
    database.until(&shared, 1).await;
}
