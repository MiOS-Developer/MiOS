// AI-hint: Tests of mios-mcp-gateway behind the routes and settings that mios-tailscale-sync makes: who gets in, for how long, and what the MCP servers see.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_mcp_gateway.rs, src/mios-rs/mios-runtime/src/port/mios_tailscale_sync.rs, tools/native/mios-agent-relay/src/agent_control.rs
use super::*;

const SUFFIX: &str = "tail0000.ts.net";
const HOST: &str = "ai.tail0000.ts.net";
const METADATA: &str = "/.well-known/oauth-protected-resource";
const FORGED: Rows = &[
    ("Tailscale-User-Login", "owner@example.com"),
    ("X-Forwarded-User", "owner"),
    ("X-Remote-User", "owner"),
    ("X-Forwarded-For", "127.0.0.1"),
    ("Forwarded", "for=127.0.0.1"),
    ("X-MiOS-User", "owner"),
];
/// How long an open request may go on after its person lost access.
const SOON: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq)]
enum Portal {
    Answers,
    Refuses,
    Hangs,
}
/// What the stand-in Portal knows: token -> (user, the service it is for).
struct SignIn {
    tokens: HashMap<&'static str, (&'static str, String)>,
    state: Portal,
    asked: Vec<HashMap<String, String>>,
}
impl SignIn {
    /// The first three stand for a program that the person allowed to use all the services.
    fn shipped() -> SignIn {
        let tokens = [
            ("owner-token", "owner", HOST.to_owned()),
            ("guest-token", "guest", HOST.into()),
            ("friend-token", "friend", HOST.into()),
            ("tools-token", "owner", format!("{HOST}/mcp")),
            ("desktop-token", "owner", format!("{HOST}/mcp/computer")),
            ("agents-token", "owner", format!("{HOST}/mcp/agents")),
            ("forge-token", "owner", format!("forge.{SUFFIX}")),
            ("portal-session", "owner", String::new()),
        ];
        let tokens = tokens.map(|(token, user, service)| (token, (user, service)));
        SignIn {
            tokens: tokens.into(),
            state: Portal::Answers,
            asked: Vec::new(),
        }
    }
    fn answer(&mut self, asked: &Asked) -> (u16, String) {
        self.asked.push(asked.headers.clone());
        if self.state == Portal::Refuses {
            return (503, r#"{"signed_in": false}"#.into());
        }
        let token = asked.headers.get("authorization");
        let token = token.and_then(|value| value.strip_prefix("Bearer "));
        let host = asked.path.strip_prefix("/portal/session?host=");
        let host = host.unwrap_or_default();
        let known = token.and_then(|token| self.tokens.get(token));
        let known = known.filter(|(_, service)| {
            let all = ["/mcp", "/mcp/computer", "/mcp/agents"];
            match service == HOST {
                true => all.iter().any(|path| host == format!("{HOST}{path}")),
                false => host == service,
            }
        });
        let Some((user, _)) = known else {
            return (401, r#"{"signed_in": false}"#.into());
        };
        let admin = *user != "friend";
        (
            200,
            json!({"signed_in": true, "user": user, "admin": admin}).to_string(),
        )
    }
}

/// tailscale as the sync asks it; what it is told to change goes to a file.
const TAILSCALE: &str = r#"#!/bin/sh
cd "${0%/*}/.."
case "$*" in
  "status --json") cat status.json ;;
  "serve status --json"|"debug prefs") echo "{}" ;;
  *) echo "$*" >>applied ;;
esac
"#;

/// {path: target} of the HTTPS routes the sync gives `tailscale serve` for the bare name of SERVICE, the one service
/// this machine then offers. It writes the gateway's settings to settings.json in the folder.
fn sync(
    folder: &Path,
    service: &str,
    ports: &[(&str, u16)],
    more: Rows,
) -> Res<HashMap<String, String>> {
    // The sync removes this file, whose place no setting moves, when it was made for a service that is now off.
    let home = "/etc/mios/mios.d/66-portal-home.toml";
    if Path::new(home).exists() {
        skip(format!("{home} belongs to this machine"))?;
    }
    let tailscale = setting(&["tailscale"]);
    let tables = |rows: &'static toml::Value| {
        let rows = rows.as_table().unwrap().iter();
        rows.filter(|row| row.1.is_table()).map(|row| row.0)
    };
    let at = |name: &str| folder.join(name).display().to_string();
    let mut host = String::new();
    for name in tables(setting(&["tailscale", "services"])) {
        host += &format!("tailscale.services.{name}.enabled = {}\n", name == service);
    }
    for name in tables(setting(&["tailscale", "serve", "routes"])) {
        host += &format!("tailscale.serve.routes.{name}.enabled = false\n");
    }
    host += &format!(
        "tailscale.enabled = false\ntailscale.status.wsl_source = \"guest\"\nunits.forge = \"/\"\n\
         desktop.portal.gecko.windows.home_service = \"none\"\n\
         paths.var_tailscale_sync_dir = {:?}\nmcp.gateway.settings = {:?}\n",
        at("."),
        at("settings.json")
    );
    let named = |name: &str| ports.iter().any(|row| row.0 == name);
    if !named("portal_tailnet") {
        host += "ports.categories.zz.pinned.portal_tailnet = 1\n";
    }
    // The last category wins over every other number.
    for (name, port) in ports {
        let key = match name.contains('.') {
            true => (*name).to_owned(),
            false => format!("ports.categories.zz.pinned.{name}"),
        };
        host += &format!("{key} = {port}\n");
    }
    for (name, value) in more {
        host += &format!("{name} = {value}\n");
    }
    fs::write(at("host.toml"), host)?;
    let status = json!({"BackendState": "Running", "MagicDNSSuffix": SUFFIX, "Self": {
        "DNSName": format!("one.{SUFFIX}."), "HostName": "one",
        "Tags": [tailscale["services"]["host_tags"][0].as_str()]}});
    fs::write(at("status.json"), status.to_string())?;
    let bin = folder.join("bin");
    stand_in(&bin, "tailscale", TAILSCALE);
    stand_in(&bin, "systemctl", "#!/bin/sh\n");
    let vendor = repo().canonicalize()?.join("usr/share/mios/mios.toml");
    let done = miosd("mios-tailscale-sync")
        .path_first(&bin)
        .env("MIOS_VENDOR_TOML", vendor)
        .env("MIOS_VENDOR_TOML_D", at("none"))
        .env("MIOS_HOST_TOML", at("host.toml"))
        .env("MIOS_HOST_TOML_D", at("none"))
        .env("MIOS_USER_TOML", at("none.toml"))
        .env("MIOS_USER_TOML_D", at("none"))
        .done()?;
    let applied = fs::read_to_string(at("applied")).unwrap_or_default();
    let start = format!("serve --bg --service=svc:{service} --https=443 --set-path=");
    let routes = applied
        .lines()
        .filter_map(|row| row.strip_prefix(&start)?.split_once(' '));
    let routes: HashMap<_, _> = routes.map(|row| (row.0.into(), row.1.into())).collect();
    if done.code != 0 || routes.is_empty() {
        return Err(format!("no route of {service}: {done:?} {applied}").into());
    }
    Ok(routes)
}

/// Where `tailscale serve` sends this path: the closest mount above it is cut off, the target's own path takes its place.
fn routed(routes: &HashMap<String, String>, path: &str) -> (u16, String) {
    let under = |mount: &str| {
        let mount = mount.trim_end_matches('/');
        let rest = path.strip_prefix(mount)?;
        (rest.is_empty() || rest.starts_with(['/', '?'])).then(|| (mount.len(), rest.to_owned()))
    };
    let found = routes
        .iter()
        .filter_map(|(mount, to)| Some((under(mount)?, to)));
    let ((_, rest), to) = found.max_by_key(|row| row.0 .0).expect("no mount");
    let to = to.strip_prefix("http://127.0.0.1:").unwrap();
    let (port, base) = to.split_once('/').unwrap_or((to, ""));
    let base = base.trim_end_matches('/');
    let base = if base.is_empty() {
        String::new()
    } else {
        format!("/{base}")
    };
    (port.parse().unwrap(), format!("{base}{rest}"))
}

/// One MiOS machine: MiOS-MCP and the desktop control as stand-ins that keep what they were sent, and the gateway program.
struct Machine {
    name: &'static str,
    sign_in: Arc<Mutex<SignIn>>,
    portal: Option<Web>,
    tools: Option<Web>,
    computer: Option<Web>,
    seen: Arc<Mutex<Vec<Asked>>>,
    routes: HashMap<String, String>,
    port: u16,
    gateway: Program,
    dir: tempfile::TempDir,
}

const EVENTS: &str =
    "HTTP/1.1 200 x\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: first\n\n";

impl Machine {
    fn new() -> Res<Machine> {
        Machine::named("one", "ai", Default::default(), &[], &[])
    }
    fn named(
        name: &'static str,
        service: &str,
        sign_in: Option<Arc<Mutex<SignIn>>>,
        ports: &[(&str, u16)],
        more: Rows,
    ) -> Res<Machine> {
        let sign_in = sign_in.unwrap_or_else(|| Arc::new(Mutex::new(SignIn::shipped())));
        let asks = sign_in.clone();
        let portal = Web::start(move |asked, to| {
            if asks.lock().unwrap().state == Portal::Hangs {
                ms(30_000);
            }
            let (status, body) = asks.lock().unwrap().answer(&asked);
            reply(to, status, "", &body);
        });
        let seen = Arc::new(Mutex::new(Vec::new()));
        let server = |session: &'static str| {
            let seen = seen.clone();
            Web::start(move |asked: Asked, to| {
                seen.lock().unwrap().push(asked.clone());
                if asked.body.contains("wait") {
                    ms(30_000);
                }
                if asked.method == "GET" || asked.body.contains("stream") {
                    let _ = to.write_all(EVENTS.as_bytes());
                    while to.write_all(b"data: more\n\n").is_ok() {
                        ms(200);
                    }
                    return;
                }
                let result = json!({"protocolVersion": "2025-06-18",
                    "content": [{"type": "text", "text": name}]});
                let body = json!({"jsonrpc": "2.0", "id": 1, "result": result}).to_string();
                let headers = format!("set-cookie: planted=1\r\nmcp-session-id: {session}\r\n");
                reply(to, 200, &headers, &body);
            })
        };
        let (tools, computer) = (server("t1"), server("d1"));
        let dir = tempfile::Builder::new()
            .prefix("mios-mcp-gateway-")
            .tempdir()?;
        let port = free_port();
        let settings = dir.path().join("settings.json").display().to_string();
        let mut command = tool("miosd.sh", &["mios-mcp-gateway", &settings]);
        command.env("MIOS_PORTS_MCP_GATEWAY", port.to_string());
        let gateway = Program::listening(command, port, &dir.path().join("log"))?;
        // The sync publishes the gateway only when it asks for a sign-in, which it does without its settings too.
        let mut all = vec![
            ("mcp_gateway", port),
            ("mcp", tools.port),
            ("agent_pipe", portal.port),
            ("computer_use.server_port", computer.port),
        ];
        all.retain(|row| ports.iter().all(|new| new.0 != row.0));
        all.extend(ports);
        let quoted = format!("{service:?}");
        let more = [&[("mcp.gateway.service", &*quoted)], more].concat();
        Ok(Machine {
            name,
            routes: sync(dir.path(), service, &all, &more)?,
            sign_in,
            portal: Some(portal),
            tools: Some(tools),
            computer: Some(computer),
            seen,
            port,
            gateway,
            dir,
        })
    }

    /// Through the tailnet, which adds what it says about the visitor.
    fn open(
        &self,
        method: &str,
        path: &str,
        token: &str,
        more: Rows,
        body: &str,
    ) -> Res<TcpStream> {
        let (port, path) = routed(&self.routes, path);
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("Host", HOST),
            ("Authorization", &*bearer),
            ("Tailscale-User-Login", "visitor@example.com"),
            ("X-Forwarded-For", "100.101.102.103"),
            ("X-Forwarded-Host", HOST),
            ("X-Forwarded-Proto", "https"),
        ];
        headers.retain(|row| more.iter().all(|new| new.0 != row.0));
        headers.retain(|row| row.0 != "Authorization" || !token.is_empty());
        headers.extend(more);
        open(port, method, &path, &headers, body)
    }
    fn send(&self, method: &str, path: &str, token: &str, more: Rows, body: &str) -> Res<Answer> {
        read_answer(self.open(method, path, token, more, body)?, method)
    }
    fn post(&self, path: &str, token: &str, more: Rows) -> Res<Answer> {
        self.send("POST", path, token, more, "")
    }
    fn status(&self, path: &str, token: &str) -> u16 {
        self.post(path, token, &[]).unwrap().status
    }
    /// The name of the machine that answers a tool call.
    fn place(&self, path: &str, token: &str) -> Res<String> {
        let answer = self.post(path, token, &[])?.json();
        let place = &answer["result"]["content"][0]["text"];
        Ok(place.as_str().ok_or("no answer")?.into())
    }
    fn seen(&self) -> Vec<Asked> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
    fn set(&self, state: Portal) {
        self.sign_in.lock().unwrap().state = state;
    }
    fn change(&self, edit: impl Fn(&mut Value)) -> Check {
        let path = self.dir.path().join("settings.json");
        let mut settings = serde_json::from_slice(&fs::read(&path)?)?;
        edit(&mut settings);
        let new = self.dir.path().join("new.json");
        fs::write(&new, settings.to_string())?;
        Ok(fs::rename(new, path)?)
    }
}

/// Reads an open stream up to its first event.
fn first_event(stream: &mut BufReader<TcpStream>) -> Check {
    let mut start = String::new();
    while !start.ends_with("data: first\n") {
        if stream.read_line(&mut start)? == 0 {
            return Err(format!("no event: {start}").into());
        }
    }
    let start = start.to_lowercase();
    has(&start, &["http/1.1 200", "content-type: text/event-stream"])
}

/// How a person loses access while a request is open.
type Loss = (&'static str, fn(&Machine));
const LOSSES: &[Loss] = &[
    ("logged out", |machine| {
        machine.sign_in.lock().unwrap().tokens.remove("owner-token");
    }),
    ("switched off", |machine| {
        let row = ("friend", HOST.to_owned());
        machine
            .sign_in
            .lock()
            .unwrap()
            .tokens
            .insert("owner-token", row);
    }),
    ("the database is down", |machine| {
        machine.set(Portal::Refuses)
    }),
    ("the database hangs", |machine| machine.set(Portal::Hangs)),
    ("another machine took over", |machine| {
        machine
            .change(|settings| settings["hosted"] = false.into())
            .unwrap();
    }),
];

/// A tool call whose body arrives in pieces, half a second apart; `event` comes after the first one. Gives the status,
/// the seconds since the event, and how many requests reached the server.
fn upload(
    machine: &Machine,
    pieces: &[&[u8]],
    length: usize,
    event: impl Fn(&Machine),
) -> Res<(u16, f64, usize)> {
    let session = machine.post("/mcp/computer", "owner-token", &[])?;
    machine.seen();
    let mut to = TcpStream::connect(("127.0.0.1", machine.port))?;
    write!(
        to,
        "POST /mcp/computer HTTP/1.1\r\nHost: {HOST}\r\nAuthorization: Bearer owner-token\r\n\
         Mcp-Session-Id: {}\r\nContent-Length: {length}\r\n\r\n",
        session.header("mcp-session-id")
    )?;
    let (mut began, mut start) = (Instant::now(), [0; 12]);
    let mut answered = false;
    for (at, piece) in pieces.iter().enumerate() {
        if at == 1 {
            event(machine);
            began = Instant::now();
        }
        to.write_all(piece)?;
        to.set_read_timeout(Some(Duration::from_millis(500)))?;
        answered = to.peek(&mut start).is_ok();
        if answered {
            break;
        }
    }
    if !answered {
        to.set_read_timeout(Some(Duration::from_secs(15)))?;
    }
    to.read_exact(&mut start)?;
    let took = began.elapsed().as_secs_f64();
    ms(500); // a cancel message would follow the answer
    let status = std::str::from_utf8(&start[9..])?.parse()?;
    Ok((status, took, machine.seen().len()))
}

/// The Portal itself, which is Python: its own test bench starts it, and takes SQL statements from stdin.
const LIVE_PORTAL: &str = "
import sys
import fastapi, uvicorn
import test_mios_portal as live
with live._LiveAgentPipe() as pipe:
    print('LIVE', pipe.local, pipe.tailnet, flush=True)
    for line in sys.stdin:
        pipe.store.run(line)
";
/// The example pair of RFC 7636.
const VERIFIER: &str = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
const CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

/// The person's browser and program, for the Portal's own name.
struct Device {
    portal: u16,
    cookies: HashMap<String, String>,
    pages: Vec<(u16, String)>,
}
impl Device {
    fn visit(&mut self, method: &str, address: &str, kind: &str, body: &str) -> Res<Answer> {
        let portal = format!("portal.{SUFFIX}");
        let path = address
            .strip_prefix(&format!("https://{portal}"))
            .unwrap_or(address);
        let cookies: Vec<_> = self
            .cookies
            .iter()
            .map(|row| format!("{}={}", row.0, row.1))
            .collect();
        let headers = [
            ("Host", &*portal),
            ("X-Forwarded-Proto", "https"),
            ("Content-Type", kind),
            ("Cookie", &cookies.join("; ")),
        ];
        let answer = ask(self.portal, method, path, &headers, body)?;
        for (_, cookie) in answer.headers.iter().filter(|row| row.0 == "set-cookie") {
            lacks(&cookie.to_lowercase(), &["domain="])?; // it stays with the Portal's own name
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            self.cookies.insert(name.into(), value.into());
        }
        Ok(answer)
    }

    /// The standard MCP sign-in, from the refusal to the token.
    fn token(&mut self, refusal: &Answer, machine: &Machine) -> Res<String> {
        const FORM: &str = "application/x-www-form-urlencoded";
        assert_eq!(refusal.status, 401);
        let told = refusal.header("www-authenticate").split('"').nth(1);
        let about = told.and_then(|url| url.strip_prefix(&format!("https://{HOST}")));
        let about = machine
            .send("GET", about.ok_or("no address")?, "", &[], "")?
            .json();
        let issuer = about["authorization_servers"][0]
            .as_str()
            .ok_or("no issuer")?;
        let server = "/.well-known/oauth-authorization-server";
        let server = self
            .visit("GET", &format!("{issuer}{server}"), "", "")?
            .json();
        assert_eq!(server["issuer"], issuer);
        let at = |name: &str| server[name].as_str().unwrap().to_owned();
        let back = "http://127.0.0.1:5999/callback";
        let program = json!({"redirect_uris": [back], "token_endpoint_auth_method": "none"});
        let made = at("registration_endpoint");
        let made = self.visit("POST", &made, "application/json", &program.to_string())?;
        let id = made.json()["client_id"]
            .as_str()
            .ok_or("not registered")?
            .to_owned();
        let escaped = |text: &str| text.replace(':', "%3A").replace('/', "%2F");
        let (back, resource) = (escaped(back), escaped(about["resource"].as_str().unwrap()));
        let mut page = format!(
            "{}?response_type=code&client_id={id}&redirect_uri={back}&state=st&code_challenge={CHALLENGE}\
             &code_challenge_method=S256&resource={resource}",
            at("authorization_endpoint")
        );
        let shown = self.visit("GET", &page, "", "")?;
        self.pages
            .push((shown.status, shown.header("location").into()));
        if shown.status == 303 {
            let login = format!("{issuer}/portal/login");
            let inside = self.visit("POST", &login, FORM, "password=planted+login")?;
            page = inside.header("location").into(); // back to the question
        }
        let allowed = self.visit("POST", &page, FORM, "")?;
        let given = allowed
            .header("location")
            .split_once('?')
            .ok_or("not allowed")?;
        let given: HashMap<_, _> = given
            .1
            .split('&')
            .filter_map(|row| row.split_once('='))
            .collect();
        assert_eq!((given["state"], given["iss"]), ("st", &*escaped(issuer)));
        let form = format!(
            "grant_type=authorization_code&code={}&redirect_uri={back}&client_id={id}\
             &code_verifier={VERIFIER}&resource={resource}",
            given["code"]
        );
        let token = self
            .visit("POST", &at("token_endpoint"), FORM, &form)?
            .json();
        Ok(token["access_token"].as_str().ok_or("no token")?.into())
    }
}

const LEASE: &str = "test-fixture-lease-not-a-credential";

/// The remote control of the agents on a real MCP server with a relay of its own; the Portal is a stand-in.
struct Remote {
    home: Home,
    settings: Value,
    _portal: Web,
    asked: Arc<Mutex<Vec<String>>>,
}
impl Remote {
    fn new(home: Home) -> Res<Remote> {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let hosts = asked.clone();
        let portal = Web::start(move |request, to| {
            hosts.lock().unwrap().push(request.path);
            let user = match request.headers.get("authorization").map(String::as_str) {
                Some("Bearer fixture-owner") => "owner",
                Some("Bearer fixture-other") => "other",
                _ => return reply(to, 401, "", r#"{"signed_in": false}"#),
            };
            let person = json!({"signed_in": true, "user": user, "admin": true});
            reply(to, 200, "", &person.to_string());
        });
        let door = format!("http://127.0.0.1:{}", portal.port);
        let door = json!({"host": HOST, "portal": door, "hosted": true});
        fs::write(home.at("gateway.json"), door.to_string())?;
        let mut settings = serde_json::to_value(setting(&["mcp", "agents"]))?;
        settings["binary"] = relay()?.display().to_string().into();
        for (name, value) in [
            ("enabled", json!(true)),
            ("users", json!(["owner"])),
            ("head_agent_id", json!("test-head")),
            (
                "lanes",
                json!([{"name": "one", "agent_id": "test-one", "supervisor": "test-head"},
                    {"name": "two", "agent_id": "test-two", "supervisor": "test-head"}]),
            ),
        ] {
            settings["remote"][name] = value;
        }
        let remote = Remote {
            home,
            settings,
            _portal: portal,
            asked,
        };
        for agent in ["test-head", "test-one", "test-two"] {
            remote.relay(json!({"action": "register", "agent_id": agent, "kind": "codex"}))?;
        }
        Ok(remote)
    }
    fn relay(&self, mut request: Value) -> Res<Value> {
        request["config"] = self.settings.clone();
        request["token"] = LEASE.into();
        let run = native("mios-agent-relay").args(["--state"]);
        let run = run
            .args([self.home.at("relay")])
            .input(&request.to_string());
        let answer: Value = serde_json::from_str(&run.ok()?)?;
        assert_eq!(answer["ok"], true, "{answer}");
        Ok(answer["result"].clone())
    }
    /// A server that starts with the present settings.
    fn start(&self) -> Res<(Program, u16)> {
        let settings = json!({"gateway": {"settings": self.home.at("gateway.json")}, "agents":
            {"binary": self.settings["binary"], "remote": self.settings["remote"]}});
        let host = toml::to_string(&json!({"mcp": settings}))?;
        fs::write(self.home.at("host.toml"), host)?;
        self.home.http(&[])
    }
    fn client(&self, port: u16) -> Res<Session> {
        Session::open(
            port,
            "/mcp/agents",
            &[("Authorization", "Bearer fixture-owner")],
        )
    }
}

pub const CASES: &[Case] = &[
    (
        "an anonymous request is refused on every method and path",
        || {
            let one = Machine::new()?;
            let cookie = [("Cookie", "mios_portal=owner-token")];
            let stream = [("Accept", "text/event-stream"), ("Mcp-Session-Id", "x")];
            let basic = [("Authorization", "Basic b3duZXI6")];
            for path in
                "/mcp /mcp/ /mcp/computer /mcp/agents /mcp/other /mcp/.well-known/other".split(' ')
            {
                for method in "GET POST PUT PATCH DELETE OPTIONS HEAD".split(' ') {
                    for headers in [&[][..], &stream, FORGED, &cookie, &basic] {
                        let got = one.send(method, path, "", headers, "")?;
                        let ask = got.header("www-authenticate");
                        let right =
                            got.status == 401 && ask.starts_with("Bearer resource_metadata=");
                        assert!(right, "{method} {path} {headers:?}: {got:?}");
                    }
                }
            }
            assert!(one.seen().is_empty() && one.sign_in.lock().unwrap().asked.is_empty());
            Ok(())
        },
    ),
    (
        "the agents' lanes open only to the people named for them",
        || {
            let one = Machine::new()?;
            let policy = |enabled: bool| {
                let backend = format!(
                    "http://127.0.0.1:{}/mcp",
                    one.computer.as_ref().unwrap().port
                );
                one.change(|settings| {
                    settings["backends"]["/mcp/agents"] = backend.clone().into();
                    settings["remote"] = json!({"enabled": enabled, "users": ["owner"]});
                })
            };
            policy(false)?;
            assert_eq!(one.status("/mcp/agents", "agents-token"), 403);
            policy(true)?;
            for (token, status) in [
                ("tools-token", 401),
                ("guest-token", 403),
                ("agents-token", 200),
            ] {
                assert_eq!(
                    one.post("/mcp/agents", token, FORGED)?.status,
                    status,
                    "{token}"
                );
            }
            // This server asks the Portal itself, so it gets the token, and nothing else about the caller.
            let seen = one.seen();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].headers["authorization"], "Bearer agents-token");
            for (name, _) in FORGED {
                assert!(
                    !seen[0].headers.contains_key(&name.to_lowercase()),
                    "{name}"
                );
            }
            assert_eq!(one.status("/mcp/computer", "desktop-token"), 200);
            assert!(!one.seen()[0].headers.contains_key("authorization"));
            Ok(())
        },
    ),
    ("the refusal tells an MCP client where to sign in", || {
        let one = Machine::new()?;
        for path in ["/mcp", "/mcp/computer"] {
            let refusal = one.post(path, "", &[])?;
            let address = format!("https://{HOST}{path}{METADATA}");
            has(
                refusal.header("www-authenticate"),
                &[&format!("resource_metadata={address:?}")],
            )?;
            let about = one.send("GET", &format!("{path}{METADATA}"), "", &[], "")?;
            let want = json!({"resource": format!("https://{HOST}{path}"),
                "authorization_servers": [format!("https://portal.{SUFFIX}")],
                "bearer_methods_supported": ["header"]});
            assert_eq!((about.status, about.json()), (200, want));
        }
        Ok(())
    }),
    (
        "a signed-in program works with the MCP server, old protocol and new",
        || {
            let one = Machine::new()?;
            let port = routed(&one.routes, "/mcp").0;
            let headers = [("Host", HOST), ("Authorization", "Bearer owner-token")];
            let old = Session::open(port, "/mcp", &headers)?;
            assert_eq!(old.call("where", json!({}))?.text, "one");
            assert_eq!(old.send("DELETE", "", json!({}))?.status, 200);
            let row = |name: &str| {
                old.headers
                    .iter()
                    .find(|row| row.0 == name)
                    .unwrap()
                    .1
                    .clone()
            };
            let session = row("Mcp-Session-Id");
            assert_ne!(session, "t1", "the server's own session id is sealed");
            let live = [
                ("Mcp-Session-Id", &*session),
                ("Mcp-Protocol-Version", "2025-06-18"),
            ];
            first_event(&mut BufReader::new(one.open(
                "GET",
                "/mcp",
                "owner-token",
                &live,
                "",
            )?))?;
            let seen = one.seen();
            for method in ["POST", "DELETE", "GET"] {
                let whole = |asked: &&Asked| {
                    let is = |name: &str, value: &str| {
                        asked.headers.get(name).is_some_and(|v| v == value)
                    };
                    asked.method == method
                        && is("mcp-session-id", "t1")
                        && is("mcp-protocol-version", "2025-06-18")
                };
                assert!(seen.iter().any(|asked| whole(&asked)), "{method}: {seen:?}");
            }
            let asked = std::mem::take(&mut one.sign_in.lock().unwrap().asked);
            assert!(
                asked.len() >= seen.len(),
                "a request did not ask the Portal"
            );
            let known = ["authorization", "host"];
            let only =
                |row: &HashMap<String, String>| row.keys().all(|name| known.contains(&&**name));
            assert!(asked.iter().all(only), "the Portal got more than the token");

            let home = home!();
            let (_server, real) = home.http(&["--tmux-only"])?;
            let two = Machine::named("two", "ai", None, &[("mcp", real)], &[])?;
            let port = routed(&two.routes, "/mcp").0;
            let old = Session::open(port, "/mcp", &headers)?;
            assert!(old.tools()?.contains(&RUN.into()));
            assert_eq!(old.send("DELETE", "", json!({}))?.status, 200);
            assert_eq!(old.send("POST", "tools/list", json!({}))?.status, 404);
            let version = setting(&["mcp", "protocol_version"]).as_str().unwrap();
            let modern = [
                ("Accept", "application/json, text/event-stream"),
                ("Content-Type", "application/json"),
                ("Mcp-Protocol-Version", version),
                ("Mcp-Method", "tools/list"),
            ];
            let meta = json!({"io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {}});
            let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {"_meta": meta}});
            let list = two.send("POST", "/mcp", "owner-token", &modern, &list.to_string())?;
            assert!(names(&list.json()).contains(&RUN.into()));
            Ok(())
        },
    ),
    (
        "a token works for its own name only, and until it is revoked",
        || {
            let one = Machine::new()?;
            let refused = |machine: &Machine, path: &str, token: &str| {
                let got = machine.post(path, token, &[]).unwrap();
                let why = got
                    .header("www-authenticate")
                    .contains(r#"error="invalid_token""#);
                assert!(got.status == 401 && why, "{path} {token}: {got:?}");
            };
            for token in ["wrong", "forge-token", "portal-session"] {
                refused(&one, "/mcp", token);
            }
            // The same token at a gateway that answers for another name.
            let route = [("tailscale.services.forge.routes", r#"["mcp_gateway"]"#)];
            let forge = Machine::named("forge", "forge", Some(one.sign_in.clone()), &[], &route)?;
            let host = format!("forge.{SUFFIX}");
            assert_eq!(
                forge
                    .post("/mcp", "owner-token", &[("Host", &host)])?
                    .status,
                401
            );
            assert!(forge.seen().is_empty());
            // Signed in, but no administrator.
            assert_eq!(one.status("/mcp/computer", "friend-token"), 403);
            assert_eq!(one.status("/mcp/computer", "owner-token"), 200);
            LOSSES[0].1(&one);
            refused(&one, "/mcp/computer", "owner-token");
            assert_eq!(one.seen().len(), 1);
            Ok(())
        },
    ),
    (
        "a program that may use the tools cannot operate the desktop",
        || {
            let one = Machine::new()?;
            let (tools, desktop) = (("tools-token", "/mcp"), ("desktop-token", "/mcp/computer"));
            for ((token, opens), (_, closed)) in [(tools, desktop), (desktop, tools)] {
                for method in ["POST", "GET", "DELETE"] {
                    for path in [closed.to_owned(), format!("{closed}/")] {
                        let got = one.send(method, &path, token, &[], "")?;
                        assert_eq!(got.status, 401, "{method} {path} {token}");
                        // The program must learn how to ask the person for this one.
                        let address =
                            format!(r#"resource_metadata="https://{HOST}{closed}{METADATA}""#);
                        has(
                            got.header("www-authenticate"),
                            &[r#"error="invalid_token""#, &address],
                        )?;
                    }
                }
                assert!(one.seen().is_empty(), "a token reached the other service");
                assert_eq!(one.status(opens, token), 200);
                assert_eq!(one.seen().len(), 1);
            }
            // While a stream is open, the Portal is asked again for the same service.
            let stream = one.open("GET", "/mcp/computer", "desktop-token", &[], "")?;
            let mut stream = BufReader::new(stream);
            first_event(&mut stream)?;
            one.sign_in.lock().unwrap().asked.clear();
            let began = Instant::now();
            while began.elapsed() < SOON {
                assert_ne!(stream.read_line(&mut String::new())?, 0, "the stream ended");
            }
            assert!(!one.sign_in.lock().unwrap().asked.is_empty());
            Ok(())
        },
    ),
    ("without the Portal or the settings nobody gets in", || {
        let mut one = Machine::new()?;
        one.set(Portal::Refuses);
        assert_eq!(one.status("/mcp", "owner-token"), 503);
        one.portal = None;
        assert_eq!(one.status("/mcp", "owner-token"), 503);
        fs::remove_file(one.dir.path().join("settings.json"))?;
        assert_eq!(one.status("/mcp", ""), 401);
        assert_eq!(one.status("/mcp", "owner-token"), 421);
        assert!(one.seen().is_empty());
        Ok(())
    }),
    (
        "the MCP servers never see who called, nor the token",
        || {
            let one = Machine::new()?;
            let more = [&[("Cookie", "mios_portal=x"), ("Mios-Without", "")], FORGED].concat();
            for _ in 0..2 {
                let got = one.post("/mcp/computer", "owner-token", &more)?;
                assert_eq!((got.status, got.header("set-cookie")), (200, ""));
            }
            let seen = one.seen();
            assert_eq!(seen.len(), 2);
            for asked in seen {
                assert_eq!((&*asked.method, &*asked.path), ("POST", "/mcp"));
                let known = [
                    "host",
                    "accept",
                    "content-type",
                    "content-length",
                    "mios-without",
                ];
                assert!(
                    asked.headers.keys().all(|name| known.contains(&&**name)),
                    "{asked:?}"
                );
                // A program with the tools' token has no say over the desktop.
                assert_eq!(asked.headers["mios-without"], "desktop");
                assert!(asked.headers["host"].starts_with("127.0.0.1:"));
            }
            Ok(())
        },
    ),
    ("only the exact host and origin are served", || {
        let one = Machine::new()?;
        for (name, value, status) in [
            ("Host", "ai.tail0000.ts.net:443", 200),
            ("Origin", "https://ai.tail0000.ts.net", 200),
            ("Host", "one.tail0000.ts.net", 421),
            ("Host", "x.ai.tail0000.ts.net", 421),
            ("Host", "ai.tail0000.ts.net.evil.example", 421),
            ("Host", "ai.tail0000.ts.net:8443", 421),
            ("Host", "127.0.0.1", 421),
            ("Origin", "https://portal.tail0000.ts.net", 403),
            ("Origin", "http://ai.tail0000.ts.net", 403),
            ("Origin", "https://ai.tail0000.ts.net.evil.example", 403),
            ("Origin", "null", 403),
        ] {
            let got = one.post("/mcp/computer", "owner-token", &[(name, value)])?;
            assert_eq!(got.status, status, "{name}: {value}");
        }
        assert_eq!(one.seen().len(), 2);
        assert_eq!(one.status("/mcp/other", "owner-token"), 404);
        Ok(())
    }),
    ("a missing server does not break the other", || {
        let mut one = Machine::new()?;
        one.computer = None;
        assert_eq!(one.status("/mcp/computer", "owner-token"), 503);
        assert_eq!(one.place("/mcp", "owner-token")?, "one");
        one.tools = None;
        assert_eq!(one.status("/mcp", "owner-token"), 503);
        // The probe of the name must keep its sign-in answer.
        assert_eq!(one.status("/mcp", ""), 401);
        Ok(())
    }),
    ("a session stays with its machine and its user", || {
        let one = Machine::new()?;
        let session = one.post("/mcp", "owner-token", &[])?;
        let accept = ("Accept", "application/json, text/event-stream");
        let listen = [("Mcp-Session-Id", session.header("mcp-session-id")), accept];
        one.seen();
        for method in ["POST", "GET", "DELETE"] {
            for (path, token, status) in [
                ("/mcp", "guest-token", 404),
                ("/mcp", "", 401),
                ("/mcp/computer", "owner-token", 404),
            ] {
                let got = one.send(method, path, token, &listen, "")?;
                assert_eq!(got.status, status, "{method} {path} {token}");
            }
        }
        assert!(
            one.seen().is_empty(),
            "a stolen session id reached an MCP server"
        );
        // The first machine went away, and another one takes the name.
        let two = Machine::named("two", "ai", Some(one.sign_in.clone()), &[], &[])?;
        for method in ["POST", "GET", "DELETE"] {
            let got = two.send(method, "/mcp", "owner-token", &listen, "")?;
            let why = got.json()["error"]["message"].clone();
            assert_eq!(
                (got.status, why),
                (404, "Session not found: start a new one".into())
            );
        }
        assert!(two.seen().is_empty());
        assert_eq!(
            two.place("/mcp", "owner-token")?,
            two.name,
            "the same sign-in starts anew there"
        );
        assert_eq!(
            one.send("DELETE", "/mcp", "owner-token", &listen, "")?
                .status,
            200
        );
        Ok(())
    }),
    (
        "an open request ends soon after the person loses access",
        || {
            let stream = r#"{"id": 7, "method": "stream"}"#;
            let slow = r#"{"id": 8, "method": "wait"}"#;
            let one = |label: &str, event: fn(&Machine), method: &str, body: &str| -> Check {
                let one = Machine::new()?;
                let session = one.post("/mcp/computer", "owner-token", &[])?;
                let session = [("Mcp-Session-Id", session.header("mcp-session-id"))];
                one.seen();
                let request = one.open(method, "/mcp/computer", "owner-token", &session, body)?;
                let began;
                if body == slow {
                    until("the call arrives", 10, || {
                        !one.seen.lock().unwrap().is_empty()
                    })?;
                    event(&one);
                    began = Instant::now();
                    assert_eq!(read_answer(request, method)?.status, 401, "{label}");
                } else {
                    let mut request = BufReader::new(request);
                    first_event(&mut request)?;
                    event(&one);
                    began = Instant::now();
                    request.read_to_end(&mut Vec::new())?;
                }
                let took = began.elapsed();
                assert!(
                    took < SOON + Duration::from_millis(500),
                    "{label} {method}: {took:?}"
                );
                if method == "POST" {
                    // The server hears of it after the person's stream has ended.
                    ms(1000);
                    let told = one.seen();
                    let told = told
                        .iter()
                        .filter(|asked| asked.body.contains("notifications/cancelled"));
                    let told: Vec<Value> = told
                        .map(|asked| serde_json::from_str(&asked.body).unwrap())
                        .collect();
                    let id = &serde_json::from_str::<Value>(body)?["id"];
                    assert!(
                        told.len() == 1 && told[0]["params"]["requestId"] == *id,
                        "{label}: {told:?}"
                    );
                }
                Ok(())
            };
            for (method, body) in [("GET", ""), ("POST", stream), ("POST", slow)] {
                thread::scope(|scope| {
                    let run = |(label, event)| one(label, event, method, body).unwrap();
                    let runs = LOSSES.iter().map(|row| scope.spawn(move || run(*row)));
                    let runs: Vec<_> = runs.collect();
                    assert!(
                        runs.into_iter().all(|run| run.join().is_ok()),
                        "{method} {body}"
                    );
                });
            }
            Ok(())
        },
    ),
    (
        "an upload is served whole, or refused once the person loses access",
        || {
            let one = Machine::new()?;
            let call = br#"{"id": 7, "method": "tools/call"}"#;
            let slow: Vec<&[u8]> = call.chunks(3).collect(); // five seconds
            let (status, _, reached) = upload(&one, &slow, call.len(), |_| ())?;
            assert_eq!((status, reached), (200, 1));
            // Two pieces are over before the watch looks, so access is asked for again right before the request goes on.
            let quick: Vec<&[u8]> = vec![&call[..9], &call[9..]];
            for pieces in [slow, quick] {
                for (label, event) in [LOSSES[0], LOSSES[3]] {
                    *one.sign_in.lock().unwrap() = SignIn::shipped();
                    let (status, took, reached) = upload(&one, &pieces, call.len(), event)?;
                    let label = format!("{label}, {} pieces", pieces.len());
                    assert_eq!((status, reached), (401, 0), "{label}");
                    assert!(took < SOON.as_secs_f64(), "{label}: {took}");
                }
            }
            Ok(())
        },
    ),
    ("an upload that stalls or is too long is ended", || {
        let one = Machine::new()?;
        let (status, took, reached) = upload(&one, &[br#"{"id": 7,"#], 40, |_| ())?;
        assert_eq!((status, reached), (408, 0));
        assert!(took < 12.0, "{took}");
        // The longest request that the MCP SDK takes.
        let longest = vec![b'x'; (4 << 20) + 1];
        for (size, want) in [(4 << 20, (200, 1)), (longest.len(), (413, 0))] {
            let (status, _, reached) = upload(&one, &[&longest[..size]], size, |_| ())?;
            assert_eq!((status, reached), want, "{size}");
        }
        Ok(())
    }),
    ("the log has no credentials", || {
        let mut one = Machine::new()?;
        assert_eq!(one.place("/mcp", "owner-token")?, "one");
        one.computer = None;
        for more in [("X", "y"), ("Host", "wrong"), ("Origin", "null")] {
            let more = [("Cookie", "owner-token"), more];
            one.post("/mcp/computer?token=owner-token", "owner-token", &more)?;
        }
        one.gateway.stop()?;
        lacks(
            &fs::read_to_string(one.dir.path().join("log"))?,
            &["owner-token"],
        )
    }),
    (
        "the shipped unit reads the settings that the sync writes",
        || {
            let service = setting(&["units", "mios-mcp-gateway.service", "Service"]);
            let file = setting(&["mcp", "gateway", "settings"]).as_str().unwrap();
            let start = format!(
                "/usr/libexec/mios/mios-mcp-gateway {}",
                file.replacen("/run", "%t", 1)
            );
            for (key, value) in [
                ("ExecStart", &*start),
                ("DynamicUser", "yes"),
                ("IPAddressDeny", "any"),
                ("IPAddressAllow", "localhost"),
            ] {
                assert_eq!(service[key].as_str(), Some(value), "{key}");
            }
            Ok(())
        },
    ),
    (
        "one login at the real Portal covers both services, and no token works elsewhere",
        || {
            if run("python3")
                .args(["-c", "import fastapi, uvicorn"])
                .done()?
                .code
                != 0
            {
                return skip("needs the interpreter of agent-pipe");
            }
            let log = tempfile::NamedTempFile::new()?;
            let mut portal = Command::new("python3");
            portal
                .args(["-c", LIVE_PORTAL])
                .current_dir(repo().join("usr/lib/mios/agent-pipe"));
            portal
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .env("PYTHONPATH", ".");
            portal
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(log.reopen()?);
            let mut portal = Program(portal.spawn()?);
            let told = BufReader::new(portal.0.stdout.take().unwrap()).lines();
            let ports = told
                .map_while(Result::ok)
                .find_map(|row| Some(row.strip_prefix("LIVE ")?.to_owned()));
            let ports = ports.ok_or_else(|| fs::read_to_string(log.path()).unwrap())?;
            let (local, tailnet) = ports.split_once(' ').unwrap();
            let (local, tailnet): (u16, u16) = (local.parse()?, tailnet.parse()?);
            let folder = tempfile::tempdir()?;
            let routes = sync(folder.path(), "portal", &[("portal_tailnet", tailnet)], &[])?;
            assert_eq!(
                routed(&routes, "/portal/login"),
                (tailnet, "/portal/login".into())
            );

            let machine = |name| Machine::named(name, "ai", None, &[("agent_pipe", local)], &[]);
            let (one, two) = (machine("one")?, machine("two")?);
            let mut device = Device {
                portal: tailnet,
                cookies: HashMap::new(),
                pages: Vec::new(),
            };
            let mut tokens = HashMap::new();
            for (path, machine) in [("/mcp", &one), ("/mcp/computer", &one), ("/mcp", &two)] {
                // The second machine takes the token of the first.
                let token = match tokens.get(path) {
                    Some(token) => String::clone(token),
                    None => device.token(&machine.post(path, "", &[])?, machine)?,
                };
                assert_eq!(machine.place(path, &token)?, machine.name, "{path}");
                tokens.insert(path, token);
            }
            // One login, and one question for each service.
            assert_eq!(device.pages, [(303, "/login".into()), (200, String::new())]);
            for path in tokens.keys() {
                for (other, token) in &tokens {
                    assert_eq!(
                        two.status(path, token) == 401,
                        path != other,
                        "{path} with the token of {other}"
                    );
                }
            }
            let own = device.cookies["__Host-mios_portal"].clone();
            let cookie = format!("__Host-mios_portal={own}");
            assert_eq!(two.post("/mcp", "", &[("Cookie", &cookie)])?.status, 401);
            assert_eq!(
                two.status("/mcp", &own),
                401,
                "the Portal's session as a token"
            );
            let token = &tokens["/mcp/computer"];
            let (host, bearer) = (format!("portal.{SUFFIX}"), format!("Bearer {token}"));
            let headers = [
                ("Host", &*host),
                ("X-Forwarded-Proto", "https"),
                ("Authorization", &bearer),
            ];
            assert_eq!(ask(tailnet, "GET", "/v1", &headers, "")?.status, 401);

            let mut stream = BufReader::new(two.open("GET", "/mcp/computer", token, &[], "")?);
            first_event(&mut stream)?;
            let mut statements = portal.0.stdin.take().unwrap();
            writeln!(
                statements,
                "UPDATE account SET enabled = 0 WHERE name = 'owner'"
            )?;
            let began = Instant::now();
            stream.read_to_end(&mut Vec::new())?;
            assert!(
                began.elapsed() < SOON,
                "the database switched the person off"
            );
            Ok(())
        },
    ),
    (
        "remote control of the agents asks the Portal and its own list of people",
        || {
            let mut remote = Remote::new(home!())?;
            let status = |port: u16, token: &str, more: Rows| {
                let own = [("Authorization", token)];
                let own = if token.is_empty() { &[][..] } else { &own };
                ask(port, "POST", "/mcp/agents", &[own, more].concat(), "")
                    .unwrap()
                    .status
            };
            let (_server, port) = remote.start()?;
            for (token, more, want) in [
                ("", &[][..], 401),
                ("", FORGED, 401),
                ("Bearer fixture-invalid", &[], 401),
                ("Bearer fixture-other", FORGED, 403),
            ] {
                assert_eq!(status(port, token, more), want, "{token} {more:?}");
            }
            remote.settings["remote"]["enabled"] = false.into();
            let (_other, port) = remote.start()?;
            assert_eq!(status(port, "Bearer fixture-owner", &[]), 403);
            Ok(())
        },
    ),
    (
        "remote control has its own few tools and reaches only the named lane and its head",
        || {
            let remote = Remote::new(home!())?;
            let (_server, port) = remote.start()?;
            let client = remote.client(port)?;
            let sorted = |mut names: Vec<String>| {
                names.sort();
                names
            };
            let shipped = setting(&["mcp", "agents", "remote", "tools"])
                .clone()
                .try_into()?;
            assert_eq!(sorted(client.tools()?), sorted(shipped));
            assert!(
                client
                    .call("execute_command", json!({"command": "true"}))?
                    .error
            );
            let task =
                json!({"lane": "one", "text": "fixture task", "request_id": "fixture-request"});
            client.call("lane_send", task)?.good()?;
            let asked = remote.asked.lock().unwrap();
            let only = format!("/portal/session?host={HOST}/mcp/agents");
            assert!(
                !asked.is_empty() && asked.iter().all(|path| *path == only),
                "{asked:?}"
            );
            let inbox = |agent: &str| -> Res<Vec<Value>> {
                let got = remote.relay(json!({"action": "receive", "agent_id": agent}))?;
                Ok(got["messages"].as_array().unwrap().clone())
            };
            let lane = inbox("test-one")?;
            assert_eq!(
                (
                    lane.len(),
                    inbox("test-two")?.len(),
                    inbox("test-head")?.len()
                ),
                (1, 0, 1)
            );
            assert_eq!(lane[0]["authorization"], "remote-policy");
            let letter: Value = serde_json::from_str(lane[0]["message"].as_str().unwrap())?;
            assert_eq!(
                (&letter["text"], &letter["agent_id"]),
                (&json!("fixture task"), &json!("test-one"))
            );
            Ok(())
        },
    ),
];
