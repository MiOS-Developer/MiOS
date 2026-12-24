// AI-hint: Hands a session's shared agent context to another model endpoint, and writes the first Headscale config.yaml from the merged settings.
// AI-related: usr/libexec/mios/mios-handoff, usr/libexec/mios/mios-headscale-firstboot, src/mios-rs/mios-runtime/src/shared/mios_agent_helpers.rs
use crate::{
    shared::mios_agent_helpers::extract_artifact_text,
    support::{at, http, quiet_pipe, run, standard_flags, Json, Outcome},
};
use mios_resolver::{layers, merge, ports};
use std::{
    collections::HashMap,
    fs,
    io::Write,
    os::unix::fs::{chown, DirBuilderExt, PermissionsExt},
    path::Path,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-handoff", handoff),
    ("mios-headscale-firstboot", |args| {
        firstboot(args, Path::new("/"))
    }),
];

const USAGE: &str = "usage: mios-handoff [-h] [--to TO] [--skill SKILL] [--context-id CONTEXT_ID]
                    [--goal GOAL] [--from SRC] [--timeout TIMEOUT]";
const OPTIONS: &str = "options:
  -h, --help            show this help message and exit
  --to TO               Target peer id (from /v1/a2a/peers), instead of --skill.
  --skill SKILL         Route by skill (first ready peer wins).
  --context-id CONTEXT_ID
                        A2A contextId whose session the target inherits. REQUIRED;
                        for a stateless side task use mios-a2a-delegate.
  --goal GOAL           What the target should do next. Empty = continue the work.
  --from SRC            Originating agent name, shown to the target.
  --timeout TIMEOUT     Seconds (default MIOS_HANDOFF_TIMEOUT, else 180).";

/// The options argparse would accept: `--name value`, `--name=value` or an unambiguous prefix.
fn parse(args: &[String]) -> Result<HashMap<&'static str, String>, String> {
    const NAMES: [&str; 7] = [
        "--to",
        "--skill",
        "--context-id",
        "--goal",
        "--from",
        "--timeout",
        "--help",
    ];
    let named = |arg: &str| -> Vec<&'static str> {
        let name = arg.split('=').next().unwrap_or_default();
        match NAMES.into_iter().find(|n| *n == name) {
            Some(exact) => vec![exact],
            None if name.len() < 3 => vec![],
            None => NAMES.into_iter().filter(|n| n.starts_with(name)).collect(),
        }
    };
    let is_value = |arg: &&String| {
        !arg.starts_with('-')
            || arg.len() == 1
            || arg[1..].starts_with(|c: char| c == '.' || c.is_ascii_digit())
                && arg.parse::<f64>().is_ok()
            || arg.contains(' ') && named(arg).is_empty()
    };
    let mut given = HashMap::new();
    let mut unknown = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            unknown.push(arg.as_str());
            unknown.extend(args.map(String::as_str));
            break;
        }
        let option = match named(if arg == "-h" { "--help" } else { arg })[..] {
            [one] => one,
            [] => {
                unknown.push(arg);
                continue;
            }
            [a, b, ..] => {
                return Err(format!("ambiguous option: {arg} could match {a}, {b}"));
            }
        };
        if option == "--help" {
            return Ok(HashMap::from([(option, String::new())]));
        }
        let value = match arg.split_once('=') {
            Some((_, value)) => value.to_owned(),
            None => args
                .next()
                .filter(is_value)
                .ok_or_else(|| format!("argument {option}: expected one argument"))?
                .clone(),
        };
        if option == "--timeout" && value.trim().parse::<f64>().is_err() {
            return Err(format!("argument {option}: invalid float value: '{value}'"));
        }
        given.insert(option, value);
    }
    if unknown.is_empty() {
        return Ok(given);
    }
    Err(format!("unrecognized arguments: {}", unknown.join(" ")))
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// The value of the first of `keys` that Python would call true.
fn first<'a>(holder: &'a Json, keys: &[&str]) -> Option<&'a Json> {
    keys.iter().filter_map(|key| holder.get(key)).find(|value| {
        !matches!(value, Json::Null | Json::Bool(false) | Json::Int(0))
            && !matches!(value, Json::Float(number) if *number == 0.0)
            && !matches!(value, Json::Str(text) if text.is_empty())
            && !matches!(value, Json::List(rows) if rows.is_empty())
            && !matches!(value, Json::Dict(rows) if rows.is_empty())
    })
}

fn plain(value: &Json) -> String {
    value
        .as_str()
        .map_or_else(|| value.dumps(false, false), str::to_owned)
}

/// The JSON reply, or `{"error", "body"}` for an HTTP error and `{"error"}` for any other failure.
fn call(url: &str, body: Option<&Json>, seconds: f64) -> Json {
    if url.starts_with("http://") {
        // The shared client also sends plain http through these, which cannot reach a loopback port.
        for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
            std::env::remove_var(name);
        }
    }
    let ask = || -> Outcome<Json> {
        let limit = Duration::try_from_secs_f64(seconds)?;
        let sent = body.map(|body| body.dumps(false, true));
        let mut headers = vec![("Accept", "application/json")];
        if sent.is_some() {
            headers.push(("Content-Type", "application/json"));
        }
        let method = if sent.is_some() { "POST" } else { "GET" };
        let reply = http(
            method,
            url,
            &headers,
            sent.as_deref().map(str::as_bytes),
            limit,
        )?;
        let answer = String::from_utf8_lossy(&reply.body);
        if (200..300).contains(&reply.status) {
            return Json::parse(&answer);
        }
        Ok(dict([
            ("error", text(format!("http {}", reply.status))),
            ("body", text(cut(&answer, 400))),
        ]))
    };
    ask().unwrap_or_else(|why| dict([("error", text(why.to_string()))]))
}

/// The last messages of a context as `  [role] text` lines. Older peers name the list or the text differently.
fn history(context: &Json) -> String {
    let Some(Json::List(messages)) = first(context, &["messages", "history", "notes", "entries"])
    else {
        return String::new();
    };
    let line = |message: &Json| {
        let parts = match message.get("parts") {
            Some(Json::List(parts)) => &parts[..],
            _ => &[],
        };
        let said: Vec<_> = parts
            .iter()
            .filter(|part| part.get("kind").and_then(Json::as_str) == Some("text"))
            .filter_map(|part| first(part, &["text"]).map(plain))
            .collect();
        let said = if said.is_empty() {
            first(message, &["text", "content", "note"]).map_or_else(String::new, plain)
        } else {
            said.join(" ")
        };
        let role = first(message, &["role", "source"]).map_or_else(|| "?".into(), plain);
        let said = said.trim();
        (!said.is_empty()).then(|| format!("  [{role}] {}", cut(said, 300)))
    };
    let recent = &messages[messages.len().saturating_sub(12)..];
    let lines: Vec<_> = recent.iter().filter_map(line).collect();
    cut(&lines.join("\n"), 4000)
}

fn handoff(args: &[String]) -> i32 {
    quiet_pipe();
    let limit = std::env::var("MIOS_HANDOFF_TIMEOUT").unwrap_or_else(|_| "180".into());
    let Ok(limit) = limit.trim().parse::<f64>() else {
        eprintln!("mios-handoff: MIOS_HANDOFF_TIMEOUT is not a number: '{limit}'");
        return 1;
    };
    let given = match parse(args) {
        Ok(given) => given,
        Err(why) => {
            eprintln!("{USAGE}\nmios-handoff: error: {why}");
            return 2;
        }
    };
    if given.contains_key("--help") {
        println!("{USAGE}\n\n{OPTIONS}");
        return 0;
    }
    let option = |name: &str| given.get(name).map_or("", String::as_str);
    let (to, skill, id) = (option("--to"), option("--skill"), option("--context-id"));
    let refuse = |why: &str| {
        let report = dict([("ok", Json::Bool(false)), ("error", text(why))]);
        eprintln!("{}", report.dumps(false, true));
        2
    };
    if to.is_empty() && skill.is_empty() {
        return refuse("missing --to or --skill");
    }
    if id.trim().is_empty() {
        return refuse(
            "missing --context-id (required for handoff; use mios-a2a-delegate for a stateless side-task)",
        );
    }
    let limit = given
        .get("--timeout")
        .and_then(|seconds| seconds.trim().parse().ok())
        .unwrap_or(limit);
    let pipe =
        std::env::var("MIOS_AGENT_PIPE_URL").unwrap_or_else(|_| "http://127.0.0.1:8700".into());
    let pipe = pipe.trim_end_matches('/');

    // urllib sends these as they are; this client refuses the whole URL.
    let mut place = format!("{pipe}/a2a/contexts/{id}");
    for (raw, sent) in [("<", "%3C"), (">", "%3E"), ("^", "%5E"), ("`", "%60")] {
        place = place.replace(raw, sent);
    }
    let context = call(&place, None, 10.0);
    let failed = first(&context, &["error"]).map(plain);
    let shared = match failed {
        None => history(&context),
        Some(_) => String::new(),
    };
    let target = match to {
        "" => format!("skill:{skill}"),
        _ => to.to_owned(),
    };
    let source = match option("--from") {
        "" => "previous-agent",
        name => name,
    };
    let goal = match option("--goal").trim() {
        "" => "Continue the workflow from where it left off.",
        goal => goal,
    };
    let mut seen = match shared.as_str() {
        "" => format!("  (no prior messages; context_id={id})"),
        _ => shared.clone(),
    };
    if let Some(why) = failed {
        seen.push_str(&format!("\n  (context fetch reported: {why})"));
    }
    let frame = format!(
        "[HANDOFF TAKE-OVER] You are now the owner of this session.\n\
         Source: {source}  ->  Target: {target}\n\
         Shared inter-agent context (recent A2A messages on this contextId):\n\
         {seen}\n\n\
         Your goal: {goal}\n\
         Respond as the new session owner -- pick up the workflow, do NOT produce a stand-alone \
         answer to an isolated question. You can fetch the full shared context at any time via \
         GET {pipe}/a2a/contexts/{id} ."
    );
    let mut order = vec![
        ("text".to_owned(), text(frame)),
        ("contextId".to_owned(), text(id)),
    ];
    for (key, value) in [("peer_id", to), ("skill", skill)] {
        if !value.is_empty() {
            order.push((key.to_owned(), text(value)));
        }
    }
    let url = format!("{pipe}/v1/a2a/dispatch");
    let task = call(&url, Some(&Json::Dict(order)), limit);
    let error = match &task {
        Json::Dict(_) => first(&task, &["error"]).cloned(),
        _ => Some(text("no response")),
    };
    if let Some(error) = error {
        let detail = task.get("body").and_then(Json::as_str).unwrap_or_default();
        let report = dict([
            ("ok", Json::Bool(false)),
            ("error", error),
            ("detail", text(cut(detail, 400))),
        ]);
        println!("{}", report.dumps(false, true));
        return 1;
    }
    let field = |holder: &Json, key: &str| holder.get(key).cloned().unwrap_or(Json::Null);
    let state = field(&field(&task, "status"), "state");
    let report = dict([
        ("ok", Json::Bool(state.as_str() == Some("completed"))),
        ("target", text(target)),
        ("source", text(source)),
        ("status", state),
        ("task_id", field(&task, "id")),
        ("context_id", field(&task, "contextId")),
        (
            "context_history_chars",
            Json::Int(shared.chars().count() as i64),
        ),
        ("response", text(extract_artifact_text(&task))),
    ]);
    println!("{}", report.dumps(false, true));
    0
}

const FIRSTBOOT_DOC: &str =
    "Writes /etc/headscale/config.yaml from the [headscale], [metal.mesh] and [ports] tables of
mios.toml (vendor, then host). An existing file is left alone; --force regenerates it.
--enabled-check only reports, by exit status, whether [headscale].enabled is true.";

fn log(message: impl std::fmt::Display) {
    println!("[mios-headscale-firstboot] {message}");
}

/// The vendor and host tiers only; a layer that is not TOML is left out, so a broken overlay does not stop the boot.
/// The shared layer merge is not used: it refuses a layer for a wrong colour or port that has nothing to do with Headscale.
fn settings(root: &Path) -> toml::Value {
    let mut merged = toml::Value::Table(toml::Table::new());
    for (file, extra) in [
        ("usr/share/mios/mios.toml", "usr/lib/mios/mios.d"),
        ("etc/mios/mios.toml", "etc/mios/mios.d"),
    ] {
        let mut paths = vec![root.join(file)];
        paths.extend(layers::fragments(&root.join(extra)));
        for path in paths.iter().filter(|path| path.exists()) {
            let layer = || -> Outcome<toml::Table> { Ok(fs::read_to_string(path)?.parse()?) };
            match layer() {
                Ok(layer) => merge::deep_merge(&mut merged, toml::Value::Table(layer)),
                Err(why) => log(format!("Warning: ignoring {}: {why}", path.display())),
            }
        }
    }
    ports::derive_ports(&mut merged);
    merged
}

fn render(settings: &toml::Value) -> Outcome<String> {
    let value = |name: &str, default: &str| match at(settings, name) {
        Some(toml::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => default.to_owned(),
    };
    let port: i64 = value("ports.headscale", "8085")
        .trim()
        .parse()
        .map_err(|_| "[ports].headscale is not a number")?;
    let base_domain = value("metal.mesh.headscale_domain", "mesh.mios.local");
    let vnet_cidr = value("metal.mesh.vnet_cidr", "100.64.0.0/10");
    let server_url = value(
        "headscale.server_url",
        &format!("http://control.{base_domain}:{port}"),
    );
    let listen_addr = value("headscale.listen_addr", &format!("0.0.0.0:{port}"));
    let metrics = value("headscale.metrics_listen_addr", "127.0.0.1:9090");
    let grpc = value("headscale.grpc_listen_addr", "127.0.0.1:50443");
    let db_path = value("headscale.db_path", "/var/lib/headscale/db.sqlite");
    let policy_path = value(
        "headscale.policy_path",
        "/usr/share/mios/mini/headscale-policy.hujson",
    );
    Ok(format!(
        "# Generated by /usr/libexec/mios/mios-headscale-firstboot from mios.toml SSOT
server_url: {server_url}
listen_addr: {listen_addr}
metrics_listen_addr: {metrics}
grpc_listen_addr: {grpc}
grpc_allow_insecure: false

private_key_path: /var/lib/headscale/private.key
noise:
  private_key_path: /var/lib/headscale/noise_private.key

prefixes:
  v4: {vnet_cidr}
  v6: fd7a:115c:a1e0::/48

derp:
  server:
    enabled: false
  urls: []
  paths: []
  auto_update_enabled: false
  update_frequency: 24h

disable_check_updates: true
node:
  ephemeral:
    inactivity_timeout: 30m

database:
  type: sqlite3
  sqlite:
    path: {db_path}

dns:
  magic_dns: true
  base_domain: {base_domain}
  nameservers:
    split: {{}}
    global:
      - 100.64.0.1

log:
  format: text
  level: info

policy:
  mode: file
  path: {policy_path}
"
    ))
}

/// The service account's uid and gid. getent asks every name service, which a static binary cannot.
fn account() -> Option<(u32, u32)> {
    let limit = Some(Duration::from_secs(10));
    let done = run(&["getent", "passwd", "mios-headscale"], None, limit).ok()?;
    let line = String::from_utf8(done.stdout).ok()?;
    let mut fields = line.split(':').skip(2);
    Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
}

fn firstboot(args: &[String], root: &Path) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-headscale-firstboot", FIRSTBOOT_DOC, args) {
        return code;
    }
    match generate(args, root) {
        Ok(code) => code,
        Err(why) => {
            log(format!("Error: {why}"));
            1
        }
    }
}

fn generate(args: &[String], root: &Path) -> Outcome<i32> {
    let asked = |flag: &str| args.iter().any(|arg| arg == flag);
    let settings = settings(root);
    let enabled = at(&settings, "headscale.enabled").and_then(toml::Value::as_bool) == Some(true);
    if asked("--enabled-check") {
        return Ok(i32::from(!enabled));
    }
    if !enabled {
        log("Headscale is disabled by the system configuration; skipping initialization");
        return Ok(0);
    }
    let owner = account();
    let own = |path: &Path| owner.map_or(Ok(()), |(uid, gid)| chown(path, Some(uid), Some(gid)));
    let directory = root.join("etc/headscale");
    for path in [
        &directory,
        &root.join("var/lib/headscale"),
        &root.join("var/run/headscale"),
    ] {
        let made = fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(path);
        if let Err(why) = made.and_then(|()| own(path)) {
            log(format!(
                "Warning: could not create or chown directory {}: {why}",
                path.display()
            ));
        }
    }
    let target = directory.join("config.yaml");
    let shown = target.display();
    if target.exists() && !asked("--force") {
        log(format!(
            "{shown} already exists; leaving untouched (use --force to overwrite)"
        ));
        return Ok(0);
    }
    let yaml = render(&settings)?;
    let write = || -> Outcome<()> {
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(yaml.as_bytes())?;
        own(file.path())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o640))?;
        file.persist(&target)?;
        Ok(())
    };
    write().map_err(|why| format!("writing {shown}: {why}"))?;
    log(format!("Generated {shown} successfully"));
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The arguments in `line`, separated by `|`.
    fn words(line: &str) -> Vec<String> {
        let args = line.split('|').filter(|arg| !arg.is_empty());
        args.map(str::to_owned).collect()
    }

    #[test]
    fn a_handoff_reads_its_options_the_history_and_the_reply() {
        let given = [
            ("--to", "-5"),
            ("--context-id", "c 1"),
            ("--goal", "-a b"),
            ("--timeout", "2"),
        ];
        let given = HashMap::from(given.map(|(name, value)| (name, value.to_owned())));
        let line = "--to|-5|--con=c 1|--goal|-a b|--time|2";
        assert_eq!(parse(&words(line)), Ok(given));
        let help = HashMap::from([("--help", String::new())]);
        assert_eq!(parse(&words("zz|-h")), Ok(help));
        let no_value = "argument --to: expected one argument";
        let not_seconds = "argument --timeout: invalid float value: 'x'";
        let two_names = "ambiguous option: --t could match --to, --timeout";
        for (line, why) in [
            ("--t|p", two_names),
            ("--to", no_value),
            ("--to|-x", no_value),
            ("--to|--goal=a b", no_value),
            ("--timeout|x", not_seconds),
            ("zz", "unrecognized arguments: zz"),
            ("--", "unrecognized arguments: --"),
            ("zz|--to|p|-y|--|-h", "unrecognized arguments: zz -y -- -h"),
        ] {
            assert_eq!(parse(&words(line)), Err(why.to_owned()), "{line}");
        }

        let notes = r#"{"messages":[],"notes":[{"role":"user","parts":[{"kind":"text","text":" hi é "},{"kind":"data"},
            {"kind":"text","text":"x"}]},"junk",{"source":"b","note":"n"},{"parts":[],"content":"  "},{"text":5}]}"#;
        let lines = "  [user] hi é  x\n  [b] n\n  [?] 5";
        for (context, want) in [(notes, lines), (r#"{"messages":{"a":1}}"#, "")] {
            assert_eq!(history(&Json::parse(context).unwrap()), want, "{context}");
        }
        let long = dict([("text", text("é".repeat(400)))]);
        let many = dict([("messages", Json::List(vec![long; 20]))]);
        assert_eq!(history(&many).chars().count(), 12 * 306 + 11);

        // A failed call is an error object.
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", server.server_addr());
        let peer = std::thread::spawn(move || {
            for (status, body) in [(502, "é".repeat(500)), (200, "junk".into())] {
                let limit = Duration::from_secs(5);
                let request = server.recv_timeout(limit).unwrap().unwrap();
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let reply = call(&url, Some(&dict([])), 5.0);
        let body = text("é".repeat(400));
        assert_eq!(reply, dict([("error", text("http 502")), ("body", body)]));
        for (label, limit) in [("not JSON", 5.0), ("negative limit", -1.0)] {
            let reply = call(&url, None, limit);
            assert!(first(&reply, &["error"]).is_some(), "{label}");
        }
        peer.join().unwrap();
    }

    #[test]
    fn the_headscale_config_follows_the_settings_and_is_written_once() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let put = |name: &str, body: &str| {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        };
        let boot = |line: &str| firstboot(&words(line), root);
        put(
            "usr/share/mios/mios.toml",
            "[headscale]\nenabled = false\ndb_path = \"/db\"\n[ports]\nheadscale = 9123\n[metal.mesh]\nheadscale_domain = \"t.test\"\n",
        );
        put("etc/mios/mios.d/10-broken.toml", "not toml =");
        let config = root.join("etc/headscale/config.yaml");
        assert_eq!((boot("--enabled-check"), boot("")), (1, 0));
        assert!(!config.parent().unwrap().exists());

        put("etc/mios/mios.toml", "[headscale]\nenabled = true\ndb_path = \"\"\n[colors]\nbg = \"red\"\n[ports]\nother = 70000\n");
        assert_eq!((boot("--enabled-check"), boot("")), (0, 0));
        let yaml = fs::read_to_string(&config).unwrap();
        for line in [
            "server_url: http://control.t.test:9123\nlisten_addr: 0.0.0.0:9123\n",
            "    path: /db\n\ndns:\n  magic_dns: true\n  base_domain: t.test\n",
            "    split: {}\n    global:\n      - 100.64.0.1\n",
        ] {
            assert!(yaml.contains(line), "{yaml}");
        }
        for (path, want) in [(&*config, 0o640), (config.parent().unwrap(), 0o750)] {
            let mode = fs::metadata(path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, want, "{}", path.display());
        }

        fs::write(&config, "kept").unwrap();
        let kept = || fs::read_to_string(&config).unwrap();
        assert_eq!((boot(""), kept()), (0, "kept".to_owned()));
        assert_eq!((boot("--force"), kept()), (0, yaml.clone()));
        let bad_port = "[headscale]\nenabled = true\n[ports]\nheadscale = \"x\"\n";
        put("etc/mios/mios.toml", bad_port);
        assert_eq!((boot("--force"), kept()), (1, yaml));
    }

    #[test]
    fn the_addresses_come_from_the_shipped_settings_unless_set() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped: toml::Table = fs::read_to_string(path).unwrap().parse().unwrap();
        let shipped = toml::Value::Table(shipped);
        let addresses = |changes: &str| {
            let mut settings = shipped.clone();
            let changes = toml::Value::Table(changes.parse().unwrap());
            merge::deep_merge(&mut settings, changes);
            let yaml = render(&settings).unwrap();
            ["server_url: ", "listen_addr: "].map(|key| {
                let value = yaml.lines().find_map(|line| line.strip_prefix(key));
                value.unwrap().to_owned()
            })
        };
        let port = at(&shipped, "ports.headscale").unwrap();
        let domain = at(&shipped, "metal.mesh.headscale_domain").unwrap();
        let domain = domain.as_str().unwrap();
        let derived = [
            format!("http://control.{domain}:{port}"),
            format!("0.0.0.0:{port}"),
        ];
        assert_eq!(addresses(""), derived);
        assert_eq!(
            addresses(
                "ports.headscale = 9123\nmetal.mesh.headscale_domain = \"tail.example.test\""
            ),
            ["http://control.tail.example.test:9123", "0.0.0.0:9123"]
        );
        assert_eq!(
            addresses("[headscale]\nserver_url = \"https://hs.example.test\"\nlisten_addr = \"127.0.0.1:1\""),
            ["https://hs.example.test", "127.0.0.1:1"]
        );
    }

    #[test]
    fn from_test_task_3583_headscale_server_url_listen() {
        // The shipped table leaves the two addresses out, and no other key repeats their parts.
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped: toml::Value = toml::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let port = at(&shipped, "ports.headscale").unwrap().to_string();
        let domain = at(&shipped, "metal.mesh.headscale_domain").unwrap();
        let table = at(&shipped, "headscale").unwrap().as_table().unwrap();
        for (key, value) in table {
            let value = value.to_string();
            assert!(!["server_url", "listen_addr"].contains(&key.as_str()));
            assert!(!value.contains(&port) && !value.contains(domain.as_str().unwrap()));
        }
    }
}
