// AI-hint: Tests of the settings page, its server, the settings history and the shell profile, as one table of cases.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml, usr/share/mios/configurator/mios.html, usr/libexec/mios/config-history.py, etc/profile.d/50-mios.sh
use crate::support::*;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

type Outcome<T> = Result<T, Box<dyn Error>>;

fn json_of(text: &str) -> Outcome<Value> {
    Ok(serde_json::from_str(text)?)
}
fn toml_of(text: &str) -> Outcome<Value> {
    Ok(serde_json::to_value(text.parse::<toml::Table>()?)?)
}

// The settings server, on a free port of this machine and settings files of its own.

const TOKEN: &str = "cfg-test-session";
const LOGIN: &str = "Authorization: Bearer cfg-test-session";
const MARK: &str = "<redacted>";
const HOST_SECRET: &str = "host-tier-cookie-secret";
const USER_TIER: &str = r#"[portal]
password = "user-tier-portal-pw"
[ai]
api_key = "user-tier-api-key"
[git]
user_name = "user-tier-git-user"
github_token = "user-tier-gh-token"
"#;
const USER_SECRETS: [(&str, &str, &str); 3] = [
    ("portal", "password", "user-tier-portal-pw"),
    ("ai", "api_key", "user-tier-api-key"),
    ("git", "github_token", "user-tier-gh-token"),
];

struct Server {
    child: Child,
    port: u16,
    dir: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().ok();
    }
}
/// Status, headers in lower case, body.
type Reply = (u16, String, String);

/// The miosd built from this checkout; an installed one proves nothing about it.
fn built_miosd() -> Outcome<PathBuf> {
    let var = |name| std::env::var_os(name).map(PathBuf::from);
    let target = repo().join("src/mios-rs/target");
    let mut bins = vec![target.join("release/miosd"), target.join("debug/miosd")];
    bins.extend(var("MIOS_NATIVE_BIN_DIR").map(|dir| dir.join("miosd")));
    bins.extend(var("MIOS_MIOSD_BIN"));
    let bin = bins.into_iter().rev();
    let bin = bin
        .filter(|bin| !bin.starts_with("/usr"))
        .find(|bin| bin.is_file());
    bin.ok_or_else(|| "miosd is not built: cd src/mios-rs && cargo build -p miosd".into())
}

/// The settings files a program reads: the shipped file, and host and user files in `dir`.
fn tiers(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("MIOS_HOST_TOML", dir.join("host.toml")),
        ("MIOS_HOST_TOML_D", dir.join("host.d")),
        ("MIOS_USER_TOML", dir.join("user.toml")),
        ("MIOS_USER_TOML_D", dir.join("user.d")),
    ]
}

impl Server {
    fn start() -> Outcome<Server> {
        let (root, dir) = (repo().canonicalize()?, tempfile::tempdir()?);
        let at = |name: &str| dir.path().join(name);
        let host = format!("[portal]\nsecret = \"{HOST_SECRET}\"\n");
        write(&at("host.toml"), &host);
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let html = root.join("usr/share/mios/configurator/mios.html");
        let log = fs::File::create(at("log"))?;
        let mut command = Command::new(built_miosd()?);
        command.args(["config-server", "--port", &port.to_string()]);
        command.env_clear().envs(tiers(dir.path()));
        command.envs(["HOME", "XDG_RUNTIME_DIR"].map(|name| (name, dir.path())));
        command.envs([("MIOS_ROOT", root), ("MIOS_CONFIGURATOR_HTML", html)]);
        command.env("MIOS_PORTAL_SESSION_TOKEN", TOKEN);
        command.current_dir(repo());
        command.stdin(Stdio::null()).stdout(log.try_clone()?);
        let child = command.stderr(log).spawn()?;
        let server = Server { child, port, dir };
        for _ in 0..900 {
            if let Ok((status, _, body)) = server.call("GET", "/health", &[], "") {
                assert_eq!(status, 200);
                has(&body, &[r#""status":"ok""#, "miosd-config-server"])?;
                return Ok(server);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let log = fs::read_to_string(server.dir.path().join("log"))?;
        Err(format!("no answer: {log}").into())
    }
    fn call(&self, method: &str, path: &str, headers: &[&str], body: &str) -> Outcome<Reply> {
        let mut to = TcpStream::connect(("127.0.0.1", self.port))?;
        to.set_read_timeout(Some(Duration::from_secs(120)))?;
        let extra: String = headers.iter().map(|h| format!("{h}\r\n")).collect();
        let length = body.len();
        let head = format!("Host: {}\r\nContent-Length: {length}", &self.own()[7..]);
        write!(
            to,
            "{method} {path} HTTP/1.1\r\n{head}\r\n{extra}\r\n{body}"
        )?;
        let mut all = String::new();
        to.read_to_string(&mut all)?;
        let (head, body) = all.split_once("\r\n\r\n").ok_or("no HTTP answer")?;
        let status = head.split(' ').nth(1).ok_or("no status")?.parse()?;
        Ok((status, head.to_lowercase(), body.into()))
    }
    fn own(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn get(&self) -> Outcome<String> {
        let (status, _, body) = self.call("GET", "/portal/config", &[LOGIN], "")?;
        assert_eq!(status, 200);
        Ok(body)
    }
    fn save(&self, text: &str, origin: &str, login: &str) -> Outcome<Reply> {
        let origin = format!("Origin: {origin}");
        let headers = ["Content-Type: application/json", &origin, login];
        let body = json!({ "toml": text }).to_string();
        self.call("POST", "/portal/config", &headers, &body)
    }
    fn user(&self) -> PathBuf {
        self.dir.path().join("user.toml")
    }
}

fn server_pages_and_refusals() -> Check {
    let server = Server::start()?;
    let page = format!("/configure?token={TOKEN}");
    for (method, path, status, head, body) in [
        ("HEAD", "/health", 200, "", ""),
        ("GET", "/", 302, "location: /configure", ""),
        ("GET", "/configure", 403, "", ""),
        ("GET", "/portal/config", 403, "", ""),
        ("HEAD", "/portal/config", 403, "", ""),
        ("GET", &page, 200, "set-cookie: mios_portal=", "<!DOCTYPE"),
    ] {
        let got = server.call(method, path, &[], "")?;
        assert_eq!(got.0, status, "{method} {path}");
        has(&got.1, &[head])?;
        has(&got.2, &[body])?;
        assert!(path == page || !got.2.contains("[identity]"), "{path}");
    }

    write(&server.user(), USER_TIER);
    let (served, own) = (server.get()?, server.own());
    for (text, origin, login, status) in [
        ("[broken\nx = 1\n", &own[..], LOGIN, 422),
        (&served, "http://evil.example", LOGIN, 403),
        (&served, &own, "X-None: 1", 403),
    ] {
        let got = server.save(text, origin, login)?;
        assert_eq!(got.0, status, "{origin} {login}: {}", got.2);
        assert_eq!(fs::read_to_string(server.user())?, USER_TIER);
    }
    Ok(())
}

/// The whole shipped file goes out and comes back; only edits are stored, and no secret moves or is lost.
fn server_saves_only_edits() -> Check {
    let server = Server::start()?;
    let save = |text: &str| -> Outcome<(Value, String)> {
        let (status, _, body) = server.save(text, &server.own(), LOGIN)?;
        assert_eq!(status, 200, "{body}");
        Ok((json_of(&body)?, fs::read_to_string(server.user())?))
    };
    let served = server.get()?;
    has(&served, &["[identity]", MARK])?;
    lacks(&served, &[HOST_SECRET])?;
    let (said, stored) = save(&served)?;
    assert_eq!((&said["bytes"], &stored[..]), (&json!(0), ""));

    write(&server.user(), USER_TIER);
    let ttl = setting(&["portal", "session_ttl"]).as_integer().unwrap() + 1;
    // An edit beside a secret stores the whole table. Files in user.d outrank the user file and stay out of it.
    let above = "[portal]\npassword = \"user-d-pw\"\nsecret = \"user-d-cookie\"\n";
    for (user_d, edits) in [
        (
            "",
            &[("identity", "username", toml::Value::from("test-operator"))][..],
        ),
        (
            "",
            &[
                ("portal", "session_ttl", ttl.into()),
                ("git", "user_name", "edited-git-user".into()),
            ],
        ),
        (above, &[("portal", "session_ttl", (ttl + 1).into())]),
    ] {
        write(&server.dir.path().join("user.d/20-own.toml"), user_d);
        let served = server.get()?;
        lacks(&served, &USER_SECRETS.map(|secret| secret.2))?;
        let mut edited: toml::Value = served.parse()?;
        for (table, key, value) in edits {
            edited[table][key] = value.clone();
        }
        let (_, text) = save(&toml::to_string(&edited)?)?;
        lacks(&text, &[MARK, HOST_SECRET, "user-d-", "[ports"])?;
        let stored: toml::Value = text.parse()?;
        for (table, key, value) in edits {
            assert_eq!(&stored[table][key], value, "{text}");
        }
        for (table, key, secret) in USER_SECRETS {
            assert_eq!(stored[table][key].as_str(), Some(secret), "{text}");
        }
    }
    Ok(())
}

/// Adds the paths of the hidden values.
fn hidden(value: &Value, at: &str, out: &mut BTreeSet<String>) {
    if value == MARK {
        out.insert(at.into());
    }
    for (key, value) in value.as_object().into_iter().flatten() {
        hidden(value, &format!("{at}.{key}"), out);
    }
    for (key, value) in value.as_array().into_iter().flatten().enumerate() {
        hidden(value, &format!("{at}.{key}"), out);
    }
}

fn both_servers_hide_the_same() -> Check {
    if run("python3").args(["-c", "import tomllib"]).done()?.code != 0 {
        return skip("python3 with tomllib is missing");
    }
    let server = Server::start()?;
    write(&server.user(), USER_TIER);
    let code = "import sys; sys.path[:0] = ['usr/lib/mios/agent-pipe', 'usr/lib/mios']; import mios_toml\n\
        from mios_pipe.kernel.config import redact_secrets, to_toml\n\
        print(to_toml(redact_secrets(mios_toml.load_merged())))";
    let mut pipe = run("python3").args(["-B", "-c", code]);
    for (name, path) in tiers(server.dir.path()) {
        pipe = pipe.env(name, path);
    }
    let usr = repo().join("usr");
    pipe = pipe.env("MIOS_VENDOR_TOML", usr.join("share/mios/mios.toml"));
    pipe = pipe.env("MIOS_VENDOR_TOML_D", usr.join("lib/mios/mios.d"));
    pipe = pipe.env("MIOS_RESOLVER_NATIVE", "0");
    let pipe = toml_of(&pipe.env("MIOS_DB_AUTHORITATIVE", "0").ok()?)?;
    let (mut native, mut piped) = (BTreeSet::new(), BTreeSet::new());
    hidden(&toml_of(&server.get()?)?, "", &mut native);
    hidden(&pipe, "", &mut piped);
    let differ: Vec<_> = native.symmetric_difference(&piped).collect();
    assert!(differ.is_empty(), "hidden by one server only: {differ:?}");
    for path in [".portal.password", ".portal.secret", ".git.github_token"] {
        assert!(native.contains(path), "{path} is shown");
    }
    Ok(())
}

// The settings page: its own TypeScript, run by node on the shipped settings.

const PAGE: &str = "
import { readFileSync } from 'node:fs';
const at = process.cwd(), ts = at + '/usr/lib/mios/ts/portal/';
const toml = await import(ts + 'toml.ts'), settings = await import(ts + 'settings.ts');
const shipped = readFileSync(at + '/usr/share/mios/mios.toml', 'utf8'), P = settings.splitPath;
const m = settings.makeModel(shipped, toml.parseToml(shipped), null);
const group = (id) => settings.settingsPage(m, '#', id, '', -1);
console.log(JSON.stringify({
  levels: ['uki.cmdline', 'mons', 'identity.hostname'].map((p) => settings.levelOf(m, P(p))),
  tiers: ['ports.searxng', 'colors.bg', 'portsfoo.x'].map((p) => settings.tierOf(m, P(p))),
  protection: group('protection'), look: group('look'), same: toml.editToml(shipped, []) === shipped,
  edited: toml.editToml(shipped, [{ path: ['ports', 'searxng'], value: new toml.TomlNum('8801') }]),
}));";

fn page_folds_and_saves() -> Check {
    if !installed("node") {
        return skip("node is missing");
    }
    let node = run("node").args(["--no-warnings", "--experimental-strip-types"]);
    let node = node.args(["--input-type=module", "-e", PAGE]).limit(120);
    let got = json_of(&node.ok()?)?;
    let said = |key: &str| got[key].as_str().unwrap();
    assert_eq!(got["levels"], json!(["admin", "extras", "common"]));
    assert_eq!(got["tiers"], json!(["host", "user", "user"]));
    // Common tables stand open above the fold, admin tables inside it.
    let folds = said("protection").split_once("Admin settings");
    let (open, folded) = folds.ok_or("no admin fold")?;
    has(open, &["Security"])?;
    lacks(open, &["uki"])?;
    has(folded, &["uki"])?;
    assert!(open.rfind("<details") > open.rfind("</details"), "no fold");
    has(said("look"), &["Extras"])?;
    lacks(said("look"), &["Admin settings"])?;

    // A save changes the edited key and nothing else.
    assert_eq!(got["same"], true);
    let mut wanted = settings().clone();
    wanted["ports"]["searxng"] = 8801.into();
    assert!(wanted != *settings() && said("edited").parse::<toml::Table>()? == wanted);
    Ok(())
}

/// What is wrong with the levels and places that [settings_page] gives the settings.
fn page_problems(page: &Value) -> Vec<String> {
    let list = |table: &str, key: &str| -> Vec<&str> {
        let list = page[table][key].as_array().into_iter().flatten();
        list.filter_map(Value::as_str).collect()
    };
    let first = |path: &str| path.split('.').next().unwrap().to_owned();
    let (admin, extras) = (list("levels", "admin"), list("levels", "extras"));
    let mut out = Vec::new();
    for path in admin.iter().chain(&extras) {
        if !settings().get(&first(path)).is_some_and(|t| t.is_table()) {
            out.push(format!("{path} is not a table"));
        }
    }
    let both = admin.iter().filter(|path| extras.contains(path));
    out.extend(both.map(|path| format!("{path} is both admin and extras")));
    let host = list("tiers", "host").into_iter();
    let shipped =
        host.filter(|p| p.starts_with("/usr") || ["usr", "vendor"].contains(&&first(p)[..]));
    out.extend(shipped.map(|path| format!("{path} writes the shipped file")));
    let places = page["tiers"].as_object().into_iter().flatten();
    let other = places.filter(|place| place.0 != "host");
    out.extend(other.map(|place| format!("{} is no place to save", place.0)));
    out
}

fn page_declaration() -> Check {
    let page = serde_json::to_value(setting(&["settings_page"]))?;
    assert_eq!(page_problems(&page), [""; 0]);
    for list in ["/levels/admin", "/levels/extras", "/tiers/host"] {
        let list = page.pointer(list).and_then(Value::as_array).unwrap();
        assert!(!list.is_empty());
    }
    let both = "levels = { admin = ['ports'], extras = ['ports'] }";
    for (page, wanted) in [
        ("levels.admin = ['none.x']", "none.x is not a table"),
        ("levels.extras = ['none']", "none is not a table"),
        (both, "ports is both admin and extras"),
        ("tiers.host = ['/usr/x']", "/usr/x writes the shipped file"),
        (
            "tiers.host = ['vendor.x']",
            "vendor.x writes the shipped file",
        ),
        ("tiers.vendor = ['ports']", "vendor is no place to save"),
    ] {
        assert_eq!(page_problems(&toml_of(page)?), [wanted]);
    }
    Ok(())
}

// The settings history: the real program on a stand-in database driver.

const DATABASE: &str = r#"import json, os
EVENTS, LOG = json.loads(os.environ["EVENTS"]), os.environ["LOG"]
def note(row):
    with open(LOG, "a") as f: f.write(json.dumps(row) + "\n")
class Db:
    def __enter__(s): return s
    def __exit__(s, *a): pass
    def cursor(s): return s
    def commit(s): note(["COMMIT"])
    def execute(s, sql, args=()):
        if sql.startswith("SELECT id, scope"):
            s.rows = [[i, "config_kv", k, o and json.dumps(o), n and json.dumps(n)] for i, k, o, n in EVENTS if i > args[0]]
        else: note([sql.split()[0], *args])
    def fetchall(s): return s.rows
def connect(url): return Db()
"#;

/// What `rollback` printed and what it wrote to the database.
fn rollback(events: &Value, args: &[&str]) -> Outcome<(String, Vec<Value>)> {
    let dir = tempfile::tempdir()?;
    let log = dir.path().join("log");
    write(&dir.path().join("psycopg.py"), DATABASE);
    let program = "usr/libexec/mios/config-history.py";
    let python = run("python3").args(["-B", program, "rollback", "--to-event"]);
    let python = python.args(args).env("PYTHONPATH", dir.path());
    let done = python.env("EVENTS", events.to_string()).env("LOG", &log);
    let done = done.done()?;
    assert_eq!(done.code, 0, "{}", done.err);
    let wrote = fs::read_to_string(log).unwrap_or_default();
    let wrote = wrote.lines().map(json_of).collect::<Outcome<_>>()?;
    Ok((done.out + &done.err, wrote))
}

fn history_rolls_back() -> Check {
    let events = json!([
        [1, "ports.web", null, 80],
        [2, "ports.web", 80, 8080],
        [3, "ports.ssh", null, 22],
        [4, "ports.web", 8080, 9090],
        [5, "ports.ssh", 22, null]
    ]);
    let state_at = |target: u64| {
        let mut state = BTreeMap::new();
        let events = events.as_array().unwrap().iter();
        for event in events.filter(|e| e[0].as_u64() <= Some(target)) {
            let key = event[1].as_str().unwrap().replace('.', " ");
            state.insert(key, event[3].clone());
        }
        state.retain(|_, value| !value.is_null());
        state
    };
    let last = state_at(5);
    assert_ne!(state_at(2), last);
    for target in 0..=5 {
        let mut state = last.clone();
        let (_, wrote) = rollback(&events, &[&target.to_string(), "--apply"])?;
        assert_eq!(wrote.last(), Some(&json!(["COMMIT"])));
        for row in &wrote[..wrote.len() - 1] {
            let key = format!("{} {}", row[1].as_str().unwrap(), row[2].as_str().unwrap());
            if row[0] == "DELETE" {
                state.remove(&key);
            } else {
                state.insert(key, json_of(row[3].as_str().unwrap())?);
            }
        }
        assert_eq!(state, state_at(target), "back to event {target}");
    }
    let (said, wrote) = rollback(&events, &["2"])?;
    has(&said, &["2 key(s) would be restored (dry run)"])?;
    has(&said, &["set ports.web", "delete ports.ssh"])?;
    assert!(wrote.is_empty(), "a dry run wrote {wrote:?}");
    Ok(())
}

fn history_keeps_secrets_out() -> Check {
    let (hidden, secret) = ("[REDACTED_SECRET]", "sentinel-7b2e4d9a");
    let events = json!([
        [1, "portal.password", hidden, secret],
        [2, "ports.web", 80, 8080],
        [3, "auth.token", format!("MIOS_TOKEN={hidden}"), secret],
        [4, "auth.nested", { "list": [hidden] }, secret]
    ]);
    let (said, wrote) = rollback(&events, &["0", "--apply"])?;
    has(&said, &["1 key(s) restored; 3 redacted", "set ports.web"])?;
    lacks(&said, &[secret, hidden])?;
    let set = json!(["INSERT", "ports", "web", "80"]);
    assert_eq!(wrote, [set, json!(["COMMIT"])]);
    Ok(())
}

// The shell profile, with every MiOS and system helper it may call missing.

const PROFILE: &str = "etc/profile.d/50-mios.sh";
const NO_MOTD: [&str; 2] = ["MIOS_SKIP_MOTD=1", "MIOS_THEME_PROJECTED=1"];

/// Sources a profile text in `shell`, then runs `probe`; gives the exit code and what was said on stderr.
fn profile(script: &str, shell: &[&str], env: &[&str], probe: &str) -> Outcome<(i32, String)> {
    let dir = tempfile::tempdir()?;
    let mut script = script.to_owned();
    for path in "/etc/mios /usr/lib/mios /usr/share/mios /usr/libexec/mios /usr/libexec/grepconf.sh /etc/DIR_COLORS \
        /etc/wslmotd /usr/local/bin/enterns /usr/bin/mios-toml-get"
        .split_whitespace()
    {
        script = script.replace(path, &format!("{}/no{path}", dir.path().display()));
    }
    let file = dir.path().join("50-mios.sh");
    write(&file, &script);
    // setsid: an interactive shell must not take over the terminal of whoever runs the tests.
    let done = run("setsid")
        .args(["-w", "/usr/bin/env", "-u", "LC_ALL", "TERM=xterm-256color"])
        .args(env)
        .args(shell)
        .args([format!(". '{}'\n{probe}", file.display())])
        .done()?;
    let terminal = Regex::new("(?m)^.*(terminal process group|no job control).*\n?")?;
    Ok((done.code, terminal.replace_all(&done.err, "").into_owned()))
}
const BASH: [&str; 3] = ["/usr/bin/bash", "--norc", "--noprofile"];
fn bash(flags: &'static str) -> Vec<&'static str> {
    [&BASH[..], &[flags]].concat()
}
/// The profile with one guard taken out.
fn unguarded(from: &str, to: &str) -> Outcome<String> {
    let whole = text(PROFILE);
    has(whole, &[from])?;
    Ok(whole.replace(from, to))
}

fn profile_gateway_model() -> Check {
    let is = |model: &str| format!("[ \"$MIOS_AI_GATEWAY_MODEL\" = {model} ]");
    let (whole, unset) = (text(PROFILE), "[ ! -v MIOS_AI_GATEWAY_MODEL ]".to_owned());
    let agent = "MIOS_AI_AGENT_MODEL=agent-8b";
    let fallback = unguarded(
        "${MIOS_AI_GATEWAY_MODEL:-${MIOS_AI_AGENT_MODEL:-}}",
        "$MIOS_AI_GATEWAY_MODEL",
    )?;
    let empty = unguarded(
        "else unset MIOS_AI_GATEWAY_MODEL; fi",
        "else export MIOS_AI_GATEWAY_MODEL=; fi",
    )?;
    for (script, env, probe, good) in [
        (whole, &[agent][..], is("agent-8b"), true),
        (
            whole,
            &[agent, "MIOS_AI_GATEWAY_MODEL=own"],
            is("own"),
            true,
        ),
        (whole, &[], unset.clone(), true),
        (&fallback, &[agent], is("agent-8b"), false),
        (&empty, &[], unset, false),
    ] {
        let env = [&NO_MOTD[..], env].concat();
        let (code, said) = profile(script, &bash("-ic"), &env, &probe)?;
        assert_eq!(code == 0, good, "{env:?} {probe}: {said}");
    }
    Ok(())
}

fn profile_drops_recursive_names() -> Check {
    let env = [
        "MIOS_IDENTITY_ROLE=operator",
        "MIOS_ENV_CUSTOM=explicit value",
        "MIOS_CUSTOM=another explicit value",
        "MIOS_ENV_MIOS_IDENTITY_ROLE=obsolete",
        "MIOS_ENV_MIOS_ENV_MIOS_IDENTITY_ROLE=recursive obsolete",
    ];
    let probe = "[[ $MIOS_IDENTITY_ROLE == operator && $MIOS_ENV_CUSTOM == 'explicit value' && \
        $MIOS_CUSTOM == 'another explicit value' && -z \"${!MIOS_ENV_MIOS_@}\" ]]";
    let first = text(PROFILE).split("# =====").next().unwrap();
    assert_eq!(profile(first, &bash("-ic"), &env, probe)?.0, 0);
    assert_ne!(profile(":", &bash("-ic"), &env, probe)?.0, 0);
    Ok(())
}

/// Every shell, with and without PATH, `set -u`, a terminal multiplexer: no error and not a word on stderr.
fn profile_is_quiet_everywhere() -> Check {
    let whole = text(PROFILE);
    let quiet = |shell: &[&str], env: &[&str]| -> Check {
        let (code, said) = profile(whole, shell, env, "")?;
        assert!(
            code == 0 && said.is_empty(),
            "{shell:?} {env:?}: exit {code}: {said}"
        );
        Ok(())
    };
    quiet(&bash("-ic"), &[])?;
    quiet(&bash("-ic"), &["TMUX=/tmp/missing-tmux-sock,1,0"])?;
    quiet(&bash("-c"), &[])?;
    // On MiOS sh is bash in POSIX mode.
    let mut shells = ["-uc", "-iuc", "-c", "-ic"].map(bash).to_vec();
    shells.push(vec!["/usr/bin/bash", "--posix", "-uc"]);
    if Path::new("/usr/bin/zsh").exists() {
        shells.push(vec!["/usr/bin/zsh", "-uc"]);
    }
    for shell in &shells {
        for path in ["PATH=/usr/bin:/bin", "PATH="] {
            quiet(shell, &[&NO_MOTD[..], &[path]].concat())?;
        }
    }

    // Without its guard each of these is heard.
    let grep = "[ -x /usr/libexec/grepconf.sh ] || return 0\n";
    let debug = "if [ -z \"${DEBUGINFOD_URLS:-}\" ]";
    let tr = "if command -v tr >/dev/null 2>&1; then";
    for (from, to, flags, path, why) in [
        (
            grep,
            "",
            "-ic",
            "/usr/bin:/bin",
            "grepconf.sh: No such file",
        ),
        (
            debug,
            "if [ -z $DEBUGINFOD_URLS ]",
            "-uc",
            "/usr/bin:/bin",
            "unbound variable",
        ),
        (tr, "if :; then", "-c", "", "tr: "),
    ] {
        let path = format!("PATH={path}");
        let env = [&NO_MOTD[..], &[&path]].concat();
        let (_, said) = profile(&unguarded(from, to)?, &bash(flags), &env, "")?;
        has(&said, &[why])?;
    }
    Ok(())
}

// Settings and files that other parts count on.

fn shipped_settings_are_whole() -> Check {
    assert!(text("usr/share/mios/mios.toml").len() > 850_000 && settings().len() > 20);
    let tables =
        "migration security.privileged_units security.licensing autounattend vm.looking_glass \
        windows.xbox desktop.mobile";
    for path in tables.split(' ') {
        let table = setting(&path.split('.').collect::<Vec<_>>());
        assert!(table.is_table(), "{path}");
    }
    let glass = setting(&["desktop", "hyprland", "hyprglass", "presets", "mios"]);
    assert!(glass.get("blur_strength").is_some());
    let user = setting(&["identity", "username"]).as_str().unwrap();
    assert!(["user", "mios"].contains(&user), "{user}");
    let toggles = setting(&["windows", "xbox", "xbox", "feature_overrides"]);
    let toggles = toggles.as_table().unwrap();
    assert!(toggles.len() >= 153 && toggles.values().all(|t| t["id"].is_integer()));
    Ok(())
}

/// The programs that build the Windows machine accept the shipped settings.
fn windows_machine_renders() -> Check {
    let home = tempfile::tempdir()?;
    let check = || {
        let check = native("mios-install").args(["run", "render_spec.py", "--check"]);
        check.env("MIOS_ROOT", repo()).env("HOME", home.path())
    };
    check().refused("no operator SSH public key")?;
    let key = format!(
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI{} test\n",
        "A".repeat(43)
    );
    write(&home.path().join(".ssh/id_ed25519.pub"), &key);
    let done = check().done()?;
    assert_eq!(done.code, 0, "{}", done.err);
    has(&done.err, &["render_spec: ok ("])?;
    let shared = miosd("setup-looking-glass.py").args(["--generate"]).ok()?;
    let size = "<size unit=\"M\">128</size>";
    has(&shared, &["<shmem name=\"looking-glass\">", size])
}

fn manual_lists_every_chapter() -> Check {
    let index = text("usr/share/doc/mios/manual.md");
    let chapters = files(r"^usr/share/doc/mios/manual/ch\d+-.*\.md$");
    let glass = "usr/share/doc/mios/manual/ch89-glass-desktop-and-session-resilience.md";
    assert!(chapters.contains(&glass));
    let sections = (1..=7).map(|n| format!("89.{n}"));
    assert!(sections
        .into_iter()
        .all(|title| text(glass).contains(&title)));
    has(text(glass), &["AI-hint:"])?;
    let names = chapters.iter().map(|path| path.rsplit('/').next().unwrap());
    has(index, &names.collect::<Vec<_>>())
}

/// `for x in "$list"` runs once with the whole list in it.
fn no_loop_over_a_quoted_list() -> Check {
    let rule = Regex::new(r#"(?m)^[^#\n]*\bfor \w+ in "\$\{?\w+\}?"\s*(;|$)"#)?;
    assert!(rule.is_match("  for repo in \"$repos\"; do"));
    assert!(!rule.is_match("for r in \"${repos[@]}\"; do"));
    let scripts = files(r"\.sh$");
    assert!(scripts.contains(&"usr/libexec/mios/forge-firstboot.sh"));
    let bad: Vec<_> = scripts.iter().filter(|f| rule.is_match(text(f))).collect();
    assert!(bad.is_empty(), "{bad:?}");
    Ok(())
}

const POLICY: &str = "usr/lib/containers/policy.json";
fn image_policy() -> Check {
    let policy = json_of(text(POLICY))?;
    let rule = &policy["transports"]["docker"]["ghcr.io/mios-dev"][0];
    assert_eq!(rule["type"], "sigstoreSigned");
    let keys = rule["keyPaths"].as_array().unwrap();
    let ours = |key: &Value| key.to_string().starts_with("\"/usr/share/pki/containers/");
    assert!(!keys.is_empty() && keys.iter().all(ours), "{keys:?}");
    let phase = text("automation/49-cosign-policy.sh");
    lacks(phase, &["/etc/pki/containers"])?;
    has(phase, &["_src=\"${_src_root}${_dst}\""])?;

    if !installed("skopeo") {
        return skip("skopeo is missing");
    }
    let bad = tempfile::NamedTempFile::new()?;
    let wrong = r#"{"default":[{"type":"insecureAcceptEverything"}]}"#;
    fs::write(bad.path(), wrong)?;
    let copy = |policy: &Path| {
        let skopeo = run("skopeo").args(["--policy".as_ref(), policy.as_os_str()]);
        skopeo.args(["copy", "dir:/nonexistent/probe", "dir:/nonexistent/out"])
    };
    let missing = copy(&repo().join(POLICY)).refused("/nonexistent/probe")?;
    lacks(&missing, &["trust policy"])?;
    copy(bad.path()).refused("trust policy")?;
    Ok(())
}

/// The real function of the font phase: without a verified download the build stops and installs nothing.
fn symbol_font_or_no_image() -> Check {
    let phase = text("automation/56-fonts.sh");
    let start = phase
        .find("_install_nerd_symbols() {")
        .ok_or("no _install_nerd_symbols")?;
    let body = &phase[start..][..phase[start..].find("\n}\n").unwrap() + 3];
    let helpers = text("automation/lib/common.sh").lines();
    let helpers = helpers.filter(|l| l.starts_with("die()") || l.starts_with("log_ts()"));
    let helpers = helpers.collect::<Vec<_>>().join("\n");
    for (mode, good) in [
        ("verified", true),
        ("nodigest", false),
        ("unresolvable", false),
    ] {
        let dir = tempfile::tempdir()?;
        let root = dir.path().display().to_string();
        let body = body
            .replace("/usr/share/fonts/nerd-symbols", &format!("{root}/fonts"))
            .replace("/usr/share/mios/vendored", &format!("{root}/vendored"))
            .replace("/tmp/nerd-symbols.zip", &format!("{root}/nerd.zip"));
        lacks(&body, &["/usr/", "/tmp/nerd"])?;
        let unzip = "#!/bin/sh\n[ \"$(cat \"$3\")\" = font ] && [ \"$4\" = '*.ttf' ] && [ \"$6\" = -d ] && : > \"$7/Symbols.ttf\"\n";
        stand_in(&dir.path().join("bin"), "unzip", unzip);
        let script = format!(
            "set -euo pipefail\nsource automation/lib/upstream-latest.sh\n{helpers}\n\
            mios_log() {{ :; }}; mios_ok() {{ echo \"OK: $*\"; }}; mios_warn() {{ echo \"WARN: $*\" >&2; }}\n\
            mios_record_resolved() {{ echo \"RECORD $*\"; }}\n\
            mios_latest_git_ref() {{ [[ {mode} != unresolvable ]] && echo v9.9.9; }}\n\
            mios_fetch_gh_release_asset() {{ [[ {mode} == verified ]] || return 2; printf font > \"$4\"; echo sha; }}\n\
            {body}_install_nerd_symbols\n"
        );
        let done = run("bash").args(["-c", &script]);
        let done = done.path_first(&dir.path().join("bin")).done()?;
        let font = dir.path().join("fonts/Symbols.ttf").exists();
        assert_eq!(
            (done.code, font),
            (i32::from(!good), good),
            "{mode}: {done:?}"
        );
        if good {
            has(
                &done.out,
                &["OK: Symbols-Only Nerd Font v9.9.9 installed", "RECORD "],
            )?;
        } else {
            has(&done.err, &["ERROR: Symbols-Only Nerd Font not installed"])?;
            lacks(&done.out, &["installed"])?;
        }
    }
    Ok(())
}

/// Git tracks the one tmpfiles file MiOS ships and still ignores any other name there.
fn git_tracks_the_tmpfiles() -> Check {
    for (name, ignored) in [("50-mios.conf", 1), ("zz-not-whitelisted.conf", 0)] {
        let path = format!("usr/lib/tmpfiles.d/{name}");
        let git = run("git").args(["-c", "safe.directory=*", "check-ignore", "-q"]);
        let git = git.args(["--no-index", &path]).done()?;
        assert_eq!(git.code, ignored, "{path}: {}", git.err);
    }
    text("usr/lib/tmpfiles.d/50-mios.conf");
    Ok(())
}

const CASES: &[Case] = &[
    ("server: pages need the session", server_pages_and_refusals),
    ("server: a save stores only edits", server_saves_only_edits),
    (
        "server: both hide the same settings",
        both_servers_hide_the_same,
    ),
    ("page: folds and saves", page_folds_and_saves),
    ("page: its declaration is sound", page_declaration),
    ("history: rolls back to any event", history_rolls_back),
    ("history: keeps secrets out", history_keeps_secrets_out),
    ("profile: gateway model", profile_gateway_model),
    ("profile: recursive names go", profile_drops_recursive_names),
    ("profile: quiet in every shell", profile_is_quiet_everywhere),
    ("tree: settings are whole", shipped_settings_are_whole),
    ("tree: Windows machine renders", windows_machine_renders),
    (
        "tree: manual lists its chapters",
        manual_lists_every_chapter,
    ),
    ("tree: no quoted list loops", no_loop_over_a_quoted_list),
    ("tree: git tracks tmpfiles", git_tracks_the_tmpfiles),
    ("tree: image policy", image_policy),
    ("tree: symbol font or no image", symbol_font_or_no_image),
];
#[test]
fn configurator() {
    table(CASES);
}
