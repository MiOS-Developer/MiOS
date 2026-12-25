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
const PHONE: &str = "100.64.0.9";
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
        // What the stand-in for the tailnet's proxy comes from is the phone; nothing else has a name.
        machine.program(
            "tailscale",
            &format!(
                "[ \"$3\" = {COUNTED} ] && echo '{{\"Node\": {{\"ComputedName\": \"phone\", \"Hostinfo\": {{\"OS\": \"android\"}}, \
                 \"Tags\": [\"tag:owner\"], \"Addresses\": [\"{PHONE}/32\"]}}}}'"
            ),
        );
        machine
    }

    fn program(&self, name: &str, text: &str) {
        let program = self.0.path().join(name);
        std::fs::write(&program, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// The person's desktop is unlocked, or locked.
    fn show(&self, open: bool) {
        let hint = if open { "no" } else { "yes" };
        let text = format!(
            "[ $1 = list-sessions ] && echo '  c1 {PERSON_UID} {PERSON} seat0 tty2' && exit\n\
             printf 'Type=wayland\\nRemote=no\\nActive=yes\\nLockedHint={hint}\\n'"
        );
        self.program("loginctl", &text);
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
    let through = |tailnet, uid| {
        Some(Scope {
            tailnet,
            ..unix(uid)
        })
    };
    let tcp = Some(Scope {
        peercred: Some((1, 0, 0)),
        ..Scope::default()
    });
    let machine = Machine::new(&settings("off", true));
    let routed = router().with_state(machine.app());
    for path in [
        "approvals/open",
        "approvals/wait",
        "approvals/connected",
        "sign-in/second-factor",
    ] {
        let path = format!("/portal/{path}");
        for (case, scope) in [
            ("the owner", through(false, 1000)),
            ("the service", through(false, 815)),
            ("root over TCP", tcp.clone()),
            ("root through the tailnet", through(true, 0)),
            ("unknown", None),
        ] {
            let form = "user=nobody&sync=1";
            let (status, _, body) = ask(&routed, scope, ("POST", &path), &[], form).await;
            let refused = (403, "refused root only\n");
            assert_eq!((status, &*body), refused, "{case}: {path}");
        }
    }
    let person = through(false, PERSON_UID);
    let all = ("accept", "*/*");
    for (case, scope, header, want) in [
        ("their desktop", &person, all, 200),
        ("the dialog", &person, ("origin", "qrc://x"), 200),
        (
            "a local page",
            &person,
            ("origin", "http://localhost:1"),
            200,
        ),
        ("root", &through(false, 0), all, 403),
        ("a service", &through(false, 815), all, 403),
        ("the tailnet", &through(true, PERSON_UID), all, 403),
        ("unknown", &None, all, 403),
        ("another name", &person, ("host", "evil.example"), 403),
        (
            "a website",
            &person,
            ("origin", "https://evil.example"),
            403,
        ),
        ("a hidden website", &person, ("origin", "null"), 403),
    ] {
        let asked = ("GET", "/portal/approvals");
        let (status, _, body) = ask(&routed, scope.clone(), asked, &[header], "").await;
        assert_eq!(status, want, "{case}: {body}");
        if want == 403 {
            let asked = ("POST", "/portal/approvals/answer");
            let (status, _, body) = ask(&routed, scope.clone(), asked, &[header], "").await;
            assert_eq!(status, 403, "{case}: an answer: {body}");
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
fn a_code_opens_once_and_its_picture_holds_the_key() {
    let rules = checked();
    let folder = tempfile::tempdir().unwrap();
    let codes = Codes::at(folder.path().join("totp"));
    let start = json!({"secret": SECRET, "since": 0, "last": -1, "kept": "é"});
    codes.write(PERSON, &start).unwrap();
    let file = folder.path().join("totp/nobody.json");
    let mode = std::fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    symlink(&file, folder.path().join("totp/linked.json")).unwrap();
    let short = json!({"secret": &SECRET[..17]});
    codes.write("short", &short).unwrap();
    let odd = json!({"secret": SECRET, "last": "x"});
    codes.write("odd", &odd).unwrap();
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
        ("right, with spaces", PERSON, " 287 082 ", 59.0, true),
        ("again", PERSON, "287082", 59.0, false),
        ("again, a period later", PERSON, "287082", 89.0, false),
        ("a period late", PERSON, "081804", 1111111139.0, true),
        ("an older one after a newer", PERSON, "287082", 59.0, false),
    ] {
        assert_eq!(codes.take(user, code, &rules, now), want, "{case}");
    }
    let stored = codes.read(PERSON).unwrap();
    let want = (&json!(37037036), &json!("é"));
    assert_eq!((&stored["last"], &stored["kept"]), want);
    let step = step_of_code(SECRET, "353130", &rules, 2e10);
    assert_eq!(step, Some(666_666_666));

    // The Python drew the same picture of this text, and a QR reader read the text back from it.
    let text = format!("otpauth://totp/MiOS:{PERSON}?secret={SECRET}&issuer=MiOS&digits=6&period=30&algorithm=SHA1");
    let svg = qr_svg(&text);
    let size = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 49 49" width="240""#;
    assert!(svg.starts_with(size), "{svg}");
    let drawn = "ab1bf2bb9de0ebad1be9ea46f9ee95df49bb7395278b100f9afdaa7e86130b44";
    assert_eq!(auth::hash(&svg), drawn);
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

    /// What ends the wait, and the number to tap.
    async fn open(&self, form: &str) -> (String, String) {
        let opened = self.root("open", form).await;
        match opened.split(' ').collect::<Vec<_>>()[..] {
            ["ok", id, number] => (id.into(), number.into()),
            _ => panic!("{form}: {opened}"),
        }
    }

    /// What the desktop calls the first request it shows.
    async fn first(&self) -> String {
        let shown = self.list().await;
        shown["requests"][0]["id"].as_str().unwrap().into()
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
        self.device(PHONE, method, path, cookie, form, accept).await
    }

    async fn device(
        &self,
        address: &str,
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
            ("x-forwarded-for", address),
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

    /// The page where a code app is set up.
    async fn set_up(&self, cookie: &str, form: &str) -> (u16, String) {
        let path = "/portal/second-factor";
        let method = if form.is_empty() { "GET" } else { "POST" };
        let (status, _, page) = self.phone(method, path, cookie, form, "text/html").await;
        (status, page)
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
async fn everything_but_a_right_yes_or_code_is_a_no() {
    answers().await;
    second_step().await;
    code_app().await;
}

async fn answers() {
    let database = database("approval_answers").await;
    let portals = Portals::new(&database, &settings("on", true));
    let nobody_looks = "refused no MiOS screen of yours is open and unlocked";
    let form = "user=nobody&service=login&tty=tty1";
    assert_eq!(portals.root("open", form).await, nobody_looks);
    assert_eq!(portals.root("wait", "id=unknown").await, "deny");

    let rdp = "mios-rdp"; // cannot show a number
    for (case, service, said, want) in [
        (
            "yes",
            "login",
            "allow right allowed, allow right gone",
            "allow",
        ),
        (
            "a second try",
            "login",
            "allow wrong denied, allow right gone",
            "deny",
        ),
        ("no", "login", "deny right denied", "deny"),
        ("no word", "login", " right denied", "deny"),
        ("no number", "login", "allow  denied", "deny"),
        ("\"none\" for one", "login", "allow none denied", "deny"),
        ("yes without one", rdp, "allow none allowed", "allow"),
        (
            "digits and letters that are not ASCII",
            "login",
            "allow %D9%A4%D9%A2 denied, allow right gone",
            "deny",
        ),
        (
            "not ASCII without one",
            rdp,
            "allow n%C3%B6ne denied, allow none gone",
            "deny",
        ),
        ("a guess there", rdp, "allow 10 denied", "deny"),
        ("too late", "login", "allow right gone", "timeout"),
    ] {
        portals.list().await;
        let numbers = service == "login";
        let form = format!(
            "user=nobody&service={service}&rhost=100.64.0.7&numbers={}",
            i32::from(numbers)
        );
        let (id, number) = portals.open(&form).await;
        assert_eq!(number == "-", !numbers, "{case}");
        let shown = portals.list().await["requests"][0].take();
        let from = json!([shown["service"], shown["device"]]);
        assert_eq!(from, json!([service, "100.64.0.7"]), "{case}");
        let choices = shown["choices"].as_array().unwrap();
        assert_eq!(choices.len(), if numbers { 3 } else { 0 }, "{case}");
        assert_eq!(numbers, choices.contains(&json!(number)), "{case}");
        let shown_id = shown["id"].as_str().unwrap();
        // A desktop never learns what ends the wait.
        assert_ne!(shown_id, id, "{case}");
        if want == "timeout" {
            let late = "UPDATE portal_code SET expires = 1 WHERE resource = 'approval'";
            database.client.batch_execute(late).await.unwrap();
        }
        for one in said.split(", ") {
            let [said, typed, got] = one.split(' ').collect::<Vec<_>>()[..] else {
                panic!("{case}: {one}")
            };
            let wrong = choices.iter().find(|choice| **choice != number);
            let typed = match typed {
                "right" => &number,
                "wrong" => wrong.unwrap().as_str().unwrap(),
                typed => typed,
            };
            let result = portals.answer(shown_id, said, typed).await;
            assert_eq!(result, got, "{case}: {one}");
        }
        for want in [want, "deny"] {
            let ended = portals.root("wait", &format!("id={id}")).await;
            assert_eq!(ended, want, "{case}, then never again");
        }
    }
    // Several sign-ins that wait for the same yes at the same moment: one gets it.
    for _ in 0..5 {
        portals.list().await;
        let (id, number) = portals.open("user=nobody&service=login").await;
        let said = portals.answer(&auth::hash(&id), "allow", &number).await;
        assert_eq!(said, "allowed");
        let form = format!("id={id}");
        let waiting = (0..4).map(|_| portals.root("wait", &form));
        let mut got = futures_util::future::join_all(waiting).await;
        got.sort();
        assert_eq!(got, ["allow", "deny", "deny", "deny"]);
    }

    // Only the client without a session of its own in PAM leaves a notice by its allowed sign-in.
    let notices = portals.list().await["connections"].take();
    assert_eq!(notices.as_array().unwrap().len(), 1);
    assert_eq!(notices[0]["service"], "mios-rdp");

    let form = "user=nobody&service=login&rhost=100.64.0.8";
    let (_, number) = portals.open(form).await;
    let id = portals.first().await;
    let theirs = "UPDATE portal_code SET redirect_uri = replace(redirect_uri, 'nobody', 'anna') WHERE resource = 'approval'";
    database.client.batch_execute(theirs).await.unwrap();
    // Now it is another person's request.
    assert_eq!(portals.answer(&id, "allow", &number).await, "gone");
    assert_eq!(portals.list().await["count"], 0);
    // What a damaged row does not say is not made up.
    let was = portals.list().await;
    let damaged = "INSERT INTO portal_code (code_hash, client_id, redirect_uri, resource, challenge, login, expires)
         SELECT kind, '', '{\"user\": \"nobody\", \"service\": \"mios-rdp\", \"machine\": \"m\", \"at\": 5}', resource, '', login, 1e12
         FROM (VALUES ('a', 'approval', ''), ('b', 'connection', 'nobody'), (encode(sha256('yes'), 'hex'), 'approval', 'allow:x')) damaged (kind, resource, login)";
    database.client.batch_execute(damaged).await.unwrap();
    assert_eq!(portals.root("wait", "id=yes").await, "allow");
    assert_eq!(portals.list().await, was);
    let mend = "DELETE FROM portal_code WHERE code_hash IN ('a', 'b')";
    database.client.batch_execute(mend).await.unwrap();
    portals.open(form).await;
    portals.open(form).await;
    let too_many = "refused too many sign-ins are waiting from this source";
    assert_eq!(portals.root("open", form).await, too_many);
    let id = portals.first().await;
    portals.machine.show(false);
    assert_eq!(portals.answer(&id, "allow", "10").await, "locked");
    let locked = json!({"locked": true, "count": 2, "requests": [], "connections": []});
    assert_eq!(portals.list().await, locked);
    let form = "user=nobody&service=login";
    assert_eq!(portals.root("open", form).await, nobody_looks);
}

async fn second_step() {
    let database = database("approval_steps").await;
    let mut signed_in = 0;
    let on = Portals::new(&database, &settings("on", true));
    let dry_run = Portals::new(&database, &settings("dry-run", true));
    let mut code = String::new();
    for (case, portals, form, want) in [
        ("a right code", &on, "right", 303),
        ("the same code again", &on, "again", 200),
        ("a wrong code", &on, "code=000000", 200),
        ("nothing", &on, "skip=1", 200),
        ("a wrong code, dry-run", &dry_run, "code=000000", 303),
        ("nothing, dry-run", &dry_run, "skip=1", 303),
    ] {
        auth::forgive_attempts(&portals.app, COUNTED);
        let cookie = portals.password().await;
        if form == "right" {
            code = format!("code={}", portals.code());
        }
        let form = if form.contains('=') { form } else { &code };
        let (status, cookies, page) = portals.step(&cookie, form).await;
        assert_eq!(status, want, "{case}: {page}");
        if want == 303 {
            signed_in += 1;
            let names = ["__Host-mios_portal=", "__Host-mios_step=\"\"; "];
            for (cookie, name) in cookies.iter().zip(names) {
                assert!(cookie.starts_with(name), "{case}: {cookie}");
                // A browser takes a __Host- cookie, and drops it again, only with this path.
                assert!(cookie.contains("; Path=/;"), "{case}: {cookie}");
                assert!(cookie.ends_with("; Secure"), "{case}: {cookie}");
            }
            // The login opens on its own device and no other, as one without a second step.
            let session = cookies[0].split(';').next().unwrap();
            let page = "/portal/second-factor";
            for (address, want) in [(PHONE, 200), ("100.64.0.10", 303)] {
                let got = portals.device(address, "GET", page, session, "", "text/html");
                assert_eq!(got.await.0, want, "{case}: from {address}");
            }
            let again = portals.step(&cookie, form).await.0;
            assert_eq!((cookies.len(), again), (2, 403), "{case}: a step ends");
        } else {
            assert!(cookies.is_empty(), "{case}");
        }
        let sessions = "SELECT count(*) FROM portal_session";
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

    // A step holds only while the password it began with is the person's.
    let back = format!("password_hash = '{PASSWORD_HASH}', enabled = true");
    for (case, now) in [
        ("another password", "password_hash = '$6$other'"),
        ("switched off", "enabled = false"),
    ] {
        for (mode, portals, form) in [("on", &on, "right"), ("dry-run", &dry_run, "skip=1")] {
            auth::forgive_attempts(&portals.app, COUNTED);
            let cookie = portals.password().await;
            let set = |to: &str| format!("UPDATE account SET {to} WHERE name = '{PERSON}'");
            database.client.batch_execute(&set(now)).await.unwrap();
            let code = format!("code={}", portals.code());
            let form = if form == "right" { &code } else { form };
            let (status, cookies, page) = portals.step(&cookie, form).await;
            assert!(
                status == 403 && cookies.is_empty() && page.contains("Your password changed."),
                "{case}, {mode}: {status} {cookies:?} {page}"
            );
            database.client.batch_execute(&set(&back)).await.unwrap();
            let again = portals.step(&cookie, form).await;
            assert!(
                again.0 == 403 && again.2.contains("This sign-in ended."),
                "{case}, {mode}"
            );
        }
    }

    // Another screen says yes, or no.
    for (said, want) in [("allow", 303), ("deny", 403)] {
        portals.list().await;
        let cookie = portals.password().await;
        let (_, _, page) = portals.step(&cookie, "ask=1").await;
        let number = page.split("4em\">").nth(1).expect(&page)[..2].to_owned();
        let waiting = portals.step(&cookie, "").await.0;
        portals.answer(&portals.first().await, said, &number).await;
        let ended = portals.step(&cookie, "").await.0;
        let again = portals.step(&cookie, "").await.0;
        assert_eq!([waiting, ended, again], [200, want, 403], "{said}");
    }
    // Codes cannot be guessed: the password and four codes, then no more, and a right one comes too late.
    auth::forgive_attempts(&portals.app, COUNTED);
    let cookie = portals.password().await;
    let mut seen = vec![];
    for _ in 0..5 {
        seen.push(portals.step(&cookie, "code=000000").await.0);
    }
    let code = format!("code={}", portals.code());
    seen.push(portals.step(&cookie, &code).await.0);
    assert_eq!(seen, [200, 200, 200, 200, 429, 429]);
}

/// The secret and the page's own value, when a page shows them.
fn shown(page: &str) -> Option<(String, String)> {
    let after = |mark: &str, end: char| Some(page.split_once(mark)?.1.split_once(end)?.0);
    let secret = after("letter-spacing:.1em\">", '<')?.replace(' ', "");
    Some((secret, after("name=\"setup\" value=\"", '"')?.to_owned()))
}

/// A code app is set up on another machine, and replaced from the tailnet.
async fn code_app() {
    let database = database("approval_codes").await;
    let portals = Portals::new(&database, &settings("on", true));
    let anna = format!(
        "INSERT INTO account (name, kind, uid, enabled, is_admin, password_hash, meta)
         VALUES ('anna', 'user', 1001, true, true, '{PASSWORD_HASH}', '{{\"services\": [\"portal\"]}}')"
    );
    database.client.batch_execute(&anna).await.unwrap();
    let session = |user| auth::log_in(&portals.app, user, PASSWORD_HASH, "phone", &[], 3600);
    let cookie = format!("__Host-mios_portal={}", session(PERSON).await.unwrap());
    let anna = format!("__Host-mios_portal={}", session("anna").await.unwrap());
    let (status, page) = portals.set_up(&cookie, "do=new").await;
    assert_eq!(status, 200);
    let elsewhere = "Set up your first code app in front of one";
    assert!(page.contains(elsewhere) && shown(&page).is_none(), "{page}");
    // The app set up on another machine comes from the shared database, and is replaced only with its code.
    let other = format!("INSERT INTO second_factor VALUES ('{PERSON}', '{SECRET}', 1700000000)");
    database.client.batch_execute(&other).await.unwrap();
    let guess = "do=new&current=000000";
    for _ in 0..5 {
        let (_, page) = portals.set_up(&cookie, guess).await;
        for part in [
            "type the code your current app shows now",
            "set up since 14 November 2023",
        ] {
            assert!(page.contains(part), "{part}: {page}");
        }
    }
    // Codes cannot be guessed here either.
    assert_eq!(portals.set_up(&cookie, guess).await.0, 429);
    auth::forgive_attempts(&portals.app, COUNTED);
    let mut started = vec![];
    for _ in 0..2 {
        let form = format!("do=new&current={}", portals.code());
        let (_, page) = portals.set_up(&cookie, &form).await;
        assert!(page.contains("<svg"), "{page}");
        let (secret, setup) = shown(&page).expect(&page);
        let key = codes::base32(&secret).unwrap();
        let code = codes::code_at(&key, (py::now() / 30.0) as i64).unwrap();
        started.push((secret, setup, code));
    }
    let (_, old_setup, old_code) = &started[0];
    let (secret, setup, code) = &started[1];
    let ended = "<b>This set-up ended. Start it again.</b>";
    let since = "A code app is set up since";
    for (case, who, form, want, shows) in [
        ("their other page", &cookie, String::new(), since, false),
        ("it finishes", &cookie, format!("code={code}"), ended, false),
        (
            "no value",
            &cookie,
            format!("code={code}&setup="),
            ended,
            false,
        ),
        (
            "a wrong value",
            &cookie,
            format!("code={code}&setup=x"),
            ended,
            false,
        ),
        (
            "started again",
            &cookie,
            format!("code={old_code}&setup={old_setup}"),
            ended,
            false,
        ),
        (
            "the new code there",
            &cookie,
            format!("code={code}&setup={old_setup}"),
            ended,
            false,
        ),
        (
            "another person",
            &anna,
            format!("code={code}&setup={setup}"),
            ended,
            false,
        ),
        (
            "they look",
            &anna,
            format!("setup={setup}"),
            "No code app is set up",
            false,
        ),
        (
            "its page",
            &cookie,
            format!("setup={setup}"),
            "Scan this with",
            true,
        ),
        (
            "a wrong code",
            &cookie,
            format!("code=000000&setup={setup}"),
            "That code is not right",
            true,
        ),
        (
            "not ASCII",
            &cookie,
            format!("code=%D9%A4&setup={setup}"),
            "That code is not right",
            true,
        ),
        (
            "the right one",
            &cookie,
            format!("code={code}&setup={setup}"),
            "Your code app is set up",
            false,
        ),
        (
            "once more",
            &cookie,
            format!("code={code}&setup={setup}"),
            ended,
            false,
        ),
    ] {
        let (status, page) = portals.set_up(who, &form).await;
        assert!(
            status == 200 && page.contains(want),
            "{case}: {status} {page}"
        );
        let seen = shown(&page).map(|(seen, _)| seen);
        assert_eq!(seen.as_ref(), shows.then_some(secret), "{case}");
        let stored = portals.app.part::<Approvals>().codes.read(PERSON).unwrap();
        let done = ["the right one", "once more"].contains(&case);
        assert_eq!(stored["secret"] == **secret, done, "{case}");
    }
    let shared = format!("SELECT count(*) FROM second_factor WHERE secret = '{secret}'");
    database.until(&shared, 1).await;

    // A page that sends its code several times at once sets up one app, and leaves one notice.
    let notices = "SELECT count(*) FROM portal_code WHERE resource = 'connection'";
    database.until(notices, 1).await;
    let code = |secret: &str, periods: i64| {
        let key = codes::base32(secret).unwrap();
        codes::code_at(&key, (py::now() / 30.0) as i64 + periods).unwrap()
    };
    let form = format!("do=new&current={}", code(secret, 1)); // the one now is used up
    let (secret, setup) = shown(&portals.set_up(&cookie, &form).await.1).unwrap();
    let used = code(&secret, 0);
    let form = format!("code={used}&setup={setup}");
    let pages = (0..4).map(|_| portals.set_up(&cookie, &form));
    let pages = futures_util::future::join_all(pages).await;
    let having = |text: &str| pages.iter().filter(|(_, page)| page.contains(text)).count();
    assert_eq!((having("Your code app is set up"), having(ended)), (1, 3));
    database.until(notices, 2).await;
    let again = codes::totp_ok(&portals.app, PERSON, &used).await;
    assert!(!again, "the code that set it up is used up");
}
