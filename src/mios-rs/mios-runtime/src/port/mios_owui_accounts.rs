// AI-hint: Makes the login database follow the people mios.toml declares and Open WebUI's accounts follow the login database; also turns on Open WebUI's web search through the local SearXNG and clears its stored prompt suggestions.
// AI-related: usr/libexec/mios/mios-owui-accounts, usr/libexec/mios/mios-owui-apply-suggestions, usr/libexec/mios/mios-owui-apply-websearch, usr/libexec/mios/mios-people, src/mios-rs/mios-runtime/src/shared/mios_owui_accounts.rs, src/mios-rs/mios-runtime/src/shared/mios_people.rs
use crate::{
    shared::{
        mios_credentials,
        mios_owui_accounts::{self as accounts, OpenWebUi, Refused},
        mios_people as people,
    },
    support::{at, config, http, quiet_pipe, run, standard_flags, Json, Outcome},
};
use mios_resolver::{emit, layers, names, stack_offset_of};
use std::{collections::BTreeMap, fs, path::Path, time::Duration};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-owui-accounts", accounts_main),
    ("mios-owui-apply-suggestions", suggestions_main),
    ("mios-owui-apply-websearch", websearch_main),
    ("mios-people", people_main),
];

/// The lines to print and the exit status.
type Report = (Vec<String>, i32);

/// Answers --help, --version, -h and anything not in `modes`; None when the call is one of them.
fn usage(program: &str, doc: &str, args: &[String], modes: &[&str]) -> Option<i32> {
    quiet_pipe();
    standard_flags(program, doc, args).or_else(|| match args {
        [] => None,
        [mode] if modes.contains(&mode.as_str()) => None,
        _ => {
            println!("{doc}");
            Some(if args == ["-h"] { 0 } else { 2 })
        }
    })
}

fn print(program: &str, report: Outcome<Report>) -> i32 {
    match report {
        Ok((lines, status)) => {
            println!("{}", lines.join("\n"));
            status
        }
        Err(wrong) => {
            eprintln!("{program}: {wrong}");
            1
        }
    }
}

fn or_nothing(lines: Vec<String>) -> Vec<String> {
    if lines.is_empty() {
        vec!["Nothing to change".into()]
    } else {
        lines
    }
}

// ---------------------------------------------------------------- mios-owui-accounts

const ACCOUNTS_DOC: &str = "Makes Open WebUI's accounts follow the MiOS accounts of this machine.

  mios-owui-accounts            one pass: changes what differs, after a copy of Open WebUI's database
  mios-owui-accounts --check    prints what a pass would change, and changes nothing

Every enabled person in PostgreSQL ([accounts]) and the owner ([identity].username) has an account
<name>@[owui.accounts].email_domain in Open WebUI. Only the owner and the people PostgreSQL makes administrators
(account.is_admin) are administrators there; everybody else gets [owui.accounts].role. An account that is no MiOS
account gets [owui.accounts].others_role and keeps its chats: nothing is deleted. The owner's account from before
([identity].email) becomes the owner's account, with its id and so with its chats.

It signs in to Open WebUI through the trusted header like a person, so Open WebUI's own rules apply to every change.
Run it as root: it reads the header's secret name and copies Open WebUI's database.";

fn accounts_main(args: &[String]) -> i32 {
    let program = "mios-owui-accounts";
    if let Some(status) = usage(program, ACCOUNTS_DOC, args, &["--check"]) {
        return status;
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("{program} reads the secret sign-in header and copies Open WebUI's database: run it with sudo");
        return 1;
    }
    let report = accounts::settings(&accounts::host_config())
        .and_then(|cfg| accounts_pass(&cfg, !args.is_empty(), accounts::people));
    print(program, report)
}

fn accounts_pass(
    cfg: &accounts::Settings,
    check: bool,
    people: impl FnOnce(&accounts::Settings) -> (Vec<accounts::Person>, bool),
) -> Outcome<Report> {
    let only = |line: String, status| Ok((vec![line], status));
    if !cfg.enabled {
        let off = "[owui.accounts].enabled is off: Open WebUI keeps its own accounts";
        return only(off.into(), 0);
    }
    let header = accounts::read_header_name(&cfg.signin_secret);
    if header.is_empty() {
        let secret = &cfg.signin_secret;
        return only(
            format!(
                "No sign-in header in {secret} yet (mios-secret-init makes it): nothing changes"
            ),
            3,
        );
    }
    let (persons, complete) = people(cfg);
    // First, so that a person who was disabled is nobody to mios-owui-signin also while Open WebUI does not answer.
    accounts::write_people_map(&cfg.people_map, &persons, cfg)
        .map_err(|why| format!("{}: {why}", cfg.people_map))?;
    let mut client = OpenWebUi::new(&cfg.url, &header);
    let mut plan = || -> Result<_, Refused> {
        client.ready()?;
        let emails = [
            &*accounts::email_for(&cfg.owner, cfg),
            &cfg.legacy_owner_email,
        ];
        client.sign_in(&emails, &accounts::admins_in(&cfg.database)?)?;
        Ok(accounts::plan(&persons, &client.users()?, cfg, complete))
    };
    let (steps, mut lines) = match plan() {
        Ok(planned) => planned,
        // At boot the timer can come before Open WebUI: the next pass tries again.
        Err(Refused::NotAnswering(why)) => {
            return only(format!("{why}: nothing changes until it answers"), 3)
        }
        Err(Refused::Because(why)) => return only(why, 4),
    };
    if check {
        lines.extend(steps.iter().map(|step| format!("would {step}")));
        return Ok((or_nothing(lines), 0));
    }
    if !steps.is_empty() {
        let copy = accounts::backup(&cfg.database, &cfg.backup_dir, cfg.backups)
            .map_err(|why| format!("no copy in {}: {why}", cfg.backup_dir))?;
        lines.push(format!("copied Open WebUI's database to {copy}"));
    }
    let mut status = 0;
    for step in &steps {
        lines.push(match client.apply(step) {
            Ok(()) => step.to_string(),
            Err(refused) => {
                status = 5;
                refused.to_string()
            }
        });
    }
    match client.keep_defaults(&cfg.default_role) {
        Ok(line) => lines.extend(line),
        Err(refused) => {
            lines.push(refused.to_string());
            status = if status == 0 { 4 } else { status };
        }
    }
    Ok((or_nothing(lines), status))
}

// ---------------------------------------------------------------- mios-people

const PEOPLE_DOC: &str = "Makes the login database of this machine follow the people mios.toml declares.

  mios-people              one pass: changes what differs (mios-people.timer runs it every minute)
  mios-people --check      prints what a pass would change, and changes nothing
  mios-people --validate   only checks the [users.<name>] entries of mios.toml; needs no database (build, overlay)

A person is a [users.<name>] entry of the vendor or host tier, checked against [accounts.people]. The owner is
[identity] and never changes here. A person who is removed, switched off (enabled = false) or not meant for this
machine (machines) is switched off in the login database; a row is never deleted and a user number never changes.
A row mios.toml never declared is never changed (--check names it), nor is an administrator mios.toml did not make.
No password is read or written: a person sets their own (mios-first-password).

Exit status: 0 done (or nothing to do), 4 the login database does not answer or does not know the owner yet,
5 an entry of mios.toml was refused (the others were done), 6 mios.toml cannot say who the people are, 7 the login
database refused the change (nothing of this pass was saved).";

fn people_main(args: &[String]) -> i32 {
    let program = "mios-people";
    if let Some(status) = usage(program, PEOPLE_DOC, args, &["--check", "--validate"]) {
        return status;
    }
    let report = match base_view() {
        Err(wrong) => Ok((
            vec![format!(
                "mios.toml cannot be read ({wrong}): nothing changes"
            )],
            6,
        )),
        Ok(data) if args == ["--validate"] => Ok(validate(&data)),
        Ok(data) => people_pass(&data, !args.is_empty()),
    };
    print(program, report)
}

/// The vendor and host tiers, which only root writes. A layer that is there but cannot be read is an error: without
/// it, the people it declares would be switched off.
fn base_view() -> Outcome<toml::Value> {
    let (vendor, vendor_d, host, host_d, ..) = layers::resolve_tier_dirs(None);
    let entries = [vendor_d, host_d].into_iter().flat_map(fs::read_dir);
    let dropins = entries.flatten().flatten().map(|entry| entry.path());
    let dropins = dropins.filter(|path| {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        name.ends_with(".toml") && !name.starts_with('.')
    });
    for path in [vendor, host].into_iter().chain(dropins) {
        if fs::symlink_metadata(&path).is_ok() && !path.is_file() {
            return Err(format!("{}: not a regular file", path.display()).into());
        }
    }
    let data = mios_resolver::resolve_below_user(None)?;
    if data.as_table().is_none_or(toml::Table::is_empty) {
        return Err("no vendor/host mios.toml layer could be read".into());
    }
    Ok(data)
}

fn refusals(refused: &BTreeMap<String, String>) -> impl Iterator<Item = String> + '_ {
    let line = |(name, why): (&String, &String)| format!("refused [users.{name}]: {why}");
    refused.iter().map(line)
}

fn validate(data: &toml::Value) -> Report {
    let cfg = match people::settings(data) {
        Ok(cfg) => cfg,
        Err(why) => return (vec![why], 6),
    };
    let (declared, refused) = people::declared(data, &cfg);
    let names = |names: &[String]| match names {
        [] => "none".into(),
        names => names.join(", "),
    };
    let line = |p: &people::Person| {
        format!(
            "{}: uid {}, {}administrator, machines {}, os {}, services {}{}",
            p.name,
            p.uid,
            if p.admin { "" } else { "not an " },
            p.machines.join(", "),
            names(&p.os),
            names(&p.services),
            if p.enabled { "" } else { ", switched off" }
        )
    };
    let mut lines: Vec<_> = declared.iter().map(line).collect();
    lines.extend(refusals(&refused));
    if lines.is_empty() {
        lines.push("mios.toml declares no person besides the owner".into());
    }
    (lines, if refused.is_empty() { 0 } else { 5 })
}

fn people_pass(data: &toml::Value, check: bool) -> Outcome<Report> {
    let database = || people::Database::portal(data);
    people_pass_on(data, check, people::this_machine, database)
}

/// One pass for the machine and the login database that are given; neither is asked for when nobody can be known.
fn people_pass_on(
    data: &toml::Value,
    check: bool,
    machine: impl FnOnce() -> String,
    database: impl FnOnce() -> Outcome<people::Database>,
) -> Outcome<Report> {
    let only = |line: &str, status| Ok((vec![line.to_owned()], status));
    let cfg = match people::settings(data) {
        Ok(cfg) => cfg,
        Err(why) => return only(&format!("{why}: nothing changes"), 6),
    };
    let (declared, mut refused) = people::declared(data, &cfg);
    let enabled = declared.iter().filter(|person| person.enabled);
    let (here, unknown) = people::for_machine(enabled, &machine());
    let database = database()?;
    if database.is_copy() {
        return only(
            "This machine holds a copy of the shared login database: the machine in charge writes the people",
            0,
        );
    }
    let Some(rows) = database.read_rows() else {
        return only(
            "The login database does not answer or does not know the owner yet: nothing changes",
            4,
        );
    };
    refused.extend(unknown);
    let (steps, not_placed) = people::plan(&here, &rows, &cfg, &refused);
    refused.extend(not_placed);
    let mut lines: Vec<_> = refusals(&refused).collect();
    let status = if refused.is_empty() { 0 } else { 5 };
    if check {
        lines.extend(people::others(&rows, &cfg, &declared).iter().map(|name| {
            format!("left as it is: {name} (in the login database, not declared in mios.toml and not made from it)")
        }));
        lines.extend(
            steps
                .iter()
                .map(|s| format!("would {}", people::describe(s))),
        );
        return Ok((or_nothing(lines), status));
    }
    if let Err(why) = database.write(people::statements(&steps, &cfg)) {
        lines.push(format!(
            "the login database refused the change ({why}): nothing was saved"
        ));
        return Ok((lines, 7));
    }
    lines.extend(steps.iter().map(people::describe));
    Ok((or_nothing(lines), status))
}

// ---------------------------------------------------------------- mios-owui-apply-websearch

/// No error text below repeats what a server or a dependency said: that may hold a credential.
fn websearch_main(_: &[String]) -> i32 {
    let configure = || -> Outcome<Vec<String>> {
        let (base, session) = accounts::admin_session(password_sign_in)?;
        let token = session.get("token").and_then(Json::as_str);
        let token = token.filter(|token| !token.is_empty());
        let token = token.ok_or("authentication returned no session")?;
        apply_websearch(&base, token, searxng_query_url)
    };
    let (line, status) = match configure() {
        Ok(set) if set.is_empty() => ("web search already configured".into(), 0),
        Ok(set) => (format!("updated: {}", set.join(", ")), 0),
        Err(why) => {
            let failed = "web search configuration failed";
            (format!("{failed} ({why}); existing account preserved"), 1)
        }
    };
    eprintln!("[mios-owui-apply-websearch] {line}");
    status
}

/// `name` as the resolver renders it into install.env, this process's own inputs applied. A layer that does not parse
/// is left out.
fn setting(name: &str) -> Outcome<String> {
    let mut data = config()?;
    names::overlay_inputs(&mut data, |key| std::env::var(key).ok())?;
    let mut exports = emit::build_exports_map(&data, stack_offset_of(&data));
    emit::resolve_cross_references(&mut exports);
    let value = exports.remove(name);
    let value = value.filter(|value| !value.is_empty() && !value.contains("${"));
    Ok(value.ok_or_else(|| format!("{name} does not resolve from mios.toml"))?)
}

fn password_sign_in() -> Outcome<(String, Json)> {
    let base = setting("MIOS_URLS_OPEN_WEBUI")?;
    let operator = mios_credentials::operator_load().ok();
    password_session(base, operator.map(|operator| operator.data))
}

fn password_session(base: String, data: Option<toml::Value>) -> Outcome<(String, Json)> {
    let login = || {
        let data = data?;
        let login = mios_credentials::surface_password("owui", &data).ok()?;
        let email = at(&data, "identity.email")?.as_str()?.to_owned();
        Some((email, login.value))
    };
    let (email, password) = login()
        .filter(|login| !login.1.is_empty() && login.1 != mios_credentials::RANDOM_OPT_IN)
        .ok_or("existing Open WebUI credential unavailable")?;
    let form = [("email", email), ("password", password)];
    let form = Json::Dict(form.map(|(k, v)| (k.into(), Json::Str(v))).into());
    let session = request(&base, "/api/v1/auths/signin", "", Some(&form))?;
    Ok((base, session))
}

/// The address Open WebUI asks. Its container shares this host's loopback, where SearXNG listens, so it is the SSOT's
/// own address and not the one of the container host.
fn searxng_query_url() -> Outcome<String> {
    let set = std::env::var("MIOS_OWUI_SEARXNG_QUERY").unwrap_or_default();
    if !set.trim().is_empty() {
        return Ok(set.trim().into());
    }
    let endpoint = setting("MIOS_SEARCH_ENDPOINT")?;
    Ok(endpoint.trim_end_matches('/').to_owned() + "/search?q=<query>")
}

fn request(base: &str, path: &str, token: &str, form: Option<&Json>) -> Outcome<Json> {
    let bearer = format!("Bearer {token}");
    let mut headers = vec![("Content-Type", "application/json")];
    if !token.is_empty() {
        headers.push(("Authorization", &bearer));
    }
    let method = if form.is_some() { "POST" } else { "GET" };
    let body = form.map(|form| form.dumps(false, true));
    let url = base.trim_end_matches('/').to_owned() + path;
    let body = body.as_deref().map(str::as_bytes);
    let answer = http(method, &url, &headers, body, Duration::from_secs(20))
        .map_err(|_| "Open WebUI does not answer")?;
    if !(200..300).contains(&answer.status) {
        return Err(format!("HTTP {}", answer.status).into());
    }
    let text = String::from_utf8_lossy(&answer.body);
    Ok(Json::parse(&text).map_err(|_| "Open WebUI's answer is no JSON")?)
}

/// Turns web search on and fills in what the operator has not set; returns the names of what it set, once Open WebUI
/// shows exactly that change.
fn apply_websearch(
    base: &str,
    token: &str,
    query_url: impl FnOnce() -> Outcome<String>,
) -> Outcome<Vec<String>> {
    let read = || request(base, "/api/v1/retrieval/config", token, None);
    let config = read()?;
    let (Json::Dict(mut expected), Some(Json::Dict(mut web))) =
        (config.clone(), config.get("web").cloned())
    else {
        return Err("unsupported retrieval config response".into());
    };
    let searxng = || Json::Str("searxng".into());
    let mut patch = vec![
        (
            "BYPASS_WEB_SEARCH_EMBEDDING_AND_RETRIEVAL".to_owned(),
            Json::Bool(true),
        ),
        ("ENABLE_WEB_SEARCH".into(), Json::Bool(true)),
        ("SEARXNG_QUERY_URL".into(), Json::Str(query_url()?)),
        ("WEB_SEARCH_CONCURRENT_REQUESTS".into(), Json::Int(10)),
        ("WEB_SEARCH_ENGINE".into(), searxng()),
        ("WEB_SEARCH_RESULT_COUNT".into(), Json::Int(5)),
        ("WEB_SEARCH_TRUST_ENV".into(), Json::Bool(true)),
    ];
    let has = |key: &str| {
        let value = web.iter().find(|row| row.0 == key).map(|row| &row.1);
        value.filter(|value| **value != Json::Null && value.as_str() != Some(""))
    };
    let own_engine = has("WEB_SEARCH_ENGINE").is_some_and(|engine| *engine != searxng());
    patch.retain(|(key, wanted)| match key.as_str() {
        "ENABLE_WEB_SEARCH" => has(key) != Some(wanted),
        "SEARXNG_QUERY_URL" if own_engine => false,
        _ => has(key).is_none(),
    });
    let names: Vec<_> = patch.iter().map(|row| row.0.clone()).collect();
    if names.is_empty() {
        return Ok(names);
    }
    let change = Json::Dict(vec![("web".into(), Json::Dict(patch.clone()))]);
    request(
        base,
        "/api/v1/retrieval/config/update",
        token,
        Some(&change),
    )?;
    web.retain(|row| !names.contains(&row.0));
    web.extend(patch);
    expected.retain(|row| row.0 != "web");
    expected.push(("web".into(), Json::Dict(web)));
    if read()?.dumps(true, true) != Json::Dict(expected).dumps(true, true) {
        return Err("web search update verification failed".into());
    }
    Ok(names)
}

// ---------------------------------------------------------------- mios-owui-apply-suggestions

/// Stands in for the sqlite3 command where that is not installed: DATABASE STATEMENT.
const SQLITE_MODULE: &str = "import sqlite3, sys
for row in sqlite3.connect(sys.argv[1], isolation_level=None).execute(sys.argv[2]):
    print(row[0])";

fn suggestions_main(_: &[String]) -> i32 {
    quiet_pipe();
    let database = std::env::var("MIOS_OWUI_DB");
    let database = database.unwrap_or_else(|_| "/var/lib/mios/open-webui/webui.db".into());
    let (line, status) = clear_suggestions(&database).unwrap_or_else(|why| (why.to_string(), 1));
    println!("  [mios-owui-apply-suggestions] {line}");
    status
}

/// Open WebUI has its task model write the suggestions of each session only while none are stored.
fn clear_suggestions(database: &str) -> Outcome<(String, i32)> {
    if !Path::new(database).is_file() {
        let line = format!("{database} not present yet -- skipping (OWUI hasn't bootstrapped)");
        return Ok((line, 0));
    }
    let stored = sqlite(
        database,
        "SELECT CASE WHEN json_valid(data) THEN coalesce(json_array_length(data, '$.ui.prompt_suggestions'), 0) \
         ELSE 'corrupt' END FROM config WHERE id = 1",
    );
    let (line, status) = match stored {
        Err(why)
            if ["id", "data"]
                .iter()
                .any(|c| why.to_string().contains(&format!("no such column: {c}"))) =>
        {
            (
                "config schema likely changed -- no hardcoded suggestions to clear",
                0,
            )
        }
        Err(why) => return Err(why),
        Ok(stored) => match stored.trim() {
            "" => ("no config row yet -- nothing to clear", 0),
            "corrupt" => ("existing config JSON is corrupt -- aborting", 1),
            "0" => (
                "no stale prompt_suggestions present -- OWUI is already on LLM-generated path",
                0,
            ),
            count => {
                // Only this key changes, so a setting that Open WebUI saves meanwhile is kept.
                sqlite(
                    database,
                    "UPDATE config SET data = json_set(data, '$.ui.prompt_suggestions', json('[]')), \
                     updated_at = strftime('%Y-%m-%dT%H:%M:%f000', 'now') WHERE id = 1",
                )?;
                let line = format!(
                    "cleared {count} hardcoded prompt_suggestion(s); OWUI will now generate them per session via \
                     TASK_MODEL_EXTERNAL"
                );
                return Ok((line, 0));
            }
        },
    };
    Ok((line.into(), status))
}

fn sqlite(database: &str, statement: &str) -> Outcome<String> {
    let mut shell = vec!["sqlite3", "-batch", "-bail", "-init", "/dev/null"];
    shell.extend(["-cmd", ".timeout 5000", database, statement]);
    let module = ["python3", "-I", "-c", SQLITE_MODULE, database, statement];
    let done = run(&shell, Some(b""), None)
        .or_else(|_| run(&module, Some(b""), None))
        .map_err(|why| format!("neither sqlite3 nor python3 can be run: {why}"))?;
    if done.code != 0 {
        let said = String::from_utf8_lossy(&done.stderr);
        return Err(format!("{database}: {}", sqlite_reason(&said)).into());
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// The line that says why: the command shows the statement and a pointer after it, Python's traceback ends with it.
fn sqlite_reason(said: &str) -> &str {
    let named = |line: &&str| {
        ["Error: ", "Parse error", "Runtime error"]
            .iter()
            .any(|start| line.starts_with(start))
    };
    let mut lines = said.trim().lines();
    let last = lines.clone().last().unwrap_or("no message");
    lines.find(named).unwrap_or(last)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Answers "METHOD path body" with `reply` and keeps every request but GET; null is a 403.
    fn serve(
        mut reply: impl FnMut(&str, &str) -> String + Send + 'static,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let log = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&log);
        std::thread::spawn(move || {
            for mut request in server.incoming_requests() {
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let asked = format!("{} {}", request.method(), request.url());
                if !asked.starts_with("GET") {
                    kept.lock().unwrap().push(format!("{asked} {body}"));
                }
                let text = reply(&asked, &body);
                let status = if text == "null" { 403 } else { 200 };
                let answer = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(answer).unwrap();
            }
        });
        (url, log)
    }

    fn json(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    /// The settings of a server that keeps what is written to it, unless `deaf`.
    fn websearch(web: &str, deaf: bool) -> (Outcome<Vec<String>>, Vec<String>) {
        let mut stored = json(&format!(r#"{{"TOP_K": 7, "web": {web}, "z": 1.5}}"#));
        let (url, log) = serve(move |asked, body| {
            if asked.ends_with("/update") && !deaf {
                let Json::Dict(change) = json(body).get("web").unwrap().clone() else {
                    panic!("{body}")
                };
                let Json::Dict(rows) = &mut stored else {
                    unreachable!()
                };
                if let Json::Dict(web) = &mut rows[1].1 {
                    web.retain(|row| !change.iter().any(|new| new.0 == row.0));
                    web.splice(0..0, change);
                }
            }
            stored.dumps(false, true)
        });
        let done = apply_websearch(&url, "t", || Ok("http://s/search?q=<query>".into()));
        let log = log.lock().unwrap().clone();
        (done, log)
    }

    #[test]
    fn a_served_open_webui_follows_the_ssot() {
        let folder = tempfile::tempdir().unwrap();
        let dir = folder.path().to_str().unwrap();
        let database = format!("{dir}/webui.db");
        for statement in [
            "CREATE TABLE user (id TEXT PRIMARY KEY, email TEXT, role TEXT)",
            "INSERT INTO user VALUES ('u1', 'mios@localhost', 'admin')",
        ] {
            sqlite(&database, statement).unwrap();
        }
        let (url, log) = serve(|asked, _| {
            match asked {
                "GET /api/config" => r#"{"features": {"auth_trusted_header": true}}"#,
                "POST /api/v1/auths/signin" => r#"{"token": "t", "role": "admin"}"#,
                "GET /api/v1/users/all" => {
                    r#"[{"id": "u1", "email": "mios@localhost", "name": "k", "role": "admin"},
                        {"id": "u2", "email": "Old@localhost", "name": "old", "role": "user"}]"#
                }
                "POST /api/v1/users/u2/update" => "null",
                "GET /api/v1/auths/admin/config" => {
                    r#"{"ENABLE_SIGNUP": false, "DEFAULT_USER_ROLE": "admin"}"#
                }
                _ => "{}",
            }
            .into()
        });
        let port = url.rsplit(':').next().unwrap();
        let data = format!(
            r#"
            identity = {{ username = "user", email = "mios@localhost" }}
            network.loopback = "127.0.0.1"
            ports.open_webui_app = {port}
            [owui.accounts]
            enabled = true
            email_domain = "localhost"
            role = "user"
            others_role = "pending"
            default_role = "pending"
            signin_paths = []
            signin_secret = "{dir}/signin.env"
            tailnet_portal_paths = []
            people_map = "{dir}/run/people.json"
            database = "{database}"
            backup_dir = "{dir}/copies"
            backups = 2"#
        );
        let cfg = accounts::settings(&data.parse::<toml::Table>().unwrap().into()).unwrap();
        let person = |name: &str, uid, is_admin| accounts::Person {
            name: name.into(),
            uid,
            is_admin,
        };
        let people = || vec![person("ana", 1001, false), person("user", 1000, true)];
        let pass =
            |cfg: &_, check, people: Vec<_>| accounts_pass(cfg, check, |_| (people, true)).unwrap();

        assert_eq!(pass(&cfg, false, people()).1, 3, "no sign-in header yet");
        assert!(!Path::new(&cfg.people_map).exists());
        fs::write(
            &cfg.signin_secret,
            "WEBUI_AUTH_TRUSTED_EMAIL_HEADER=X-Signin\n",
        )
        .unwrap();
        let steps = [
            "make mios@localhost the owner's account user@localhost (its chats stay with it)",
            "create ana@localhost (user)",
            "give Old@localhost the role pending",
        ];
        assert_eq!(
            pass(&cfg, true, people()),
            (steps.map(|s| format!("would {s}")).to_vec(), 0)
        );
        assert_eq!(log.lock().unwrap().len(), 1, "--check only signs in");
        assert!(!Path::new(&cfg.backup_dir).exists());

        let (lines, status) = pass(&cfg, false, people());
        assert_eq!(status, 5);
        assert!(lines[0].starts_with("copied Open WebUI's database to "));
        assert_eq!(
            lines[1..],
            [
                steps[0],
                steps[1],
                "Open WebUI refused to give Old@localhost the role pending: 403",
                "set DEFAULT_USER_ROLE = pending"
            ]
        );
        assert_eq!(fs::read_dir(&cfg.backup_dir).unwrap().count(), 1);

        // Nobody listens: a person who was disabled is still gone from the map at once.
        let down = accounts::Settings {
            url: "http://127.0.0.1:9".into(),
            ..cfg
        };
        let (lines, status) = pass(&down, false, people().split_off(1));
        assert_eq!(status, 3);
        assert!(lines[0].ends_with(": nothing changes until it answers"));
        assert_eq!(accounts::read_people_map(&down.people_map).len(), 1);

        let unset = r#"{"ENABLE_WEB_SEARCH": false, "WEB_SEARCH_ENGINE": "", "WEB_SEARCH_RESULT_COUNT": 3,
            "WEB_SEARCH_CONCURRENT_REQUESTS": 0, "WEB_SEARCH_TRUST_ENV": null,
            "BYPASS_WEB_SEARCH_EMBEDDING_AND_RETRIEVAL": false}"#;
        let own = unset
            .replace(
                "false, \"WEB_SEARCH_ENGINE\": \"\"",
                "true, \"WEB_SEARCH_ENGINE\": \"mine\"",
            )
            .replace("null", "false");
        let update = r#"POST /api/v1/retrieval/config/update {"web": {"ENABLE_WEB_SEARCH": true, "SEARXNG_QUERY_URL": "http://s/search?q=<query>", "WEB_SEARCH_ENGINE": "searxng", "WEB_SEARCH_TRUST_ENV": true}}"#;
        let set = "ENABLE_WEB_SEARCH, SEARXNG_QUERY_URL, WEB_SEARCH_ENGINE, WEB_SEARCH_TRUST_ENV";
        let deaf = "error: web search update verification failed";
        let odd = "error: unsupported retrieval config response";
        for (label, web, is_deaf, expected, sent) in [
            ("unset", unset, false, set, 1),
            ("a server that keeps nothing", unset, true, deaf, 1),
            ("the operator's own engine", &own, false, "", 0),
            ("no settings", "[]", false, odd, 0),
        ] {
            let (done, log) = websearch(web, is_deaf);
            let done = done.map_or_else(|why| format!("error: {why}"), |set| set.join(", "));
            assert_eq!(done, expected, "{label}");
            assert_eq!(log, vec![update; sent], "{label}");
        }
        let (url, _) = serve(|_, _| "null".into());
        let refused = request(&url, "/x", "t", None).unwrap_err();
        assert_eq!(refused.to_string(), "HTTP 403");

        let database = &format!("{dir}/suggestions.db");
        let sql = |statement: &str| sqlite(database, statement).unwrap();
        let clear = || clear_suggestions(database).unwrap();
        assert!(clear().0.contains("not present yet"));
        sql("CREATE TABLE config (id INTEGER PRIMARY KEY, data JSON, updated_at DATETIME)");
        assert_eq!(clear(), ("no config row yet -- nothing to clear".into(), 0));
        let stored =
            r#"{"version":0,"ui":{"é":"ü","prompt_suggestions":[{"a":1},{"b":2}],"z":1.50}}"#;
        sql(&format!(
            "INSERT INTO config VALUES (1, '{stored}', 'before')"
        ));
        let (line, status) = clear();
        assert!(status == 0 && line.starts_with("cleared 2 hardcoded prompt_suggestion(s); "));
        assert_eq!(
            sql("SELECT data FROM config").trim(),
            stored.replace(r#"{"a":1},{"b":2}"#, "")
        );
        let stamp = sql("SELECT updated_at FROM config");
        assert!(
            chrono::NaiveDateTime::parse_from_str(stamp.trim(), "%Y-%m-%dT%H:%M:%S%.6f").is_ok()
        );
        for (statement, code, said) in [
            ("SELECT 1", 0, "no stale prompt_suggestions present"),
            (
                "UPDATE config SET data = '{nope'",
                1,
                "existing config JSON",
            ),
            (
                "ALTER TABLE config RENAME COLUMN data TO value",
                0,
                "config schema likely changed",
            ),
        ] {
            sql(statement);
            let (line, status) = clear();
            assert_eq!(status, code, "{statement}");
            assert!(line.starts_with(said), "{statement}: {line}");
        }
        sql("DROP TABLE config");
        assert!(clear_suggestions(database).is_err());

        let shell = "Error: in prepare, no such column: data\n  SELECT CASE WHEN json_valid(data) THEN\n                         error here ---^\n";
        let module = "Traceback (most recent call last):\n  File \"<string>\", line 2\nsqlite3.OperationalError: no such column: id\n";
        assert_eq!(
            [shell, module, ""].map(sqlite_reason),
            [
                "Error: in prepare, no such column: data",
                "sqlite3.OperationalError: no such column: id",
                "no message"
            ]
        );
    }

    #[test]
    fn the_login_database_follows_the_declared_people() {
        const OWNER: &str = r#"{"name":"user","kind":"user","uid":1000,"is_admin":true,"enabled":true,"meta":null},
            {"name":"hermes","kind":"service","uid":null,"enabled":true,"meta":null},
            {"name":"mios-cli-1a2b3c","kind":"user","uid":null,"enabled":true,"meta":null}"#;
        const KABU: &str = r#"{"name":"kabu","kind":"user","uid":null,"is_admin":true,"enabled":true,"meta":null}"#;
        const ANNA: &str = r#"{"name":"anna","kind":"user","uid":2001,"enabled":true,"meta":{"services":["portal"]}}"#;
        const GABOO: &str = r#"{"name":"gaboo","kind":"user","uid":2000,"enabled":true,"meta":{"source":"mios.toml"}}"#;
        let data = |text: &str| toml::Value::Table(text.parse().unwrap());
        let config = r#"
            identity.username = "user"
            accounts.groups = ["video"]
            accounts.people = { uids = [2000, 2999], targets = ["linux"], admin_groups = ["wheel"], admin_services = [], reserved_prefixes = [] }
            tailscale.services = { portal = {} }
        "#;
        let users = r#"
            [users]
            bert = { uid = 2002, admin = true, services = ["portal"], machines = ["m1", "m9"] }
            carl = { uid = 2003, groups = ["wheel"] }
            fred = { uid = 2005, os = ["linux"], enabled = false }"#;
        let (lines, status) = validate(&data(&format!("{config}{users}")));
        assert_eq!(status, 5);
        assert_eq!(
            lines,
            [
                "bert: uid 2002, administrator, machines m1, m9, os none, services portal",
                "fred: uid 2005, not an administrator, machines *, os linux, services none, switched off",
                "refused [users.carl]: groups wheel make an administrator: that needs admin = true",
            ]
        );
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let vendor = data(&fs::read_to_string(vendor).unwrap());
        // The vendor file with a host tier that declares these people.
        let with_people = |declared: &[(&str, i64)]| {
            let mut all = vendor.clone();
            let users = all.as_table_mut().unwrap().entry("users");
            let users = users.or_insert_with(|| toml::Table::new().into());
            for (name, uid) in declared {
                let person = data(&format!(
                    "display = 'Gaboo'\nuid = {uid}\nmachines = ['*']\nos = ['linux', 'windows']"
                ));
                users.as_table_mut().unwrap().insert((*name).into(), person);
            }
            all
        };
        let nobody = with_people(&[]);
        let none = "mios.toml declares no person besides the owner";
        for (label, declared) in [("small file", &data(config)), ("vendor file", &nobody)] {
            assert_eq!(validate(declared), (vec![none.into()], 0), "{label}");
        }
        let gaboo = with_people(&[("gaboo", 2000)]);
        let (lines, status) = validate(&gaboo);
        assert_eq!((lines.len(), status), (1, 0));
        assert!(lines[0].starts_with("gaboo: uid 2000, not an administrator, machines *, "));
        let (lines, status) = people_pass(&data(users), false).unwrap();
        assert_eq!(status, 6);
        assert!(lines[0].ends_with("mios.toml cannot say who the people are: nothing changes"));

        let folder = tempfile::tempdir().unwrap();
        let path = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        // Answers with `answer`, or fails without it, and keeps what it is told to write.
        let query = "case $1 in --exec-json) cat >>\"$0.written\"; echo >>\"$0.written\";; *) cat \"$0.answer\";; esac";
        fs::write(path("query"), query).unwrap();
        let one_refused = with_people(&[("gaboo", 2000), ("anna", 1000)]);
        let mut no_schema = gaboo.clone();
        no_schema["accounts"]
            .as_table_mut()
            .unwrap()
            .remove("people");
        let owner = format!("[{OWNER}]");
        let older = format!("[{OWNER}, {KABU}, {ANNA}]");
        let known = format!("[{OWNER}, {GABOO}]");
        let owner = owner.as_str();
        let silent = "The login database does not answer or does not know the owner yet";
        let copy = "This machine holds a copy of the shared login database";
        let schema = "[accounts.people] has no ";
        let add = "add gaboo (uid 2000, not an administrator";
        let would = format!("would {add}");
        let left = ["anna", "kabu"].map(|name| format!("left as it is: {name} (in the login database, not declared in mios.toml and not made from it)"));
        let left = left.join("\n");
        let refused = "refused [users.anna]: uid 1000 is the owner's\nadd gaboo (uid 2000";
        // (case, mios.toml, --check, answer, status, how each line starts, steps saved)
        for (case, data, check, answer, want, starts, saved) in [
            ("check", &gaboo, true, Some(owner), 0, &*would, 0),
            ("pass", &gaboo, false, Some(owner), 0, add, 1),
            ("no answer", &gaboo, false, None, 4, silent, 0),
            ("no owner yet", &gaboo, false, Some("[]"), 4, silent, 0),
            ("a copy", &gaboo, false, Some("t"), 0, copy, 0),
            (
                "older vendor file",
                &no_schema,
                false,
                Some(&*known),
                6,
                schema,
                0,
            ),
            (
                "one refused",
                &one_refused,
                false,
                Some(owner),
                5,
                refused,
                1,
            ),
            ("rows of others", &nobody, true, Some(&*older), 0, &*left, 0),
            (
                "rows of others stay",
                &nobody,
                false,
                Some(&*older),
                0,
                "Nothing to change",
                0,
            ),
        ] {
            let _ = fs::remove_file(path("query.written"));
            let _ = fs::remove_file(path("query.answer"));
            if let Some(answer) = answer {
                fs::write(path("query.answer"), answer).unwrap();
            }
            let database = || Ok(people::Database(vec!["sh".into(), path("query")]));
            let (lines, status) = people_pass_on(data, check, || "m".into(), database).unwrap();
            assert_eq!(status, want, "{case}: {lines:?}");
            assert_eq!(lines.len(), starts.lines().count(), "{case}: {lines:?}");
            for (line, start) in lines.iter().zip(starts.lines()) {
                assert!(line.starts_with(start), "{case}: {line}");
            }
            let written = fs::read_to_string(path("query.written")).unwrap_or_default();
            assert_eq!(written.lines().count(), usize::from(saved > 0), "{case}");
            assert_eq!(written.matches("\"sql\"").count(), saved, "{case}");
        }
    }

    fn shipped() -> toml::Value {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let mut data = toml::Value::Table(fs::read_to_string(path).unwrap().parse().unwrap());
        mios_resolver::ports::derive_ports(&mut data);
        data
    }

    /// Entries over the shipped file, and passes over a login database that a script stands in for.
    #[test]
    fn from_test_mios_people() {
        let shipped = shipped();
        let with = |users: &str| {
            let mut data = shipped.clone();
            let users = toml::Value::Table(users.parse().unwrap());
            data.as_table_mut().unwrap().insert("users".into(), users);
            data
        };
        let nobody = "mios.toml declares no person besides the owner";
        assert_eq!(validate(&shipped), (vec![nobody.into()], 0));
        let mut older = with("gaboo = { uid = 2000 }");
        older["accounts"].as_table_mut().unwrap().remove("people");
        assert_eq!(validate(&older).1, 6);
        assert_eq!(people_pass(&older, false).unwrap().1, 6);
        // Nothing of this is on, and nobody gets a login, before the owner says so.
        let ships = |key| at(&shipped, key).unwrap().to_string();
        assert_eq!(ships("accounts.apply"), "[]");
        assert_eq!(ships("pgvector.signin.closed"), "false");
        assert_eq!(
            ships("accounts.people.logins_before_database_closed"),
            "false"
        );
        assert_eq!(
            ships("pgvector.signin.roles.mios_people.services"),
            r#"["mios-people.service"]"#
        );

        for (name, entry, why) in [
            ("gaboo", "uid = 2000, groups = ['wheel']", "administrator"),
            (
                "gaboo",
                "uid = 2000, services = ['code-server']",
                "administrator",
            ),
            ("gaboo", "uid = 1001", "outside"),
            (
                "gaboo",
                "uid = 2000, groups = ['video']",
                "[accounts].groups",
            ),
            ("gaboo", "uid = 2000, os = ['macos']", "targets"),
            ("gaboo", "uid = 2000, password = 'x'", "unknown keys"),
            ("user", "uid = 2000", "[identity]"),
            ("mios", "uid = 2000", "the name"),
            ("mios-ai", "uid = 2000", "the name"),
            ("root", "uid = 2000", "the name"),
            ("operator", "uid = 2000", "the name"),
            ("mios-editor", "uid = 2000", "the name"),
            ("mios-open-webui", "uid = 2000", "the name"),
            ("mios-cli-1a2b3c", "uid = 2000", "the name"),
        ] {
            let (lines, status) = validate(&with(&format!("{name} = {{ {entry} }}")));
            let refused = lines[0].starts_with(&format!("refused [users.{name}]: "));
            assert!(
                refused && lines[0].contains(why) && (lines.len(), status) == (1, 5),
                "{lines:?}"
            );
        }
        let admin =
            "gaboo = { uid = 2000, admin = true, groups = ['wheel'], services = ['code-server'] }";
        assert_eq!(validate(&with(admin)).1, 0);

        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name);
        let script = r#"cd "${0%/*}"; case "$*" in --exec-json) cat > sent;; *recovery*) cat copy;; *) cat rows;; esac"#;
        fs::write(file("query"), script).unwrap();
        let query = file("query").to_str().unwrap().to_owned();
        // (lines, status, whether anything was sent); `rows` come after the owner, a service and a chat's row.
        let pass = |users: &str, rows: &str, check, machine: &str| {
            let _ = fs::remove_file(file("sent"));
            let all = format!(
                r#"[{{"name":"user","kind":"user","uid":1000,"is_admin":true,"enabled":true}},
                {{"name":"hermes","kind":"service","uid":null,"enabled":true}},
                {{"name":"mios-cli-1a2b3c","kind":"user","uid":null,"enabled":true}}{rows}]"#
            );
            fs::write(file("rows"), all).unwrap();
            let data = with(users);
            let database = || Ok(people::Database(vec!["sh".into(), query.clone()]));
            let (lines, status) =
                people_pass_on(&data, check, || machine.into(), database).unwrap();
            (lines.join("\n"), status, file("sent").exists())
        };
        let gaboo = "gaboo = { uid = 2000, display = 'Gaboo', os = ['linux', 'windows'] }";
        let there = "gaboo = { uid = 2000, display = 'Gaboo', os = ['linux', 'windows'], machines = ['b550'] }";
        let two = format!("{gaboo}\nanna = {{ uid = 1000 }}");
        let row = r#",{"name":"gaboo","kind":"user","uid":2000,"display":"Gaboo","groups":null,"is_admin":false,"os_targets":"both",
            "enabled":true,"meta":{"source":"mios.toml","services":["portal","open-webui"]}}"#;
        let raised = row.replace("\"is_admin\":false", "\"is_admin\":true");
        let legacy = r#",{"name":"kabu","kind":"user","uid":null,"is_admin":true,"enabled":true,"meta":null},
            {"name":"anna","kind":"user","uid":2001,"enabled":true,"meta":{"services":["portal"]}}"#;
        let add =
            "add gaboo (uid 2000, not an administrator, os both, services portal, open-webui)";
        let off = "switch gaboo off (not a person of this machine in mios.toml; the row stays)";
        let same = "Nothing to change";
        let left = "left as it is: anna (in the login database, not declared in mios.toml and not made from it)\n\
                    left as it is: kabu (in the login database, not declared in mios.toml and not made from it)";
        for (users, rows, check, machine, want) in [
            (gaboo, "", true, "x570", (format!("would {add}"), 0, false)),
            (gaboo, "", false, "x570", (add.into(), 0, true)),
            (gaboo, row, false, "x570", (same.into(), 0, false)),
            (gaboo, row, false, "", (same.into(), 0, false)),
            (
                gaboo,
                &raised,
                false,
                "x570",
                ("update gaboo: is_admin".into(), 0, true),
            ),
            ("", row, false, "x570", (off.into(), 0, true)),
            (there, row, false, "x570", (off.into(), 0, true)),
            (there, row, false, "b550", (same.into(), 0, false)),
            ("", legacy, false, "x570", (same.into(), 0, false)),
            ("", legacy, true, "x570", (left.into(), 0, false)),
            (
                &two,
                "",
                false,
                "x570",
                (
                    format!("refused [users.anna]: uid 1000 is the owner's\n{add}"),
                    5,
                    true,
                ),
            ),
        ] {
            assert_eq!(
                pass(users, rows, check, machine),
                want,
                "{users} on {machine:?}"
            );
        }
        let unknown = pass(there, row, false, "");
        assert!(
            unknown.0.contains("not known now") && !unknown.2 && unknown.1 == 5,
            "{unknown:?}"
        );
        assert_eq!(pass(gaboo, "nonsense", false, "x570").1, 4);
        fs::write(file("copy"), "t\n").unwrap();
        let copy = pass(gaboo, "", false, "x570");
        assert!(
            copy.0.contains("holds a copy") && !copy.2 && copy.1 == 0,
            "{copy:?}"
        );
    }

    /// What a pass refuses or leaves alone, with the shipped settings.
    #[test]
    fn from_test_mios_owui_accounts() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();
        let database = file("webui.db");
        for statement in [
            "CREATE TABLE user (id TEXT PRIMARY KEY, email TEXT, role TEXT)",
            "INSERT INTO user VALUES ('u1', 'user@localhost', 'admin')",
        ] {
            sqlite(&database, statement).unwrap();
        }
        fs::write(
            file("signin.env"),
            "WEBUI_AUTH_TRUSTED_EMAIL_HEADER=X-Signin\n",
        )
        .unwrap();
        for (signup, role, database, status, said, asked) in [
            (true, "user", &database, 4, "lets anyone sign up", 0),
            (false, "user", &file("none.db"), 4, "cannot be read", 0),
            (false, "user", &database, 0, "Nothing to change", 1),
            (
                false,
                "pending",
                &database,
                0,
                "would give gaboo@localhost the role user",
                1,
            ),
        ] {
            let (url, log) = serve(move |asked, _| match asked {
                "GET /api/config" => {
                    format!(
                        r#"{{"features": {{"auth_trusted_header": true, "enable_signup": {signup}}}}}"#
                    )
                }
                "POST /api/v1/auths/signin" => {
                    r#"{"token": "t", "role": "admin", "id": "u1"}"#.into()
                }
                "GET /api/v1/users/all" => format!(
                    r#"[{{"id": "u1", "email": "user@localhost", "name": "user", "role": "admin"}},
                        {{"id": "u2", "email": "gaboo@localhost", "name": "gaboo", "role": "{role}"}}]"#
                ),
                _ => r#"{"ENABLE_SIGNUP": false, "DEFAULT_USER_ROLE": "pending"}"#.into(),
            });
            let mut cfg = accounts::settings(&shipped()).unwrap();
            assert_eq!(accounts::email_for(&cfg.owner, &cfg), "user@localhost");
            assert_eq!(cfg.role, "user");
            cfg.url = url;
            cfg.enabled = true;
            cfg.database = database.clone();
            cfg.signin_secret = file("signin.env");
            cfg.people_map = file("run/people.json");
            cfg.backup_dir = file("copies");
            let person = |name: &str, uid, is_admin| accounts::Person {
                name: name.into(),
                uid,
                is_admin,
            };
            let people = vec![person("user", 1000, true), person("gaboo", 2000, false)];
            let (lines, found) =
                accounts_pass(&cfg, role == "pending", |_| (people, true)).unwrap();
            assert!(
                found == status && lines.len() == 1 && lines[0].contains(said),
                "{lines:?}"
            );
            assert_eq!(log.lock().unwrap().len(), asked);
            assert!(!Path::new(&cfg.backup_dir).exists());

            // MiOS's own programs sign in through the header, also where MiOS does not keep the accounts.
            cfg.enabled = false;
            let session = accounts::admin_session_of(&cfg, || panic!("a password signs nobody in"));
            assert_eq!(session.is_ok(), status == 0);
        }
    }

    #[test]
    fn from_test_mios_owui_websearch() {
        let own = r#"{"ENABLE_WEB_SEARCH": true, "WEB_SEARCH_ENGINE": "searxng", "SEARXNG_QUERY_URL": "http://own/search",
            "WEB_SEARCH_RESULT_COUNT": 3, "WEB_SEARCH_CONCURRENT_REQUESTS": 0, "WEB_SEARCH_TRUST_ENV": true,
            "BYPASS_WEB_SEARCH_EMBEDDING_AND_RETRIEVAL": false}"#;
        let (done, log) = websearch(own, false);
        assert!(done.unwrap().is_empty() && log.is_empty());
        let (done, log) = websearch(&own.replacen("true", "false", 1), false);
        assert_eq!(done.unwrap(), ["ENABLE_WEB_SEARCH"]);
        let update = "POST /api/v1/retrieval/config/update";
        assert_eq!(
            log,
            [format!(
                r#"{update} {{"web": {{"ENABLE_WEB_SEARCH": true}}}}"#
            )]
        );

        // Without an address in mios.toml none is guessed.
        let (url, log) = serve(|asked, _| match asked {
            "GET /api/v1/retrieval/config" => r#"{"web": {}}"#.into(),
            _ => "null".into(),
        });
        assert!(apply_websearch(&url, "t", || Err("no address".into())).is_err());
        assert!(log.lock().unwrap().is_empty());
        let refused = apply_websearch(&url, "t", || Ok("http://s".into()));
        assert_eq!(refused.unwrap_err().to_string(), "HTTP 403");

        let login = |url: &str, password: &str| {
            let data = format!("identity = {{ email = 'me@x', default_password = '{password}' }}");
            password_session(url.into(), Some(toml::from_str(&data).unwrap()))
        };
        let refused = login(&url, "own").unwrap_err();
        assert_eq!(refused.to_string(), "HTTP 403");
        let (url, log) = serve(|_, _| r#"{"token": "t"}"#.into());
        let (base, session) = login(&url, "own").unwrap();
        assert_eq!((base, session), (url.clone(), json(r#"{"token": "t"}"#)));
        assert!(login(&url, mios_credentials::RANDOM_OPT_IN).is_err());
        let sent = r#"POST /api/v1/auths/signin {"email": "me@x", "password": "own"}"#;
        assert_eq!(*log.lock().unwrap(), [sent]);
    }
}
