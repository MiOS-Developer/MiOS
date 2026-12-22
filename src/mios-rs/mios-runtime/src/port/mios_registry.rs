// AI-hint: The local package registry (list, verify, generate), agent-written durable memory, and the scheduled research runner.
// AI-related: usr/libexec/mios/mios-registry, usr/libexec/mios/mios-remember, usr/libexec/mios/mios-scheduled-research
use crate::support::{http, run, standard_flags, Json, Outcome, Reply};
use serde_json::json;
use std::{
    collections::BTreeSet,
    env, fs,
    hash::{BuildHasher, RandomState},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[
    ("mios-registry", registry_main),
    ("mios-remember", remember_main),
    ("mios-scheduled-research", research_main),
];

const DB: &str = "/usr/libexec/mios/mios-db";
const PROMPTS: &str = "/var/lib/mios/cron-director/prompts";
const REGISTRY_SCHEMA: &str = "mios-registry/v1";
const CHILD_LIMIT: Duration = Duration::from_secs(20);

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

/// Print without the panic println! raises when the reader has gone.
fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> Json {
    let rows = rows.into_iter();
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).collect())
}

fn line<'a>(rows: impl IntoIterator<Item = (&'a str, Json)>) -> String {
    dict(rows).dumps(false, true)
}

/// POST one JSON request.
fn post(url: &str, body: &serde_json::Value, limit: Duration) -> Outcome<Reply> {
    let kind = [("Content-Type", "application/json")];
    http("POST", url, &kind, Some(body.to_string().as_bytes()), limit)
}

type Parsed = (Vec<Option<String>>, Vec<String>);

/// argparse for `words` positionals and value-taking `known` options, unique prefixes and `--` included.
/// Err is the exit status once the usage has been printed.
fn parse(usage: &str, known: &[&str], words: usize, args: &[String]) -> Result<Parsed, i32> {
    let refuse = |why: String| {
        eprintln!("usage: {usage}\nerror: {why}");
        2
    };
    let find = |arg: &str| -> Vec<usize> {
        let name = arg.split('=').next().unwrap_or(arg);
        match known.iter().position(|k| *k == name) {
            Some(index) => vec![index],
            None if name.len() > 2 => (0..known.len())
                .filter(|index| known[*index].starts_with(name))
                .collect(),
            None => vec![],
        }
    };
    // A dash alone, a negative number or a dashed phrase is a value, not an option.
    let option = |arg: &str| {
        arg.len() > 1
            && arg.starts_with('-')
            && (!find(arg).is_empty() || !(arg.contains(' ') || arg.parse::<f64>().is_ok()))
    };
    let (mut values, mut rest) = (vec![None; known.len()], Vec::new());
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            rest.extend(args.by_ref().cloned());
        } else if !option(arg) {
            rest.push(arg.clone());
        } else if arg == "-h" || (arg.len() > 2 && "--help".starts_with(arg.as_str())) {
            say(&format!("usage: {usage}"));
            return Err(0);
        } else {
            let [index] = find(arg)[..] else {
                return Err(refuse(format!("unrecognized or ambiguous argument: {arg}")));
            };
            values[index] = match arg.split_once('=') {
                Some((_, value)) => Some(value.to_owned()),
                None => args.next().filter(|next| !option(next)).cloned(),
            };
            if values[index].is_none() {
                return Err(refuse(format!(
                    "argument {}: expected one value",
                    known[index]
                )));
            }
        }
    }
    if rest.len() != words {
        return Err(refuse(format!(
            "expected {words} positional argument(s), got {}",
            rest.len()
        )));
    }
    Ok((values, rest))
}

/// `parse` for a command whose only option must be given.
fn parse_one(
    usage: &str,
    option: &str,
    words: usize,
    args: &[String],
) -> Result<(String, Vec<String>), i32> {
    let (mut values, rest) = parse(usage, &[option], words, args)?;
    values.remove(0).map(|value| (value, rest)).ok_or_else(|| {
        eprintln!("usage: {usage}\nerror: {option} is required");
        2
    })
}

// ---- mios-registry

struct Registry {
    toml: String,
    dir: PathBuf,
    author: String,
    version: String,
    enabled: bool,
}

struct Package {
    kind: &'static str,
    name: String,
    manifest: Vec<(&'static str, String)>,
}

fn registry_main(args: &[String]) -> i32 {
    let doc = "mios-registry -- list / verify / generate the local MiOS package registry.";
    if let Some(code) = standard_flags("mios-registry", doc, args) {
        return code;
    }
    let toml = setting("MIOS_TOML", "/usr/share/mios/mios.toml");
    let asked = setting("MIOS_PACKAGE_REGISTRY", "");
    let registry = Registry {
        enabled: match asked.trim() {
            "" => switched_on(&toml),
            asked => truthy(asked),
        },
        toml,
        dir: setting("MIOS_PACKAGES_DIR", "/usr/share/mios/ai/v1/packages").into(),
        author: setting("MIOS_PACKAGE_AUTHOR", "mios"),
        version: setting("MIOS_PACKAGE_VERSION", "0.0.0"),
    };
    let command = args.first().map_or("list", String::as_str);
    let done = match command.trim().to_lowercase().as_str() {
        "list" => registry.list(),
        "verify" => registry.verify(),
        "generate" => registry.generate(),
        _ => {
            eprintln!("usage: mios-registry [list|verify|generate]");
            return 2;
        }
    };
    done.unwrap_or_else(|error| {
        eprintln!("[mios-registry] FAIL: {error}");
        1
    })
}

fn truthy(value: &str) -> bool {
    ["1", "true", "yes", "on"].contains(&value.trim().to_lowercase().as_str())
}

fn read(path: &Path) -> Outcome<String> {
    fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()).into())
}

fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Boolean(true) => "True".into(),
        toml::Value::Boolean(false) => "False".into(),
        other => other.to_string(),
    }
}

fn switched_on(toml: &str) -> bool {
    let data = read(Path::new(toml)).and_then(|text| Ok(text.parse::<toml::Table>()?));
    data.is_ok_and(|data| {
        data.get("ai")
            .and_then(|ai| ai.get("package_registry"))
            .is_some_and(|value| truthy(&plain(value)))
    })
}

impl Registry {
    fn file(&self) -> PathBuf {
        self.dir.join("registry.json")
    }

    /// Every verb, recipe and agent in the SSOT, by kind and name.
    fn packages(&self) -> Outcome<Vec<Package>> {
        let data: toml::Table = read(Path::new(&self.toml))?.parse()?;
        let mut packages = Vec::new();
        for (table, kind) in [
            ("agents", "agent"),
            ("recipes", "recipe"),
            ("verbs", "verb"),
        ] {
            let rows = data.get(table).and_then(toml::Value::as_table);
            for (name, spec) in rows.into_iter().flatten() {
                if !spec.is_table() || (kind == "verb" && spec.get("section").is_none()) {
                    continue;
                }
                let field = |key: &str| spec.get(key).map(plain).filter(|text| !text.is_empty());
                let manifest = [
                    (
                        "description",
                        field("desc").or_else(|| field("description")),
                    ),
                    ("section", field("section")),
                    ("tier", field("tier")),
                    ("permission", field("permission")),
                ];
                packages.push(Package {
                    kind,
                    name: name.clone(),
                    manifest: manifest
                        .into_iter()
                        .filter_map(|(key, value)| Some((key, value?)))
                        .collect(),
                });
            }
        }
        packages.sort_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
        Ok(packages)
    }

    fn index(&self, packages: &[Package]) -> Json {
        let (author, version) = (&self.author, &self.version);
        let rows = packages.iter().map(|package| {
            let name = &package.name;
            let path = format!("ai/v1/packages/{author}/{name}/{version}/mios-pkg.toml");
            dict([
                ("author", text(author)),
                ("name", text(name)),
                ("version", text(version)),
                ("kind", text(package.kind)),
                ("path", text(path)),
            ])
        });
        dict([
            ("object", text("mios.registry")),
            ("schema", text(REGISTRY_SCHEMA)),
            ("author", text(author)),
            ("version", text(version)),
            ("count", Json::Int(packages.len() as i64)),
            ("packages", Json::List(rows.collect())),
        ])
    }

    fn manifest(&self, package: &Package) -> String {
        let row =
            |(key, value): (&str, &str)| format!("{key} = {}\n", text(value).dumps(false, true));
        let head = [
            ("object", "mios.package"),
            ("schema", "mios-pkg/v1"),
            ("author", &self.author),
            ("name", &package.name),
            ("version", &self.version),
            ("kind", package.kind),
        ];
        let mut out: String = head.into_iter().map(row).collect();
        if !package.manifest.is_empty() {
            out.push_str("\n[manifest]\n");
            out.extend(
                package
                    .manifest
                    .iter()
                    .map(|(key, value)| row((key, value))),
            );
        }
        out
    }

    fn generate(&self) -> Outcome<i32> {
        if !self.enabled {
            say("[mios-registry] package_registry disabled (flag off) -- not materializing");
            return Ok(0);
        }
        let packages = self.packages()?;
        fs::create_dir_all(&self.dir)?;
        for package in &packages {
            let dir = self.dir.join(&self.author).join(&package.name);
            let dir = dir.join(&self.version);
            fs::create_dir_all(&dir)?;
            fs::write(dir.join("mios-pkg.toml"), self.manifest(package))?;
        }
        let index = self.index(&packages).pretty(2, true, false);
        fs::write(self.file(), index + "\n")?;
        say(&format!(
            "[mios-registry] materialized {} packages -> {}",
            packages.len(),
            self.dir.display()
        ));
        Ok(0)
    }

    fn list(&self) -> Outcome<i32> {
        if !self.file().is_file() {
            let hint = if self.enabled {
                "run: mios-registry generate"
            } else {
                "[ai].package_registry is off"
            };
            say(&format!(
                "[mios-registry] no registry materialized ({hint})."
            ));
            return Ok(0);
        }
        let index = Json::parse(&read(&self.file())?)?;
        let sound = match index.get("packages") {
            Some(Json::List(rows)) => rows.iter().all(|row| matches!(row, Json::Dict(_))),
            other => other.is_none() && matches!(index, Json::Dict(_)),
        };
        if !sound {
            return Err(format!("{}: not a package index", self.file().display()).into());
        }
        let mut out = String::new();
        for row in entries(&index) {
            let field = |key| row.get(key).and_then(Json::as_str).unwrap_or_default();
            out.push_str(&format!(
                "{:7} {}/{}@{}\n",
                field("kind"),
                field("author"),
                field("name"),
                field("version")
            ));
        }
        say(&format!("{out}-- {} packages", count(&index)));
        Ok(0)
    }

    fn verify(&self) -> Outcome<i32> {
        if !self.enabled {
            say("[mios-registry] package_registry disabled (flag off) -- nothing to verify.");
            return Ok(0);
        }
        if !self.file().is_file() {
            eprintln!(
                "[mios-registry] FAIL: flag on but registry.json absent (run: mios-registry generate)"
            );
            return Ok(1);
        }
        let committed = Json::parse(&read(&self.file())?)?;
        let drift = drift(&self.index(&self.packages()?), &committed);
        if drift.is_empty() {
            say(&format!(
                "[mios-registry] OK: registry in sync ({} packages).",
                count(&committed)
            ));
            return Ok(0);
        }
        eprintln!("[mios-registry] DRIFT: registry stale vs SSOT:");
        for row in drift.iter().take(40) {
            eprintln!("    {row}");
        }
        Ok(1)
    }
}

fn entries(index: &Json) -> &[Json] {
    match index.get("packages") {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

fn count(index: &Json) -> String {
    index
        .get("count")
        .map_or_else(|| "0".into(), |count| count.dumps(false, true))
}

fn drift(wanted: &Json, committed: &Json) -> Vec<String> {
    if !matches!(committed, Json::Dict(_)) {
        return vec!["committed registry index missing or unparseable".into()];
    }
    let keys = |index: &Json| -> BTreeSet<[String; 3]> {
        let rows = entries(index).iter().filter(|e| matches!(e, Json::Dict(_)));
        rows.map(|row| {
            ["kind", "name", "version"].map(|key| match row.get(key) {
                Some(Json::Str(value)) => value.clone(),
                Some(value) => value.dumps(false, true),
                None => "None".into(),
            })
        })
        .collect()
    };
    let (wanted, held) = (keys(wanted), keys(committed));
    let shown = |[kind, name, version]: &[String; 3]| format!("('{kind}', '{name}', '{version}')");
    let mut out: Vec<String> = wanted
        .difference(&held)
        .map(|key| {
            format!(
                "+ package {} in SSOT but not in committed registry",
                shown(key)
            )
        })
        .collect();
    out.extend(held.difference(&wanted).map(|key| {
        format!(
            "- package {} in committed registry but not in SSOT",
            shown(key)
        )
    }));
    if committed.get("schema").and_then(Json::as_str) != Some(REGISTRY_SCHEMA) {
        out.push(format!("committed registry schema != {REGISTRY_SCHEMA}"));
    }
    out
}

// ---- mios-remember

fn remember_main(args: &[String]) -> i32 {
    let port = setting("MIOS_PORTS_LLM_LIGHT", "8500");
    let endpoint = setting(
        "MIOS_RAG_EMBED_ENDPOINT",
        &format!("http://localhost:{port}"),
    );
    let (code, line) = remember(args, DB, endpoint.trim_end_matches('/'));
    if !line.is_empty() {
        say(&line);
    }
    code
}

/// Values travel to the database as bound parameters on mios-db's stdin, never inside the SQL.
fn query(db: &str, envelope: serde_json::Value) -> (bool, String) {
    let input = envelope.to_string();
    match run(
        &[db, "--pg-json"],
        Some(input.as_bytes()),
        Some(CHILD_LIMIT),
    ) {
        Ok(done) if !done.timed_out => (
            done.code == 0,
            String::from_utf8_lossy(&done.stdout).trim().to_owned(),
        ),
        _ => (false, String::new()),
    }
}

/// The rows of a json_agg answer; none when the database gave no JSON.
fn rows(answer: &str) -> Vec<Json> {
    match Json::parse(answer) {
        Ok(Json::List(rows)) => rows,
        _ => Vec::new(),
    }
}

/// The pgvector literal of a text, or None on any miss: memory is still stored without it.
fn embed(endpoint: &str, model: &str, fact: &str) -> Option<String> {
    let version = if endpoint.ends_with("/v1") { "" } else { "/v1" };
    let input: String = fact.chars().take(4000).collect();
    let reply = post(
        &format!("{endpoint}{version}/embeddings"),
        &json!({"model": model, "input": input}),
        CHILD_LIMIT,
    )
    .ok()
    .filter(|reply| reply.status < 400)?;
    let reply = Json::parse(std::str::from_utf8(&reply.body).ok()?).ok()?;
    let holder = match reply.get("data") {
        Some(Json::List(rows)) if !rows.is_empty() => &rows[0],
        _ => &reply,
    };
    let Some(Json::List(numbers)) = holder.get("embedding") else {
        return None;
    };
    let numbers: Option<Vec<String>> = numbers
        .iter()
        .map(|number| match number {
            Json::Int(value) => Some(format!("{:.6}", *value as f64)),
            Json::Float(value) => Some(format!("{value:.6}")),
            _ => None,
        })
        .collect();
    numbers
        .filter(|numbers| !numbers.is_empty())
        .map(|numbers| format!("[{}]", numbers.join(",")))
}

/// The fact without the "remember that" a caller tends to pass along.
fn bare_fact(fact: &str) -> String {
    let fact = fact.trim();
    let lower = fact.to_lowercase();
    let lead = [
        "please remember this fact:",
        "remember this fact:",
        "please remember that ",
        "remember that ",
        "please remember:",
        "remember:",
        "this fact:",
        "note that ",
        "fyi:",
    ]
    .iter()
    .find(|lead| lower.starts_with(**lead))
    .map_or(0, |lead| lead.len());
    let rest: String = fact.chars().skip(lead).collect();
    rest.trim().to_owned()
}

fn remember(args: &[String], db: &str, endpoint: &str) -> (i32, String) {
    remember_command(args, db, endpoint).unwrap_or_else(|code| (code, String::new()))
}

fn remember_command(args: &[String], db: &str, endpoint: &str) -> Result<(i32, String), i32> {
    const USAGE: &str = "mios-remember {add,list,forget,rollback,update} ...";
    let table = setting("MIOS_AGENT_MEMORY_TABLE", "agent_memory");
    let model = setting("MIOS_RAG_EMBED_MODEL", "nomic-embed-text");
    let (command, args) = args
        .split_first()
        .map_or(("", args), |(command, rest)| (command.as_str(), rest));
    let written = |ok: bool, key: String, more: Vec<(&str, Json)>| {
        let head = [
            ("ok", Json::Bool(ok)),
            ("op", text(command)),
            ("key", text(key)),
        ];
        (i32::from(!ok), line(head.into_iter().chain(more)))
    };
    match command {
        "add" => {
            let usage = "mios-remember add [--scope SCOPE] [--key KEY] [--source SOURCE] fact";
            let (values, rest) = parse(usage, &["--scope", "--key", "--source"], 1, args)?;
            let [scope, key, source] = [(0, "global"), (1, ""), (2, "agent")]
                .map(|(index, default)| values[index].clone().unwrap_or_else(|| default.into()));
            let fact = bare_fact(&rest[0]);
            if fact.is_empty() {
                let refused = [("ok", Json::Bool(false)), ("error", text("empty fact"))];
                return Ok((2, line(refused)));
            }
            let key = match key.trim() {
                "" => format!("m{}", RandomState::new().hash_one(&fact) % 10_000_000_000),
                key => key.to_owned(),
            };
            let retire = json!({
                "sql": format!("UPDATE {table} SET valid_to = now() WHERE mem_key = $1 AND scope = $2 AND valid_to IS NULL"),
                "params": [key, scope],
            });
            let insert = match embed(endpoint, &model, &fact) {
                Some(vector) => json!({
                    "sql": format!("INSERT INTO {table} (fact, scope, mem_key, source, emb, emb_model, emb_version) VALUES ($1, $2, $3, $4, $5::vector, $6, $7)"),
                    "params": [fact, scope, key, source, vector, model, setting("MIOS_EMB_VERSION", "nomic-768-v1")],
                }),
                None => json!({
                    "sql": format!("INSERT INTO {table} (fact, scope, mem_key, source) VALUES ($1, $2, $3, $4)"),
                    "params": [fact, scope, key, source],
                }),
            };
            let (ok, _) = query(db, json!({"statements": [retire, insert]}));
            let more = vec![("scope", text(scope)), ("stored", Json::Bool(ok))];
            Ok(written(ok, key, more))
        }
        "list" => {
            let usage = "mios-remember list [--scope SCOPE] [--limit LIMIT]";
            let (values, _) = parse(usage, &["--scope", "--limit"], 0, args)?;
            let limit = values[1].as_deref().unwrap_or("30").trim();
            let limit: i64 = limit.parse().map_err(|_| {
                eprintln!("usage: {usage}\nerror: argument --limit: not a whole number: {limit}");
                2
            })?;
            let scope = values[0].as_deref().filter(|scope| !scope.is_empty());
            let filter = scope.map_or("", |_| "WHERE scope = $1 ");
            let (_, answer) = query(
                db,
                json!({
                    "sql": format!("SELECT coalesce(json_agg(row_to_json(t)),'[]') FROM (SELECT mem_key AS key, scope, fact, source FROM {table} {filter}ORDER BY ts DESC LIMIT {limit}) t;"),
                    "params": scope.into_iter().collect::<Vec<_>>(),
                }),
            );
            let memories = rows(&answer);
            Ok((
                0,
                line([
                    ("ok", Json::Bool(true)),
                    ("count", Json::Int(memories.len() as i64)),
                    ("memories", Json::List(memories)),
                ]),
            ))
        }
        "forget" => {
            let (key, _) = parse_one("mios-remember forget --key KEY", "--key", 0, args)?;
            let sql = format!("DELETE FROM {table} WHERE mem_key = $1;");
            let (ok, _) = query(db, json!({"sql": sql, "params": [key]}));
            Ok(written(ok, key, vec![]))
        }
        "update" => {
            let usage = "mios-remember update --key KEY fact";
            let (key, rest) = parse_one(usage, "--key", 1, args)?;
            let fact = &rest[0];
            let sql = format!("SELECT coalesce(json_agg(1),'[]') FROM {table} WHERE mem_key = $1;");
            let matched = rows(&query(db, json!({"sql": sql, "params": [key]})).1).len() as i64;
            let counts = |updated| {
                vec![
                    ("updated", Json::Int(updated)),
                    ("matched", Json::Bool(matched > 0)),
                ]
            };
            if matched == 0 {
                let mut more = counts(0);
                more.push(("error", text("no_such_key")));
                return Ok(written(false, key, more));
            }
            let change = match embed(endpoint, &model, fact) {
                Some(vector) => json!({
                    "sql": format!("UPDATE {table} SET fact = $1, emb = $2::vector, ts = now() WHERE mem_key = $3;"),
                    "params": [fact, vector, key],
                }),
                None => json!({
                    "sql": format!("UPDATE {table} SET fact = $1, ts = now() WHERE mem_key = $2;"),
                    "params": [fact, key],
                }),
            };
            let (ok, _) = query(db, change);
            Ok(written(ok, key, counts(if ok { matched } else { 0 })))
        }
        // Accepted and does nothing, as it always has: no statement for it was ever written.
        "rollback" => {
            let usage = "mios-remember rollback --to_timestamp TO_TIMESTAMP";
            parse_one(usage, "--to_timestamp", 0, args)?;
            Ok((0, String::new()))
        }
        "-h" | "--help" => Ok((0, format!("usage: {USAGE}"))),
        _ => {
            eprintln!("usage: {USAGE}\nerror: a command is required, not '{command}'");
            Err(2)
        }
    }
}

// ---- mios-scheduled-research

fn research_main(args: &[String]) -> i32 {
    let url = setting(
        "MIOS_SCHED_PIPE_URL",
        "http://127.0.0.1:8700/v1/chat/completions",
    );
    let (code, line) = research(args, &url, "mios-discord-send");
    if !line.is_empty() {
        say(&line);
    }
    code
}

fn ask(url: &str, prompt: &str) -> Outcome<String> {
    let limit = setting("MIOS_SCHED_TIMEOUT", "240").trim().parse()?;
    let bounded = setting("MIOS_SCHED_BOUNDED", "true").to_lowercase();
    let mut request = json!({
        "model": setting("MIOS_SCHED_MODEL", "mios-agent"),
        "stream": false,
        "messages": [{"role": "user", "content": prompt}],
    });
    if !["false", "0", "no"].contains(&bounded.as_str()) {
        request["metadata"] = json!({"mios_autonomous": true});
    }
    let reply = post(url, &request, Duration::try_from_secs_f64(limit)?)?;
    if reply.status >= 400 {
        return Err(format!("HTTP Error {}", reply.status).into());
    }
    let reply = Json::parse(&String::from_utf8_lossy(&reply.body))?;
    let message = match reply.get("choices") {
        Some(Json::List(choices)) => choices.first().and_then(|first| first.get("message")),
        _ => None,
    };
    match message.and_then(|message| message.get("content")) {
        Some(Json::Str(answer)) => Ok(answer.trim().to_owned()),
        Some(_) => Err("the answer's content is not text".into()),
        None => Ok(String::new()),
    }
}

fn research(args: &[String], url: &str, sender: &str) -> (i32, String) {
    let usage = "mios-scheduled-research --rule RULE";
    let rule = match parse_one(usage, "--rule", 0, args) {
        Ok((rule, _)) => rule,
        Err(code) => return (code, String::new()),
    };
    let failed = |error: String| {
        let rows = [
            ("success", Json::Bool(false)),
            ("rule", text(&rule)),
            ("error", text(error)),
        ];
        (1, line(rows))
    };
    let prompt = match read(&Path::new(PROMPTS).join(format!("{rule}.txt"))) {
        Ok(prompt) => prompt.trim().to_owned(),
        Err(error) => return failed(format!("no prompt file: {error}")),
    };
    if prompt.is_empty() {
        return failed("empty prompt".into());
    }
    let start: String = prompt.chars().take(120).collect();
    say(&format!(
        "[mios-scheduled-research] rule={rule} running: {start}"
    ));
    let answer = match ask(url, &prompt) {
        Ok(answer) if answer.is_empty() => return failed("empty answer".into()),
        Ok(answer) => answer,
        Err(error) => return failed(format!("pipe call failed: {error}")),
    };
    let stamp = chrono::Local::now().format("%Y-%m-%d %H:%M");
    let post = format!("\u{1F4C5} Scheduled research — {rule} — {stamp}\n\n{answer}");
    let post: String = post.chars().take(1990).collect();
    let (posted, detail) = match run(&[sender, &post], None, Some(CHILD_LIMIT)) {
        Ok(done) if done.timed_out => (false, format!("{sender} timed out")),
        Ok(done) => {
            let said = if done.stdout.is_empty() {
                &done.stderr
            } else {
                &done.stdout
            };
            let said = String::from_utf8_lossy(said).trim().to_owned();
            (done.code == 0, said)
        }
        Err(error) => (false, format!("{sender}: {error}")),
    };
    let rows = [
        ("success", Json::Bool(posted)),
        ("rule", text(&rule)),
        ("answer_chars", Json::Int(answer.chars().count() as i64)),
        ("discord", text(detail)),
    ];
    (i32::from(!posted), line(rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    /// A loopback server that answers every request with one body and status.
    fn server(status: u16, body: &'static str) -> String {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        std::thread::spawn(move || {
            for request in server.incoming_requests() {
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                let _ = request.respond(reply);
            }
        });
        url
    }

    #[test]
    fn registry_materializes_and_reports_drift() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join("mios.toml");
        let ssot = r#"
            [ai]
            package_registry = true
            [verbs.zed]
            section = "s"
            desc = "café"
            [verbs.unfiled]
            desc = "no section"
            [agents.a]
        "#;
        fs::write(&toml, ssot).unwrap();
        let toml = toml.display().to_string();
        assert!(switched_on(&toml) && !switched_on("/nonexistent"));
        let mut registry = Registry {
            toml,
            dir: dir.path().join("out"),
            author: "mios".into(),
            version: "1".into(),
            enabled: false,
        };
        assert_eq!(registry.generate().unwrap(), 0);
        assert!(!registry.dir.exists(), "a dormant registry writes nothing");
        registry.enabled = true;
        assert_eq!(registry.verify().unwrap(), 1);
        assert_eq!(registry.generate().unwrap(), 0);
        assert_eq!(
            fs::read_to_string(registry.dir.join("mios/zed/1/mios-pkg.toml")).unwrap(),
            "object = \"mios.package\"\nschema = \"mios-pkg/v1\"\nauthor = \"mios\"\nname = \"zed\"\n\
             version = \"1\"\nkind = \"verb\"\n\n[manifest]\ndescription = \"caf\\u00e9\"\nsection = \"s\"\n"
        );
        assert_eq!(registry.verify().unwrap(), 0);
        let held = r#"{"schema":"x","packages":[{"kind":"verb","name":"zed","version":"1"},{"kind":"verb"}]}"#;
        let wanted = registry.index(&registry.packages().unwrap());
        assert_eq!(
            drift(&wanted, &Json::parse(held).unwrap()),
            [
                "+ package ('agent', 'a', '1') in SSOT but not in committed registry",
                "- package ('verb', 'None', 'None') in committed registry but not in SSOT",
                "committed registry schema != mios-registry/v1",
            ]
        );
        assert_eq!(registry.list().unwrap(), 0);
        for broken in ["[]", r#"{"packages":null}"#, r#"{"packages":[1]}"#, "{"] {
            fs::write(registry.file(), broken).unwrap();
            assert!(registry.list().is_err(), "{broken}");
        }
        registry.toml = "/nonexistent".into();
        assert!(registry.generate().is_err());
    }

    #[test]
    fn memory_and_research_send_what_they_should_and_report_failures() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        // Stands in for mios-db and for the sender. Written by a child: a parallel test's fork cannot then
        // hold it open and make exec fail as busy.
        let (stub, log) = (path("stub"), path("stub.log"));
        let body = r#"#!/bin/sh
case "$1" in
--pg-json) cat >> "$0.log"; echo >> "$0.log"; echo '[1, 1]';;
*) printf %s "$1" > "$0.post"; echo ' no token ' >&2; exit 3;;
esac
"#;
        let write = ["sh", "-c", "cat > \"$0\" && chmod 755 \"$0\"", &stub];
        assert_eq!(run(&write, Some(body.as_bytes()), None).unwrap().code, 0);

        let up = server(200, r#"{"data":[{"embedding":[0.5,-1,1e-7,0.12345650]}]}"#);
        let down = server(500, "{}");
        let gone = "http://127.0.0.1:1";
        let evil = "Please remember that x'); DROP TABLE t;--";
        let scope = "global'; delete from person; --";
        // Values are bound, never part of the SQL, and a missing embedding does not stop a write.
        for (words, endpoint, line, sent) in [
            (
                &["add", evil, "--key", "k", "--scope", scope][..],
                up.as_str(),
                r#"{"ok": true, "op": "add", "key": "k", "scope": "global'; delete from person; --", "stored": true}"#,
                &[
                    r#"{"statements":[{"sql":"UPDATE agent_memory SET valid_to = now() WHERE mem_key = $1 AND scope = $2 AND valid_to IS NULL","params":["k","global'; delete from person; --"]},{"sql":"INSERT INTO agent_memory (fact, scope, mem_key, source, emb, emb_model, emb_version) VALUES ($1, $2, $3, $4, $5::vector, $6, $7)","params":["x'); DROP TABLE t;--","global'; delete from person; --","k","agent","[0.500000,-1.000000,0.000000,0.123456]","nomic-embed-text","nomic-768-v1"]}]}"#,
                ][..],
            ),
            (
                &["update", "--key", "k", "new"],
                &down,
                r#"{"ok": true, "op": "update", "key": "k", "updated": 2, "matched": true}"#,
                &[
                    r#"{"sql":"SELECT coalesce(json_agg(1),'[]') FROM agent_memory WHERE mem_key = $1;","params":["k"]}"#,
                    r#"{"sql":"UPDATE agent_memory SET fact = $1, ts = now() WHERE mem_key = $2;","params":["new","k"]}"#,
                ],
            ),
            (
                &["list", "--scope", "global", "--limit", "5"],
                gone,
                r#"{"ok": true, "count": 2, "memories": [1, 1]}"#,
                &[
                    r#"{"sql":"SELECT coalesce(json_agg(row_to_json(t)),'[]') FROM (SELECT mem_key AS key, scope, fact, source FROM agent_memory WHERE scope = $1 ORDER BY ts DESC LIMIT 5) t;","params":["global"]}"#,
                ],
            ),
            (
                &["forget", "--key", "k"],
                gone,
                r#"{"ok": true, "op": "forget", "key": "k"}"#,
                &[r#"{"sql":"DELETE FROM agent_memory WHERE mem_key = $1;","params":["k"]}"#],
            ),
        ] {
            let _ = fs::remove_file(&log);
            let done = remember(&args(words), &stub, endpoint);
            assert_eq!(done, (0, line.to_string()), "{words:?}");
            let logged = fs::read_to_string(&log).unwrap();
            assert_eq!(logged.lines().collect::<Vec<_>>(), sent, "{words:?}");
        }
        for (words, code, line) in [
            (
                &["list"][..],
                0,
                r#"{"ok": true, "count": 0, "memories": []}"#,
            ),
            (
                &["update", "--key", "k", "n"],
                1,
                r#"{"ok": false, "op": "update", "key": "k", "updated": 0, "matched": false, "error": "no_such_key"}"#,
            ),
            (
                &["add", "-x y", "--key", "-3"],
                1,
                r#"{"ok": false, "op": "add", "key": "-3", "scope": "global", "stored": false}"#,
            ),
            (
                &["add", "fyi:"],
                2,
                r#"{"ok": false, "error": "empty fact"}"#,
            ),
            (&["add", "-x"], 2, ""),
            (&["add", "x", "--s", "q"], 2, ""),
            (&["add", "x", "--key", "-z"], 2, ""),
            (&["list", "--limit", "abc"], 2, ""),
            (&["forget"], 2, ""),
            (&["nope"], 2, ""),
        ] {
            let done = remember(&args(words), "/nonexistent", gone);
            assert_eq!(done, (code, line.to_string()), "{words:?}");
        }
        // A log of its own, so that the INSERT below can only be the one without an embedding.
        let _ = fs::remove_file(&log);
        for words in [
            &["add", "x"][..],
            &["list"],
            &["update", "--key", "k", "n"],
            &["forget", "--key", "k"],
        ] {
            assert_eq!(remember(&args(words), &stub, gone).0, 0, "{words:?}");
        }
        let used = fs::read_to_string(&log).unwrap();
        assert_eq!(
            crate::port::mios_backup_pgvector::allowed("mios_agents", &used),
            ["DELETE", "INSERT", "SELECT", "UPDATE"].map(|verb| format!("{verb} agent_memory"))
        );

        let rule = path("r");
        fs::write(path("r.txt"), " study \n").unwrap();
        for (status, body, rest) in [
            (
                200,
                r#"{"choices":[{"message":{"content":" caf\u00e9 "}}]}"#,
                r#""answer_chars": 4, "discord": "no token""#,
            ),
            (
                200,
                r#"{"choices":[{"message":{"content":null}}]}"#,
                r#""error": "pipe call failed: the answer's content is not text""#,
            ),
            (200, r#"{"choices":[]}"#, r#""error": "empty answer""#),
            (500, "", r#""error": "pipe call failed: HTTP Error 500""#),
        ] {
            let done = research(&args(&["--rule", &rule]), &server(status, body), &stub);
            let line = format!(r#"{{"success": false, "rule": "{rule}", {rest}}}"#);
            assert_eq!(done, (1, line), "{rest}");
        }
        let post = fs::read_to_string(path("stub.post")).unwrap();
        assert!(post.starts_with(&format!("\u{1F4C5} Scheduled research — {rule} — ")));
        assert!(post.ends_with("\n\ncafé"));
    }
}
