// AI-hint: Prints the OS-control catalog (verbs, recipes, skills, window defaults) from the SSOT as tool schemas or text, checks it, and hands an app launch to the daemon agent.
// AI-related: usr/libexec/mios/mios-os-control, usr/libexec/mios/mios-os-recipe, usr/share/mios/mios.toml, usr/bin/mios
use crate::support::{http, quiet_pipe, standard_flags, Json, Outcome};
use std::{env::var, time::Duration};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-os-control", main)];

const DOC: &str = "\
mios-os-control [subcommand] [flags]

Subcommands:
  schema [--openai|--owui|--names] [--tier core|common|rare|all]
                       Tool schema of every verb: an OpenAI tools array
                       (default), the bare function specs, or the names.
  verbs [--tier ...]   Verb catalog (name / sig / permission / desc).
  recipes              Run `mios-os-recipe list`.
  skills               List the composed skills in /usr/share/mios/skills.
  window-defaults      The [os_control] window-placement defaults as JSON.
  doctor               Check every verb's params, sig and enum defaults;
                       exits 1 on any problem.
  launch APP [--node NAME] [--timeout SECONDS]
                       Launch through the daemon agent and print its verdict;
                       exits 0 only when the app came up.

Verbs and recipes come from mios.toml, skills from the skills directory.
";
const COMMANDS: &str = "schema, verbs, list, recipes, skills, window-defaults, doctor, launch";

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-os-control", DOC, args) {
        return code;
    }
    let Some((command, rest)) = args.split_first() else {
        println!("{DOC}");
        return 0;
    };
    match command.as_str() {
        "-h" | "help" => {
            println!("{DOC}");
            0
        }
        "schema" => schema(rest),
        "verbs" | "list" => list_verbs(rest),
        "recipes" => recipes(),
        "skills" => skills(),
        "window-defaults" => {
            println!(
                "{}",
                window_defaults(&section("os_control")).pretty(2, false, true)
            );
            0
        }
        "doctor" => doctor(),
        "launch" => launch(rest),
        _ => {
            eprintln!("mios-os-control: unknown subcommand '{command}'\n  try: {COMMANDS}");
            2
        }
    }
}

/// `[name]` of the vendor file (or MIOS_TOML) under /etc. There is no per-user layer here, and
/// a layer that is absent or does not parse counts as empty.
fn section(name: &str) -> Table {
    let vendor = var("MIOS_TOML").unwrap_or_else(|_| "/usr/share/mios/mios.toml".into());
    let mut merged = Table::new();
    for path in [vendor.as_str(), "/etc/mios/mios.toml"] {
        if let Some(layer) = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse().ok())
        {
            mios_resolver::merge::deep_merge_table(&mut merged, layer);
        }
    }
    match merged.remove(name) {
        Some(Value::Table(table)) => table,
        _ => Table::new(),
    }
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(value) => *value,
        Json::Int(value) => *value != 0,
        Json::Float(value) => *value != 0.0,
        Json::Str(text) => !text.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
    }
}

fn json(value: &Value) -> Json {
    value.clone().try_into().unwrap_or(Json::Null)
}

fn set(key: &str, value: Json) -> (String, Json) {
    (key.into(), value)
}

fn string(text: &str) -> Json {
    Json::Str(text.into())
}

/// The text of a value as a listing shows it: strings bare, anything else as JSON.
fn shown(value: &Json) -> String {
    value
        .as_str()
        .map_or_else(|| value.dumps(false, false), str::to_owned)
}

fn described(spec: &Json) -> Option<&Json> {
    ["desc", "description"]
        .iter()
        .find_map(|key| spec.get(key).filter(|text| truthy(text)))
}

/// Every described `[verbs.*]` table within `tier`, by name.
fn verbs(raw: &Table, tier: &str) -> Vec<(String, Json)> {
    let rank = |tier: &str, other| match tier {
        "core" => 0,
        "common" => 1,
        "rare" => 2,
        _ => other,
    };
    let mut rows: Vec<_> = raw
        .iter()
        .filter(|(_, spec)| spec.is_table())
        .map(|(name, spec)| (name.clone(), json(spec)))
        .filter(|(_, spec)| {
            let own = spec.get("tier").and_then(Json::as_str).unwrap_or("common");
            described(spec).is_some()
                && (tier == "all" || rank(&own.to_lowercase(), 1) <= rank(tier, 99))
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

/// The sig says what is optional: `name, position="default"?, args?` requires only `name`.
fn required(spec: &Json) -> Vec<&str> {
    let sig = spec.get("sig").and_then(Json::as_str).unwrap_or_default();
    sig.split(',')
        .map(str::trim)
        .filter(|token| !token.ends_with('?'))
        .filter_map(|token| token.split('=').next().map(str::trim))
        .filter(|name| !name.is_empty())
        .collect()
}

/// The `[verbs.<v>.params.*]` tables; None when `params` is something other than a table.
fn params(spec: &Json) -> Option<&[(String, Json)]> {
    match spec.get("params") {
        Some(Json::Dict(rows)) => Some(rows),
        Some(other) if truthy(other) => None,
        _ => Some(&[]),
    }
}

fn function_spec(name: &str, spec: &Json) -> Json {
    let mut properties = Vec::new();
    for (param, given) in params(spec).unwrap_or_default() {
        if !matches!(given, Json::Dict(_)) {
            continue;
        }
        let kind = given.get("type").cloned().unwrap_or(string("string"));
        let is_array = kind.as_str() == Some("array");
        let mut property = vec![set("type", kind)];
        if let Some(text) = described(given) {
            property.push(set("description", text.clone()));
        }
        for key in ["enum", "default"] {
            if let Some(value) = given.get(key) {
                property.push(set(key, value.clone()));
            }
        }
        if is_array {
            let items = given.get("items").filter(|items| truthy(items)).cloned();
            let any = || Json::Dict(vec![set("type", string("string"))]);
            property.push(set("items", items.unwrap_or_else(any)));
        }
        properties.push(set(param, Json::Dict(property)));
    }
    let needed = required(spec).into_iter().map(string).collect();
    Json::Dict(vec![
        set("name", string(name)),
        set(
            "description",
            described(spec).cloned().unwrap_or(string(name)),
        ),
        set(
            "parameters",
            Json::Dict(vec![
                set("type", string("object")),
                set("properties", Json::Dict(properties)),
                set("required", Json::List(needed)),
            ]),
        ),
    ])
}

fn schema(args: &[String]) -> i32 {
    let (mut format, mut tier) = ("--openai", "all");
    let mut args = args.iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            "--openai" | "--owui" | "--names" => format = arg,
            "--tier" => tier = args.next().unwrap_or(tier),
            _ => {}
        }
    }
    let rows = verbs(&section("verbs"), tier);
    if format == "--names" {
        rows.iter().for_each(|(name, _)| println!("{name}"));
        return 0;
    }
    let tools = rows.iter().map(|(name, spec)| {
        let spec = function_spec(name, spec);
        if format == "--owui" {
            return spec;
        }
        Json::Dict(vec![set("type", string("function")), set("function", spec)])
    });
    println!("{}", Json::List(tools.collect()).pretty(2, false, true));
    0
}

fn list_verbs(args: &[String]) -> i32 {
    let tier = args
        .iter()
        .position(|arg| arg == "--tier")
        .and_then(|at| args.get(at + 1))
        .map_or("all", String::as_str);
    for (name, spec) in verbs(&section("verbs"), tier) {
        let sig = spec.get("sig").map(shown).unwrap_or_default();
        let permission = spec.get("permission").map_or("read".into(), shown);
        let text = described(&spec).map(shown).unwrap_or_default();
        println!("  {name:<20} ({sig})  [{permission}]  {text}");
    }
    0
}

fn recipes() -> i32 {
    use std::os::unix::process::ExitStatusExt;
    match std::process::Command::new("mios-os-recipe")
        .arg("list")
        .status()
    {
        Ok(status) => status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(1)),
        Err(error) => {
            let why = match error.kind() {
                std::io::ErrorKind::NotFound => "not on PATH".into(),
                _ => error.to_string(),
            };
            eprintln!("mios-os-control: mios-os-recipe {why}");
            1
        }
    }
}

fn skills_dir() -> String {
    var("MIOS_SKILLS_DIR").unwrap_or_else(|_| "/usr/share/mios/skills".into())
}

/// The base names, without `.json`, of the skill files in `dir`.
fn skill_names(dir: &str) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.') && name.ends_with(".json"))
        .collect();
    // By full file name: `a-b.json` comes before `a.json`.
    names.sort_unstable();
    names
        .iter_mut()
        .for_each(|name| name.truncate(name.len() - ".json".len()));
    names
}

fn skill_line(file: &str, skill: &Json) -> String {
    let name = skill.get("name").filter(|name| truthy(name)).map(shown);
    let list = |key| match skill.get("body").and_then(|body| body.get(key)) {
        Some(Json::List(rows)) => rows.iter().map(shown).collect(),
        Some(Json::Dict(rows)) => rows.iter().map(|row| row.0.clone()).collect(),
        _ => Vec::new(),
    };
    format!(
        "  {:<28} steps={:<2} params=({})  {}",
        name.as_deref().unwrap_or(file),
        list("steps").len(),
        list("params").join(","),
        skill.get("description").map(shown).unwrap_or_default()
    )
}

fn skills() -> i32 {
    let dir = skills_dir();
    let names = skill_names(&dir);
    if names.is_empty() {
        eprintln!("mios-os-control: no skills in {dir}");
        return 1;
    }
    for name in names {
        let text = std::fs::read_to_string(format!("{dir}/{name}.json")).unwrap_or_default();
        if let Ok(skill @ Json::Dict(_)) = Json::parse(&text) {
            println!("{}", skill_line(&name, &skill));
        }
    }
    0
}

fn window_defaults(block: &Table) -> Json {
    let mut out = vec![
        set("default_position", string("center")),
        set("default_monitor", Json::Int(0)),
        set("tile_gap_px", Json::Int(8)),
        set("edge_margin_px", Json::Int(0)),
        set("restore_if_running", Json::Bool(true)),
        set("focus_after_launch", Json::Bool(true)),
    ];
    for (key, value) in block.iter().filter(|(_, value)| !value.is_table()) {
        put(&mut out, key, json(value));
    }
    Json::Dict(out)
}

/// `dict[key] = value`: an existing key keeps its place.
fn put(rows: &mut Vec<(String, Json)>, key: &str, value: Json) {
    match rows.iter_mut().find(|row| row.0 == key) {
        Some(row) => row.1 = value,
        None => rows.push(set(key, value)),
    }
}

fn problems(verbs: &[(String, Json)]) -> Vec<String> {
    let mut found = Vec::new();
    if verbs.is_empty() {
        found.push("no [verbs.*] found in mios.toml".into());
    }
    let same = |a: &Json, b: &Json| match (a, b) {
        (Json::Int(whole), Json::Float(real)) | (Json::Float(real), Json::Int(whole)) => {
            *whole as f64 == *real
        }
        _ => a == b,
    };
    for (name, spec) in verbs {
        let Some(params) = params(spec) else { continue };
        if !params.is_empty() && spec.get("sig").is_none() {
            found.push(format!(
                "{name}: has params but no sig (required args undeterminable)"
            ));
        }
        for (param, given) in params {
            let (Some(allowed), Some(default)) = (given.get("enum"), given.get("default")) else {
                continue;
            };
            if !matches!(allowed, Json::List(rows) if rows.iter().any(|row| same(row, default))) {
                found.push(format!(
                    "{name}.{param}: default {} not in enum {}",
                    default.dumps(false, false),
                    allowed.dumps(false, false)
                ));
            }
        }
        for arg in required(spec) {
            if !params.iter().any(|row| row.0 == arg) {
                found.push(format!("{name}: required arg '{arg}' has no params block"));
            }
        }
    }
    found
}

fn doctor() -> i32 {
    let verbs = verbs(&section("verbs"), "all");
    let problems = problems(&verbs);
    if !problems.is_empty() {
        eprintln!("mios-os-control doctor: FAIL");
        problems
            .iter()
            .for_each(|problem| eprintln!("  - {problem}"));
        return 1;
    }
    println!(
        r#"{{"ok": true, "verbs": {}, "recipes": {}, "skills": {}}}"#,
        verbs.len(),
        section("recipes").len(),
        skill_names(&skills_dir()).len()
    );
    0
}

/// The daemon agent is the only one that fires a launch: when it cannot be reached nothing is
/// launched and the reply says so, so the caller can fall back.
fn launch(args: &[String]) -> i32 {
    let (mut timeout, mut node, mut words) = (90.0, "", Vec::new());
    let mut args = args.iter().map(String::as_str).peekable();
    while let Some(arg) = args.next() {
        match arg {
            "--timeout" if args.peek().is_some() => {
                let given = args.next().and_then(|text| text.trim().parse().ok());
                timeout = given.unwrap_or(timeout);
            }
            "--node" if args.peek().is_some() => node = args.next().unwrap_or_default().trim(),
            _ => words.push(arg),
        }
    }
    let app = words.join(" ");
    let app = app.trim();
    if app.is_empty() {
        println!(
            r#"{{"success": false, "fired": false, "launched": false, "error": "usage: mios-os-control launch \"<app>\""}}"#
        );
        return 64;
    }
    let port = [
        "MIOS_PORTS_DAEMON_AGENT",
        "MIOS_PORT_DAEMON_AGENT",
        "MIOS_DAEMON_AGENT_PORT",
    ]
    .iter()
    .find_map(|name| var(name).ok())
    .unwrap_or_else(|| "8740".into());
    let base = var("MIOS_DAEMON_AGENT_URL").unwrap_or_else(|_| format!("http://127.0.0.1:{port}"));
    if let Some(address) = base.strip_prefix("http://") {
        for name in misleading_proxies(address) {
            std::env::remove_var(name);
        }
    }
    let reply = verdict(base.trim_end_matches('/'), app, node, timeout);
    println!("{}", reply.dumps(false, false));
    i32::from(!reply.get("launched").is_some_and(truthy))
}

/// The proxy variables support::http would obey for an http address and must not: HTTPS_PROXY and
/// ALL_PROXY are not about http, and no proxy can reach this machine's own loopback for us.
fn misleading_proxies(address: &str) -> &'static [&'static str] {
    const NAMES: [&str; 6] = [
        "ALL_PROXY",
        "all_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ];
    let local = ["127.", "localhost:", "localhost/", "[::1]"];
    let local = address == "localhost" || local.iter().any(|name| address.starts_with(name));
    &NAMES[..if local { 6 } else { 4 }]
}

fn verdict(base: &str, app: &str, node: &str, timeout: f64) -> Json {
    let refused = |error: String| {
        vec![
            set("success", Json::Bool(false)),
            set("app", string(app)),
            set("fired", Json::Bool(false)),
            set("launched", Json::Bool(false)),
            set("error", Json::Str(error)),
        ]
    };
    match ask(base, app, node, timeout) {
        Ok(Json::Dict(mut out)) => {
            if !out.iter().any(|row| row.0 == "app") {
                out.push(set("app", string(app)));
            }
            // The request ran; `launched` carries the verdict.
            put(&mut out, "success", Json::Bool(true));
            Json::Dict(out)
        }
        Ok(_) => Json::Dict(refused("daemon returned non-object".into())),
        Err(error) => {
            let mut out = refused(format!(
                "daemon-agent os_control unavailable: {error} (fall back to open_app + verify_launch)"
            ));
            out.push(set("checked_by", string("mios-os-control")));
            Json::Dict(out)
        }
    }
}

fn ask(base: &str, app: &str, node: &str, timeout: f64) -> Outcome<Json> {
    let request = Json::Dict(vec![
        set("action", string("launch")),
        set("app", string(app)),
        set("node", string(node)),
    ]);
    let reply = http(
        "POST",
        &format!("{base}/os_control"),
        &[
            ("Content-Type", "application/json"),
            ("Accept", "application/json"),
        ],
        Some(request.dumps(false, true).as_bytes()),
        Duration::try_from_secs_f64(timeout)?,
    )?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    Json::parse(&String::from_utf8_lossy(&reply.body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog() -> Table {
        r#"
[zed]
desc = "Zé"
sig = "a, b=\"x\"?, c"
tier = "RARE"
[zed.params.a]
default = "q"
enum = ["x", 1]
[zed.params.b]
type = "array"
default = 1.0
enum = [1, 2]
[alpha]
description = "first"
[alpha.params.k]
type = "integer"
[nodesc]
sig = "a"
"#
        .parse()
        .unwrap()
    }

    #[test]
    fn function_specs_match_the_captured_schema() {
        let rows = verbs(&catalog(), "all");
        let specs: Vec<_> = rows.iter().map(|(n, s)| function_spec(n, s)).collect();
        assert_eq!(
            Json::List(specs).dumps(false, true),
            concat!(
                r#"[{"name": "alpha", "description": "first", "parameters": {"type": "object", "#,
                r#""properties": {"k": {"type": "integer"}}, "required": []}}, "#,
                r#"{"name": "zed", "description": "Z\u00e9", "parameters": {"type": "object", "#,
                r#""properties": {"a": {"type": "string", "enum": ["x", 1], "default": "q"}, "#,
                r#""b": {"type": "array", "enum": [1, 2], "default": 1.0, "#,
                r#""items": {"type": "string"}}}, "required": ["a", "c"]}}]"#
            )
        );
        let names = |tier| verbs(&catalog(), tier).into_iter().map(|v| v.0);
        assert!(names("core").next().is_none());
        assert_eq!(names("common").collect::<Vec<_>>(), ["alpha"]);
    }

    #[test]
    fn doctor_reports_each_drift() {
        assert_eq!(
            problems(&verbs(&catalog(), "all")),
            [
                "alpha: has params but no sig (required args undeterminable)",
                r#"zed.a: default "q" not in enum ["x", 1]"#,
                "zed: required arg 'c' has no params block",
            ]
        );
        assert_eq!(problems(&[]), ["no [verbs.*] found in mios.toml"]);
    }

    #[test]
    fn window_defaults_keep_their_order_and_skip_tables() {
        let block = "zz = 1.5\ntile_gap_px = 3\n[nodes.x]\nendpoint = ''\n";
        assert_eq!(
            window_defaults(&block.parse().unwrap()).dumps(false, true),
            concat!(
                r#"{"default_position": "center", "default_monitor": 0, "tile_gap_px": 3, "#,
                r#""edge_margin_px": 0, "restore_if_running": true, "#,
                r#""focus_after_launch": true, "zz": 1.5}"#
            )
        );
    }

    #[test]
    fn skills_are_listed_by_full_file_name() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a.json", "a-b.json", ".hidden.json", "note.txt"] {
            std::fs::write(dir.path().join(name), "{}").unwrap();
        }
        assert_eq!(skill_names(dir.path().to_str().unwrap()), ["a-b", "a"]);
    }

    #[test]
    fn a_loopback_daemon_is_never_reached_through_a_proxy() {
        for (address, count) in [
            ("127.0.0.1:8740", 6),
            ("localhost", 6),
            ("[::1]:1", 6),
            ("localhost.example:1", 4),
            ("blade:8740", 4),
        ] {
            assert_eq!(misleading_proxies(address).len(), count, "{address}");
        }
    }

    #[test]
    fn a_launch_is_only_as_good_as_the_daemon_reply() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            for (status, body) in [
                (200, r#"{"success": false, "launched": true}"#),
                (200, "[1]"),
                (500, r#"{"launched": true}"#),
            ] {
                let mut request = server.recv().unwrap();
                let mut sent = String::new();
                request.as_reader().read_to_string(&mut sent).unwrap();
                assert_eq!(request.url(), "/os_control");
                assert_eq!(
                    sent,
                    r#"{"action": "launch", "app": "\u00e9", "node": "n1"}"#
                );
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
            }
        });
        let mut replies = (0..3).map(|_| verdict(&base, "é", "n1", 5.0).dumps(false, false));
        assert_eq!(
            replies.next().unwrap(),
            r#"{"success": true, "launched": true, "app": "é"}"#
        );
        for error in ["daemon returned non-object", "HTTP Error 500"] {
            let reply = replies.next().unwrap();
            assert!(reply.contains(error), "{reply}");
            assert!(reply.contains(r#""fired": false, "launched": false"#));
        }
        worker.join().unwrap();
        let reply = verdict(&base, "é", "n1", -1.0);
        assert_eq!(reply.get("launched"), Some(&Json::Bool(false)));
    }
}
