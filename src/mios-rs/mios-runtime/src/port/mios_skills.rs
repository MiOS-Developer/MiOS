// AI-hint: The skill catalog command: mines repeated tool-call sequences into skills, runs, promotes, demotes, imports and exports them, and writes the tool catalog other agents read.
// AI-related: usr/libexec/mios/mios-skills, usr/libexec/mios/mios-db, usr/share/mios/skills, usr/lib/systemd/system/mios-skills-miner.service
use crate::{
    shared::mios_agent_helpers::pg_rows,
    support::{float_repr, http, run, Json, Outcome, Reply},
};
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    str::FromStr,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-skills", main)];

const USAGE: &str = "usage: mios-skills [-h] COMMAND ...

  mine [--window HOURS] [--min-length N] [--max-length N] [--min-support N]
                         find repeated tool-call sequences and store them as skills
  list [--status candidate|promoted|retired|all] [--source mined|operator|import|all] [--json]
  show NAME              print one skill as JSON
  promote NAME [--param KEY=VALUE]... [--session ID] [--dgm]
                         make a skill runnable, after the replay gate when that is on
  retire NAME            hide a skill
  reap [--apply]         demote promoted skills below the success floor (dry run without --apply)
  delete NAME            remove the row
  run NAME [--param KEY=VALUE]... [--session ID]
                         run a skill through agent-pipe
  import [--source DIR|-]
                         load JSON templates from the catalog directories, DIR or stdin
  export [--name NAME]   print skills as NDJSON
  openai-tools           print the tool schemas of the promoted skills
  export-catalog [--path FILE]
                         write those schemas to the shared catalog file";

const COLUMNS: &str =
    "SELECT name, description, body, source, status, support, confidence, version FROM skill";

/// A command: its positional count, its options that take a value, its flags and its code.
type Command = (
    usize,
    &'static [&'static str],
    &'static [&'static str],
    fn(&Settings, &Args) -> Outcome<i32>,
);

fn command(name: &str) -> Option<Command> {
    Some(match name {
        "mine" => (
            0,
            &["--window", "--min-length", "--max-length", "--min-support"],
            &[],
            mine,
        ),
        "list" => (0, &["--status", "--source"], &["--json"], list),
        "show" => (1, &[], &[], show),
        "promote" => (1, &["--param", "--session"], &["--dgm"], promote),
        "retire" => (1, &[], &[], |_, args| Ok(set_status(&args.name, "retired"))),
        "reap" => (0, &[], &["--apply"], reap),
        "delete" => (1, &[], &[], delete),
        "run" => (1, &["--param", "--session"], &[], run_skill),
        "import" => (0, &["--source"], &[], import),
        "export" => (0, &["--name"], &[], export),
        "openai-tools" => (0, &[], &[], |_, _| {
            say(&promoted_tools().pretty(2, false, true))
        }),
        "export-catalog" => (0, &["--path"], &[], export_catalog),
        _ => return None,
    })
}

fn main(args: &[String]) -> i32 {
    let refuse = |why: String| {
        note(&format!(
            "mios-skills: error: {why} (see mios-skills --help)"
        ));
        2
    };
    let Some(name) = args.first() else {
        return refuse("a command is required".into());
    };
    if is_help(name) {
        return say(USAGE).unwrap_or(1);
    }
    let Some(spec) = command(name) else {
        return refuse(format!("no command named '{name}'"));
    };
    let args = match parse(&spec, &args[1..]) {
        Ok(Some(args)) => args,
        Ok(None) => return say(USAGE).unwrap_or(1),
        Err(why) => return refuse(why),
    };
    Settings::load()
        .and_then(|settings| spec.3(&settings, &args))
        .unwrap_or_else(|why| {
            note(&format!("mios-skills: {why}"));
            1
        })
}

#[derive(Default)]
struct Args {
    name: String,
    given: Vec<(&'static str, String)>,
}

impl Args {
    fn has(&self, option: &str) -> bool {
        self.given.iter().any(|given| given.0 == option)
    }
    /// The last value given, when it is not empty.
    fn value(&self, option: &str) -> Option<&str> {
        let last = self.given.iter().rev().find(|given| given.0 == option);
        last.map(|given| given.1.as_str())
            .filter(|value| !value.is_empty())
    }
    fn number(&self, option: &str, default: i64) -> Outcome<i64> {
        self.value(option)
            .map_or(Ok(default), |text| number(option, text))
    }
    /// The `--param KEY=VALUE` list as a dict.
    fn params(&self) -> Json {
        let mut params: Vec<(String, Json)> = Vec::new();
        for (_, text) in self.given.iter().filter(|given| given.0 == "--param") {
            let Some((key, value)) = text.split_once('=') else {
                note(&format!(
                    "mios-skills: skipping malformed --param '{text}' (expected key=value)"
                ));
                continue;
            };
            let (key, value) = (key.trim(), Json::Str(value.into()));
            match params.iter_mut().find(|param| param.0 == key) {
                Some(param) => param.1 = value,
                None => params.push((key.into(), value)),
            }
        }
        Json::Dict(params)
    }
}

fn is_help(arg: &str) -> bool {
    arg == "-h" || (arg.len() > 2 && "--help".starts_with(arg))
}

/// argparse's rules: options anywhere, `--opt=value`, unique prefixes, `--`. None asks for the help.
fn parse(&(words, valued, flags, _): &Command, args: &[String]) -> Result<Option<Args>, String> {
    // A dash alone, a negative number or a dashed phrase is a value, not an option.
    let dashed = |arg: &str| {
        arg.len() > 1
            && arg.starts_with('-')
            && (!arg.contains(' ') || arg.contains('='))
            && arg.parse::<f64>().is_err()
    };
    let (mut out, mut names) = (Args::default(), Vec::new());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            names.extend(rest.by_ref());
        } else if !dashed(arg) {
            names.push(arg);
        } else if is_help(arg) {
            return Ok(None);
        } else {
            let (asked, inline) = match arg.split_once('=') {
                Some((asked, value)) => (asked, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let all = || valued.iter().chain(flags);
            let mut like = all().filter(|known| asked.len() > 2 && known.starts_with(asked));
            let option = match (all().find(|known| **known == asked), like.next()) {
                (Some(exact), _) => *exact,
                (None, Some(only)) if like.next().is_none() => *only,
                _ => return Err(format!("unrecognized or ambiguous argument: {arg}")),
            };
            let value = if flags.contains(&option) {
                if inline.is_some() {
                    return Err(format!("argument {option}: takes no value"));
                }
                String::new()
            } else {
                inline
                    .or_else(|| {
                        rest.next()
                            .filter(|next| *next != "--" && !dashed(next))
                            .cloned()
                    })
                    .ok_or_else(|| format!("argument {option}: expected one value"))?
            };
            out.given.push((option, value));
        }
    }
    if names.len() != words {
        return Err(format!("expected {words} name(s), got {}", names.len()));
    }
    if let Some(name) = names.first() {
        out.name = name.to_string();
    }
    Ok(Some(out))
}

struct Settings {
    pipe: String,
    min_length: i64,
    max_length: i64,
    min_support: i64,
    window_hours: i64,
    auto_promote: f64,
    min_rate: f64,
    min_samples: i64,
    seed_dir: String,
    local_dir: String,
    /// How many replays must all succeed before a promotion, for (ordinary, --dgm); None is no gate.
    replays: Option<(i64, i64)>,
}

impl Settings {
    fn load() -> Outcome<Self> {
        let path =
            |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
        let pipe = path("MIOS_AGENT_PIPE_ENDPOINT", "http://localhost:8700/v1");
        let pipe = pipe.trim_end_matches('/');
        let replays = (
            env("MIOS_RELIABILITY_PASS_AND_K_COUNT", 3)?,
            env("MIOS_RELIABILITY_PASS_AND_K_DGM_COUNT", 5)?,
        );
        let gate = path("MIOS_RELIABILITY_GATE_ENABLED", "").to_lowercase();
        let gated = !["0", "false", "no", "off", ""].contains(&gate.trim());
        Ok(Self {
            pipe: pipe.strip_suffix("/v1").unwrap_or(pipe).to_owned(),
            min_length: env("MIOS_SKILLS_MIN_LENGTH", 2)?,
            max_length: env("MIOS_SKILLS_MAX_LENGTH", 8)?,
            min_support: env("MIOS_SKILLS_MIN_SUPPORT", 3)?,
            window_hours: env("MIOS_SKILLS_WINDOW_HOURS", 168)?,
            auto_promote: env("MIOS_SKILLS_AUTO_PROMOTE_THRESHOLD", 0.85)?,
            min_rate: env("MIOS_SKILLS_MIN_SUCCESS_RATE", 0.7)?,
            min_samples: env("MIOS_SKILLS_MIN_SUCCESS_SAMPLES", 3)?,
            seed_dir: path("MIOS_SKILLS_SEED_CATALOG_DIR", "/usr/share/mios/skills"),
            local_dir: path("MIOS_SKILLS_LOCAL_CATALOG_DIR", "/var/lib/mios/skills"),
            replays: gated.then_some(replays),
        })
    }
}

fn env<T: FromStr>(name: &str, default: T) -> Outcome<T> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => number(name, &value),
        _ => Ok(default),
    }
}

fn number<T: FromStr>(name: &str, value: &str) -> Outcome<T> {
    let parsed = value.trim().parse();
    parsed.map_err(|_| format!("{name} is not a valid number: '{value}'").into())
}

/// A line on stdout; a closed or full stdout is a failure of the command.
fn say(text: &str) -> Outcome<i32> {
    writeln!(std::io::stdout(), "{text}")?;
    Ok(0)
}

fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// `str(value)`, with nothing for a null or missing one.
fn shown(value: Option<&Json>) -> String {
    match value {
        None | Some(Json::Null) => String::new(),
        Some(Json::Str(text)) => text.clone(),
        Some(other) => other.dumps(false, false),
    }
}

/// Python's truth of a value.
fn truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(value) => *value,
        Json::Int(value) => *value != 0,
        Json::Float(value) => *value != 0.0,
        Json::Str(value) => !value.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
    }
}

fn filled<'a>(row: &'a Json, key: &str) -> Option<&'a Json> {
    row.get(key).filter(|value| truthy(value))
}

fn list_of<'a>(row: &'a Json, key: &str) -> &'a [Json] {
    match row.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// One write through `mios-db --pg-json`, values bound out of band. A failure is not reported.
fn pg_exec(sql: &str, params: Vec<Json>) {
    let db = std::env::var("MIOS_DB_BIN").unwrap_or_else(|_| "/usr/libexec/mios/mios-db".into());
    let request = dict([("sql", text(sql)), ("params", Json::List(params))]).dumps(false, true);
    let _ = run(
        &[&db, "--pg-json"],
        Some(request.as_bytes()),
        Some(Duration::from_secs(15)),
    );
}

fn find_skill(name: &Json) -> Option<Json> {
    let sql = "SELECT id FROM skill WHERE name = $1 LIMIT 1";
    pg_rows(sql, std::slice::from_ref(name)).into_iter().next()
}

/// The share of a skill's recent closed runs that succeeded, and how many there were. Too little
/// history, or none readable, counts as a full success so that it never blocks a skill.
fn success_rate(settings: &Settings, name: &str) -> (f64, usize) {
    let found = find_skill(&text(name));
    let id = shown(found.as_ref().and_then(|row| row.get("id")));
    if id.is_empty() {
        return (1.0, 0);
    }
    let sql = format!(
        "SELECT success FROM skill_invocation WHERE skill::text = $1 \
         AND ts > now() - interval '{} hours'",
        settings.window_hours
    );
    rate_of(&pg_rows(&sql, &[text(&id)]), settings.min_samples)
}

fn rate_of(runs: &[Json], min_samples: i64) -> (f64, usize) {
    let closed = runs.iter().filter_map(|row| row.get("success"));
    let closed: Vec<_> = closed.filter(|value| **value != Json::Null).collect();
    let total = closed.len();
    if total == 0 || (total as i64) < min_samples {
        return (1.0, total);
    }
    let good = closed.into_iter().filter(|value| truthy(value)).count();
    (good as f64 / total as f64, total)
}

/// `named` holds name, description, source and status.
fn insert_skill(named: [Json; 4], body: &Json, support: i64, confidence: f64) {
    let [name, description, source, status] = named;
    let sql = format!(
        "INSERT INTO skill (name, description, body, source, status, support, confidence, version, \
         created_at) VALUES ($1, $2, $3::jsonb, $4, $5, {support}, {}, 1, now());",
        float_repr(confidence)
    );
    let body = Json::Str(body.dumps(false, true));
    pg_exec(&sql, vec![name, description, body, source, status]);
}

fn mine(settings: &Settings, args: &Args) -> Outcome<i32> {
    let window = args.number("--window", settings.window_hours)?;
    let shortest = args.number("--min-length", settings.min_length)?;
    let longest = args.number("--max-length", settings.max_length)?;
    let support = args.number("--min-support", settings.min_support)?;
    // Sub-agent dispatches are not real verb chains.
    let rows = pg_rows(
        &format!(
            "SELECT id, session_id AS session, ts, tool, args, success FROM tool_call \
             WHERE ts > now() - interval '{window} hours' \
             AND (success = true OR success IS NULL) AND tool NOT LIKE 'agent:%' \
             ORDER BY ts ASC LIMIT 5000"
        ),
        &[],
    );
    if rows.is_empty() {
        note(&format!("mios-skills: no tool_call rows in last {window}h"));
        return Ok(0);
    }
    let sessions = sessions(&rows);
    note(&format!(
        "mios-skills: mining {} tool_calls across {} session-buckets \
         (N in [{shortest},{longest}], min_support={support})",
        rows.len(),
        sessions.len()
    ));
    let (mut mined, mut promoted, mut known) = (0, 0, 0);
    for found in patterns(&sessions, shortest, longest, support) {
        let name = format!("mined-{}", found.verbs.join("-").replace('_', ""));
        if find_skill(&text(&name)).is_some() {
            known += 1;
            continue;
        }
        let confidence: f64 = {
            let share = found.witnesses as f64 / sessions.len() as f64;
            format!("{share:.3}").parse()?
        };
        let sure = settings.auto_promote > 0.0
            && confidence >= settings.auto_promote
            && success_rate(settings, &name).0 >= settings.min_rate;
        let status = if sure { "promoted" } else { "candidate" };
        promoted += i32::from(sure);
        let description = format!("mined: {}", found.verbs.join(" -> "));
        let named = [name.as_str(), &description, "mined", status].map(text);
        insert_skill(named, &found.body, found.support, confidence);
        mined += 1;
        note(&format!(
            "  [+] {name}  support={}  confidence={}  status={status}",
            found.support,
            float_repr(confidence)
        ));
    }
    note(&format!(
        "mios-skills: mined {mined} new candidate(s); {promoted} auto-promoted; \
         {known} duplicate(s) skipped"
    ));
    Ok(0)
}

type Call<'a> = (&'a str, Json);

/// The calls of each session in time order. Calls without a session split wherever ten minutes pass.
fn sessions(rows: &[Json]) -> Vec<Vec<Call<'_>>> {
    let mut named: Vec<Vec<Call>> = Vec::new();
    let (mut places, mut loose) = (HashMap::new(), Vec::<Vec<Call>>::new());
    let mut last = 0;
    for row in rows {
        let verb = row.get("tool").and_then(Json::as_str).unwrap_or("");
        let args = match row.get("args") {
            Some(Json::Str(text)) => Json::parse(text).unwrap_or(Json::Null),
            Some(args) => args.clone(),
            None => Json::Null,
        };
        if let Some(session) = filled(row, "session") {
            let place = *places.entry(shown(Some(session))).or_insert(named.len());
            if place == named.len() {
                named.push(Vec::new());
            }
            named[place].push((verb, args));
            continue;
        }
        let stamp: String = shown(row.get("ts")).chars().take(19).collect();
        let time = chrono::NaiveDateTime::parse_from_str(&stamp, "%Y-%m-%dT%H:%M:%S")
            .map_or(last, |time| time.and_utc().timestamp());
        match loose.last_mut().filter(|_| time - last <= 600) {
            Some(bucket) => bucket.push((verb, args)),
            None => loose.push(vec![(verb, args)]),
        }
        last = time;
    }
    named.extend(loose);
    named
}

/// The calls, their count, the sessions with them, their first session and place, and the last session.
type Run<'a> = (&'a [usize], i64, usize, (usize, usize), usize);

struct Pattern<'a> {
    verbs: Vec<&'a str>,
    support: i64,
    witnesses: usize,
    body: Json,
}

/// The contiguous runs of `shortest..=longest` calls seen at least `support` times, most frequent
/// first and then longest first. Calls are alike when verb, argument names and argument types agree.
fn patterns<'a>(
    sessions: &[Vec<Call<'a>>],
    shortest: i64,
    longest: i64,
    support: i64,
) -> Vec<Pattern<'a>> {
    let mut ids = HashMap::new();
    let mut steps = Vec::new();
    for session in sessions {
        let mut line = Vec::with_capacity(session.len());
        for (verb, args) in session {
            let next = ids.len();
            line.push(*ids.entry((*verb, shape(args))).or_insert(next));
        }
        steps.push(line);
    }
    let mut places: HashMap<&[usize], usize> = HashMap::new();
    let mut found: Vec<Run> = Vec::new();
    let shortest = usize::try_from(shortest).unwrap_or(0).max(1);
    let longest = usize::try_from(longest).unwrap_or(0);
    for (index, line) in steps.iter().enumerate() {
        for start in 0..line.len() {
            for size in shortest..=longest.min(line.len() - start) {
                let run = &line[start..start + size];
                let place = *places.entry(run).or_insert(found.len());
                if place == found.len() {
                    found.push((run, 0, 1, (index, start), index));
                }
                let (_, count, witnesses, _, last) = &mut found[place];
                *count += 1;
                *witnesses += usize::from(*last != index);
                *last = index;
            }
        }
    }
    found.retain(|found| found.1 >= support);
    found.sort_by_key(|(run, count, ..)| std::cmp::Reverse((*count, run.len())));
    let pattern = |(run, support, witnesses, (index, start), _): Run| {
        let session: &Vec<Call> = &sessions[index];
        let calls = &session[start..start + run.len()];
        let verbs: Vec<_> = calls.iter().map(|call| call.0).collect();
        Pattern {
            body: body(&verbs, session),
            verbs,
            support,
            witnesses,
        }
    };
    found.into_iter().map(pattern).collect()
}

fn shape(args: &Json) -> Vec<(&str, u8)> {
    let Json::Dict(args) = args else {
        return Vec::new();
    };
    let kind = |value: &Json| match value {
        Json::Str(_) => 0,
        Json::Int(_) => 1,
        Json::Float(_) => 2,
        Json::Bool(_) => 3,
        Json::List(_) => 4,
        Json::Null | Json::Dict(_) => 5,
    };
    let mut shape: Vec<_> = args.iter().map(|(k, v)| (k.as_str(), kind(v))).collect();
    shape.sort_unstable();
    shape
}

/// The skill: each step takes the arguments of its verb's first call in `session`, with every
/// text value replaced by a `$verb_key` parameter.
fn body(verbs: &[&str], session: &[Call]) -> Json {
    let mut params: Vec<Json> = Vec::new();
    let mut steps = Vec::new();
    for verb in verbs {
        let sample = session
            .iter()
            .find(|call| call.0 == *verb && !verb.is_empty());
        let mut args = match sample {
            Some((_, Json::Dict(args))) => args.clone(),
            _ => Vec::new(),
        };
        for (key, value) in &mut args {
            if value.as_str().is_some_and(|value| !value.is_empty()) {
                let token = format!("{verb}_{key}");
                *value = Json::Str(format!("${token}"));
                let token = Json::Str(token);
                if !params.contains(&token) {
                    params.push(token);
                }
            }
        }
        steps.push(dict([("verb", text(verb)), ("args", Json::Dict(args))]));
    }
    dict([("steps", Json::List(steps)), ("params", Json::List(params))])
}

fn list(_: &Settings, args: &Args) -> Outcome<i32> {
    let (mut wheres, mut params) = (Vec::new(), Vec::new());
    for (option, column, allowed) in [
        ("--status", "status", ["candidate", "promoted", "retired"]),
        ("--source", "source", ["mined", "operator", "import"]),
    ] {
        let Some(value) = args.value(option).filter(|value| *value != "all") else {
            continue;
        };
        if !allowed.contains(&value) {
            let choices = allowed.join(", ");
            note(&format!(
                "mios-skills list: error: argument {option}: choose from {choices}, all"
            ));
            return Ok(2);
        }
        params.push(text(value));
        wheres.push(format!("{column} = ${}", params.len()));
    }
    let clause = if wheres.is_empty() {
        "true".into()
    } else {
        wheres.join(" AND ")
    };
    let rows = pg_rows(
        &format!(
            "SELECT name, description, source, status, support, confidence, version, created_at, \
             last_used_at FROM skill WHERE {clause} ORDER BY name"
        ),
        &params,
    );
    if args.has("--json") {
        return say(&Json::List(rows).pretty(2, false, true));
    }
    if rows.is_empty() {
        note("mios-skills: no skills match");
    }
    for row in &rows {
        let cell = |key| shown(row.get(key));
        say(&format!(
            "{:<40}  {:<10}  {:<8}  sup={:<3}  conf={:<5}  v{}",
            cell("name"),
            cell("status"),
            cell("source"),
            cell("support"),
            cell("confidence"),
            cell("version")
        ))?;
    }
    Ok(0)
}

fn show(_: &Settings, args: &Args) -> Outcome<i32> {
    let rows = pg_rows(
        &format!("{COLUMNS} WHERE name = $1 LIMIT 1"),
        &[text(&args.name)],
    );
    let Some(row) = rows.first() else {
        note(&format!("mios-skills: no skill named '{}'", args.name));
        return Ok(1);
    };
    say(&row.pretty(2, false, true))
}

fn set_status(name: &str, status: &str) -> i32 {
    let sql = "UPDATE skill SET status = $1, updated_at = now() WHERE name = $2;";
    pg_exec(sql, vec![text(status), text(name)]);
    note(&format!("mios-skills: {name} -> {status}"));
    0
}

fn delete(_: &Settings, args: &Args) -> Outcome<i32> {
    let sql = "DELETE FROM skill WHERE name = $1;";
    pg_exec(sql, vec![text(&args.name)]);
    note(&format!("mios-skills: deleted {}", args.name));
    Ok(0)
}

/// Ask agent-pipe to run a skill, so that its firewall and audit apply as for any verb.
fn post_run(pipe: &str, args: &Args, params: &Json) -> Outcome<Reply> {
    let mut request = vec![
        ("name".to_owned(), text(&args.name)),
        ("params".to_owned(), params.clone()),
    ];
    if let Some(session) = args.value("--session") {
        request.push(("session_id".into(), text(session)));
    }
    let request = Json::Dict(request).dumps(false, true);
    let (url, limit) = (format!("{pipe}/skills/run"), Duration::from_secs(60));
    let kind = ("Content-Type", "application/json");
    if url.starts_with("https://") {
        return http("POST", &url, &[kind], Some(request.as_bytes()), limit);
    }
    // `support::http` would send a loopback call to the https proxy.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(limit))
        .http_status_as_error(false)
        .proxy(None)
        .build()
        .into();
    let mut reply = agent.post(&url).header(kind.0, kind.1).send(&request)?;
    Ok(Reply {
        status: reply.status().as_u16(),
        body: reply
            .body_mut()
            .with_config()
            .limit(256 << 20)
            .read_to_vec()?,
    })
}

fn run_skill(settings: &Settings, args: &Args) -> Outcome<i32> {
    let reply = post_run(&settings.pipe, args, &args.params())
        .map_err(|why| format!("agent-pipe unreachable: {why}"))?;
    let body = String::from_utf8_lossy(&reply.body);
    if !(200..300).contains(&reply.status) {
        let start: String = body.chars().take(300).collect();
        return Err(format!("agent-pipe {}: {start}", reply.status).into());
    }
    let result = Json::parse(&body).map_err(|why| format!("agent-pipe unreachable: {why}"))?;
    say(&result.pretty(2, false, true))?;
    Ok(if filled(&result, "success").is_some() {
        0
    } else {
        2
    })
}

/// A replay passes when the run succeeded and no step was blocked by the firewall or an approval,
/// even one that a later step recovered from.
fn replay_passed(run: &Json) -> bool {
    run.get("success") == Some(&Json::Bool(true))
        && !list_of(run, "steps").iter().any(|step| {
            filled(step, "firewall_blocked").is_some() || filled(step, "hitl_blocked").is_some()
        })
}

fn promote(settings: &Settings, args: &Args) -> Outcome<i32> {
    if let Some((ordinary, strict)) = settings.replays {
        let wanted = if args.has("--dgm") { strict } else { ordinary }.max(1);
        let params = args.params();
        // A failed run answers 422 with the same envelope. An unreachable replay is a failed one.
        let passes = || {
            post_run(&settings.pipe, args, &params)
                .and_then(|reply| Json::parse(std::str::from_utf8(&reply.body)?))
                .is_ok_and(|run| replay_passed(&run))
        };
        let good = (0..wanted).filter(|_| passes()).count() as i64;
        let verdict = if good == wanted { "PASS" } else { "FAIL" };
        note(&format!(
            "mios-skills: pass^k gate: {verdict} ({good}/{wanted} succeeded, required {wanted}/{wanted})"
        ));
        if good != wanted {
            note(&format!(
                "mios-skills: {} NOT promoted -- pass^k gate vetoed",
                args.name
            ));
            return Ok(1);
        }
    }
    Ok(set_status(&args.name, "promoted"))
}

/// Demoted skills become candidates again, so a bad week does not bury a good one.
fn reap(settings: &Settings, args: &Args) -> Outcome<i32> {
    let dry = !args.has("--apply");
    let rows = pg_rows(
        "SELECT name FROM skill WHERE status = 'promoted' ORDER BY name",
        &[],
    );
    let names = rows
        .iter()
        .filter_map(|row| filled(row, "name").and_then(Json::as_str));
    let (mut checked, mut demoted) = (0, 0);
    for name in names {
        checked += 1;
        let (rate, runs) = success_rate(settings, name);
        if (runs as i64) < settings.min_samples || rate >= settings.min_rate {
            continue;
        }
        demoted += 1;
        if dry {
            note(&format!(
                "mios-skills: [dry-run] would demote {name} (rate={rate:.2}, n={runs}) -> candidate"
            ));
        } else {
            set_status(name, "candidate");
        }
    }
    let report = dict([
        ("ok", Json::Bool(true)),
        ("reaped", Json::Int(demoted)),
        ("dry_run", Json::Bool(dry)),
        ("checked", Json::Int(checked)),
    ]);
    say(&report.dumps(false, true))
}

fn import(settings: &Settings, args: &Args) -> Outcome<i32> {
    let given = args.value("--source");
    if given == Some("-") {
        let mut raw = String::new();
        std::io::stdin().read_to_string(&mut raw)?;
        let count = templates(&raw).iter().filter(|t| import_one(t)).count();
        note(&format!("mios-skills: imported {count} from stdin"));
        return Ok(0);
    }
    let sources = given.map_or_else(
        || vec![settings.seed_dir.as_str(), &settings.local_dir],
        |source| vec![source],
    );
    let mut count = 0;
    for source in sources.into_iter().filter(|dir| Path::new(dir).is_dir()) {
        let listed = |why| format!("cannot list {source}: {why}");
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(source).map_err(listed)? {
            paths.push(entry.map_err(listed)?.path());
        }
        paths.retain(|path| path.as_os_str().as_encoded_bytes().ends_with(b".json"));
        paths.sort();
        for path in paths {
            let read = std::fs::read_to_string(&path).map_err(Into::into);
            match read.and_then(|raw| Json::parse(&raw)) {
                Ok(template) => count += usize::from(import_one(&template)),
                Err(why) => note(&format!("mios-skills: skipping {}: {why}", path.display())),
            }
        }
    }
    note(&format!("mios-skills: imported {count} template(s)"));
    Ok(0)
}

/// One template, a list of them, or one a line with unreadable lines left out.
fn templates(raw: &str) -> Vec<Json> {
    match Json::parse(raw) {
        Ok(Json::List(rows)) => rows,
        Ok(one) => vec![one],
        Err(_) => raw
            .lines()
            .filter_map(|line| Json::parse(line).ok())
            .collect(),
    }
}

fn import_one(template: &Json) -> bool {
    let skip = |why: String| {
        note(&format!("mios-skills: import skipped ({why}"));
        false
    };
    let (Some(name), Some(body @ Json::Dict(_))) = (filled(template, "name"), template.get("body"))
    else {
        let start: String = template.dumps(false, false).chars().take(120).collect();
        return skip(format!("missing name/body): {start}"));
    };
    if find_skill(name).is_some() {
        return skip(format!("exists): {}", shown(Some(name))));
    }
    let number = |key| match filled(template, key) {
        None => Some(0.0),
        Some(Json::Bool(_)) => Some(1.0),
        Some(Json::Int(value)) => Some(*value as f64),
        Some(Json::Float(value)) => Some(*value),
        Some(Json::Str(value)) => value.trim().parse().ok(),
        Some(_) => None,
    };
    let (Some(support), Some(confidence)) = (number("support"), number("confidence")) else {
        return skip(format!("bad support/confidence): {}", shown(Some(name))));
    };
    let field = |key, default| {
        filled(template, key)
            .cloned()
            .unwrap_or_else(|| text(default))
    };
    let named = [
        name.clone(),
        field("description", ""),
        field("source", "import"),
        field("status", "promoted"),
    ];
    insert_skill(named, body, support as i64, confidence);
    true
}

fn export(_: &Settings, args: &Args) -> Outcome<i32> {
    let rows = match args.value("--name") {
        Some(name) => pg_rows(&format!("{COLUMNS} WHERE name = $1 LIMIT 1"), &[text(name)]),
        None => pg_rows(&format!("{COLUMNS} ORDER BY name"), &[]),
    };
    for row in &rows {
        say(&row.dumps(false, true))?;
    }
    Ok(0)
}

fn promoted_tools() -> Json {
    let rows = pg_rows(
        "SELECT name, description, body FROM skill WHERE status = 'promoted' ORDER BY name",
        &[],
    );
    let tools: Vec<_> = rows.iter().map(tool_schema).collect();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    dict([
        ("tools", Json::List(tools)),
        ("count", Json::Int(rows.len() as i64)),
        ("generated_at", Json::Str(now)),
    ])
}

fn tool_schema(row: &Json) -> Json {
    let name = shown(row.get("name"));
    let params = row
        .get("body")
        .map_or(&[][..], |body| list_of(body, "params"));
    let mut seen = HashSet::new();
    let properties = params
        .iter()
        .filter_map(Json::as_str)
        .filter(|param| seen.insert(*param))
        .map(|param| {
            let about = format!("value for ${param}");
            let schema = dict([("type", text("string")), ("description", Json::Str(about))]);
            (param.to_owned(), schema)
        })
        .collect();
    let safe = |c: char| if c.is_ascii_alphanumeric() { c } else { '_' };
    let slug: String = name.chars().map(safe).collect();
    let description = filled(row, "description")
        .cloned()
        .unwrap_or_else(|| Json::Str(format!("MiOS skill {name}")));
    let parameters = dict([
        ("type", text("object")),
        ("properties", Json::Dict(properties)),
        ("required", Json::List(params.to_vec())),
    ]);
    let function = dict([
        ("name", Json::Str(format!("mios_skill__{slug}"))),
        ("description", description),
        ("parameters", parameters),
    ]);
    dict([
        ("type", text("function")),
        ("function", function),
        ("x-mios-skill", Json::Str(name)),
    ])
}

fn export_catalog(settings: &Settings, args: &Args) -> Outcome<i32> {
    let target = args.value("--path").map_or_else(
        || Path::new(&settings.local_dir).join("catalog.json"),
        PathBuf::from,
    );
    let catalog = promoted_tools();
    write_catalog(&target, &catalog.pretty(2, false, true))?;
    note(&format!(
        "mios-skills: exported {} promoted skill(s) to {}",
        list_of(&catalog, "tools").len(),
        target.display()
    ));
    Ok(0)
}

/// Replace `target` in one step. It is readable by the agents' group only, where that group exists
/// and this account may give files to it.
fn write_catalog(target: &Path, catalog: &str) -> Outcome<()> {
    use std::os::unix::fs::{chown, PermissionsExt};
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|why| format!("cannot mkdir {}: {why}", dir.display()))?;
    }
    let mut fresh = target.as_os_str().to_owned();
    fresh.push(".new");
    let replace = || -> std::io::Result<()> {
        std::fs::write(&fresh, catalog)?;
        if agents_group().is_some_and(|group| chown(&fresh, None, Some(group)).is_ok()) {
            std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o640))?;
        }
        std::fs::rename(&fresh, target)
    };
    replace().map_err(|why| format!("cannot write {}: {why}", target.display()).into())
}

/// Through getent: a static binary reads /etc/group only, and an image can keep groups elsewhere.
fn agents_group() -> Option<u32> {
    let asked = ["getent", "group", "mios-ai"];
    let done = run(&asked, None, Some(Duration::from_secs(5))).ok()?;
    let line = String::from_utf8(done.stdout).ok()?;
    line.split(':').nth(2)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(raw: &str) -> Vec<Json> {
        match Json::parse(raw).unwrap() {
            Json::List(rows) => rows,
            other => panic!("not a list: {other:?}"),
        }
    }

    // Expected values throughout are what the Python program produced for the same rows.
    #[test]
    fn mining_groups_by_shape_and_orders_by_frequency_then_length() {
        let rows = rows(
            r#"[{"session":"a","tool":"open_app","args":{"name":"calc","n":1}},
                {"session":"a","tool":"pc_type","args":"{\"text\":\"hi\",\"raw\":\"\"}"},
                {"session":"b","tool":"open_app","args":{"n":2,"name":"edit"}},
                {"session":"b","tool":"pc_type","args":{"text":"x","raw":"y"}},
                {"session":"b","tool":"open_app","args":{"name":"edit","n":2.5}},
                {"session":null,"ts":"2026-01-01T00:00:00.5+00:00","tool":"pc_key","args":null},
                {"session":null,"ts":"2026-01-01T00:10:00+00:00","tool":"pc_key","args":{}},
                {"session":null,"ts":"2026-01-01T00:20:01+00:00","tool":"pc_key","args":{}}]"#,
        );
        let sessions = sessions(&rows);
        let sizes: Vec<_> = sessions.iter().map(Vec::len).collect();
        assert_eq!(sizes, [2, 3, 2, 1]);
        let found = patterns(&sessions, 1, 8, 2);
        let summary: Vec<_> = found
            .iter()
            .map(|p| (p.verbs.join(","), p.support, p.witnesses))
            .collect();
        let expected = [
            ("pc_key", 3, 2),
            ("open_app,pc_type", 2, 2),
            ("open_app", 2, 2),
            ("pc_type", 2, 2),
        ];
        assert_eq!(summary, expected.map(|(v, n, w)| (v.to_owned(), n, w)));
        assert_eq!(
            found[1].body.dumps(false, true),
            r#"{"steps": [{"verb": "open_app", "args": {"name": "$open_app_name", "n": 1}}, {"verb": "pc_type", "args": {"text": "$pc_type_text", "raw": ""}}], "params": ["open_app_name", "pc_type_text"]}"#
        );
    }

    #[test]
    fn the_success_rate_never_blocks_on_thin_history() {
        let runs = rows(
            r#"[{"success":true},{"success":false},{"success":null},{"success":false},{"success":true}]"#,
        );
        assert_eq!(rate_of(&runs, 4), (0.5, 4));
        assert_eq!(rate_of(&runs, 5), (1.0, 4));
        assert_eq!(rate_of(&[], 0), (1.0, 0));
    }

    #[test]
    fn a_blocked_step_fails_a_replay() {
        for (raw, passed) in [
            (r#"{"success":true,"steps":[{"ok":true},null]}"#, true),
            (r#"{"success":true}"#, true),
            (
                r#"{"success":true,"steps":[{"firewall_blocked":true}]}"#,
                false,
            ),
            (r#"{"success":true,"steps":[{"hitl_blocked":1}]}"#, false),
            (r#"{"success":1}"#, false),
            ("null", false),
        ] {
            assert_eq!(replay_passed(&Json::parse(raw).unwrap()), passed, "{raw}");
        }
    }

    #[test]
    fn one_failed_replay_vetoes_a_promotion() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let pipe = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            [200, 422].map(|status| {
                let mut request = server.recv().unwrap();
                let mut asked = String::new();
                request.as_reader().read_to_string(&mut asked).unwrap();
                let body = format!("{{\"success\": {}}}", status == 200);
                let reply = tiny_http::Response::from_string(body).with_status_code(status);
                request.respond(reply).unwrap();
                asked
            })
        });
        let settings = Settings {
            pipe,
            replays: Some((2, 5)),
            ..Settings::load().unwrap()
        };
        let line = ["s", "--param", "a=b=c", "--param", "bad", "--sess=t1"].map(String::from);
        let args = parse(&command("promote").unwrap(), &line).unwrap().unwrap();
        assert_eq!(promote(&settings, &args).unwrap(), 1);
        let asked = r#"{"name": "s", "params": {"a": "b=c"}, "session_id": "t1"}"#;
        assert_eq!(worker.join().unwrap(), [asked, asked]);
    }

    #[test]
    fn arguments_follow_argparse() {
        let try_parse = |name: &str, line: &[&str]| {
            let line: Vec<_> = line.iter().map(|arg| arg.to_string()).collect();
            parse(&command(name).unwrap(), &line)
        };
        let mined = try_parse("mine", &["--win", "-5", "--min-s=4"])
            .unwrap()
            .unwrap();
        assert_eq!(mined.number("--window", 1).unwrap(), -5);
        assert_eq!(mined.number("--min-support", 1).unwrap(), 4);
        let from_stdin = try_parse("import", &["--source", "-"]).unwrap().unwrap();
        assert_eq!(from_stdin.value("--source"), Some("-"));
        assert!(try_parse("show", &["--help"]).unwrap().is_none());
        for (name, line) in [
            ("mine", &["--min", "3"][..]),
            ("mine", &["--window"]),
            ("mine", &["extra"]),
            ("show", &[]),
            ("reap", &["--apply=1"]),
            ("run", &["a", "--session", "--param"]),
        ] {
            assert!(try_parse(name, line).is_err(), "{name} {line:?}");
        }
    }

    #[test]
    fn a_catalog_replaces_the_old_one_or_leaves_it() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deep/er/catalog.json");
        write_catalog(&target, "one").unwrap();
        write_catalog(&target, "two").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "two");
        assert!(!dir.path().join("deep/er/catalog.json.new").exists());
        std::fs::create_dir(dir.path().join("deep/er/catalog.json.new")).unwrap();
        assert!(write_catalog(&target, "three").is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "two");
    }

    #[test]
    fn a_tool_schema_matches_the_served_one() {
        let row = Json::parse(
            r#"{"name":"save-doc.é","description":null,"body":{"steps":[],"params":["app"]}}"#,
        );
        assert_eq!(
            tool_schema(&row.unwrap()).dumps(false, true),
            r#"{"type": "function", "function": {"name": "mios_skill__save_doc__", "description": "MiOS skill save-doc.\u00e9", "parameters": {"type": "object", "properties": {"app": {"type": "string", "description": "value for $app"}}, "required": ["app"]}}, "x-mios-skill": "save-doc.\u00e9"}"#
        );
    }

    /// Runs only in the process that `command_line` starts.
    #[test]
    #[ignore = "started by the from_ tests"]
    fn become_the_command() {
        let line = std::env::var("MIOS_TEST_COMMAND").unwrap();
        let args: Vec<String> = line.split('\t').map(str::to_owned).collect();
        std::process::exit(main(&args));
    }

    /// One command where mios-db finds nothing: its exit code, its stderr and what mios-db got.
    fn command_line(args: &[&str], env: &[String], stdin: &str) -> (i32, String, Vec<Json>) {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("db").display().to_string();
        // A child writes it: a descriptor open here could leak into another test's fork and block the exec.
        let write = ["sh", "-c", "cat > $0 && chmod 700 $0", &db];
        let script = b"#!/bin/sh\n(cat; echo) >> $0.log\necho '[]'\n";
        run(&write, Some(script), None).unwrap();
        let program = std::env::current_exe().unwrap().display().to_string();
        let own = [
            format!("MIOS_DB_BIN={db}"),
            format!("MIOS_TEST_COMMAND={}", args.join("\t")),
        ];
        let test = "port::mios_skills::tests::become_the_command";
        let start = [&program, "--ignored", "--exact", "--nocapture", test];
        let env = own.iter().chain(env).map(String::as_str);
        let argv: Vec<&str> = ["env"].into_iter().chain(env).chain(start).collect();
        let done = run(&argv, Some(stdin.as_bytes()), None).unwrap();
        let log = std::fs::read_to_string(db + ".log").unwrap_or_default();
        let sent = log.lines().map(|line| Json::parse(line).unwrap()).collect();
        (done.code, String::from_utf8(done.stderr).unwrap(), sent)
    }

    #[test]
    fn from_test_mios_skills_passk() {
        let flip = r#"{"sql": "UPDATE skill SET status = $1, updated_at = now() WHERE name = $2;", "params": ["promoted", "s"]}"#;
        let failing = |bad: usize| move |run: usize| run != bad;
        // The gate, --dgm, which replays succeed (none answers without it), the replays and the verdict.
        type Answers<'a> = Option<&'a dyn Fn(usize) -> bool>;
        let cases: [(&str, bool, Answers, usize, &str); 6] = [
            ("false", false, Some(&|_| false), 0, ""),
            (
                "1",
                false,
                Some(&|_| true),
                3,
                "PASS (3/3 succeeded, required 3/3)",
            ),
            (
                "1",
                true,
                Some(&|_| true),
                5,
                "PASS (5/5 succeeded, required 5/5)",
            ),
            (
                "1",
                false,
                Some(&failing(1)),
                3,
                "FAIL (2/3 succeeded, required 3/3)",
            ),
            (
                "1",
                false,
                Some(&failing(2)),
                3,
                "FAIL (2/3 succeeded, required 3/3)",
            ),
            ("1", false, None, 0, "FAIL (0/3 succeeded, required 3/3)"),
        ];
        for (gate, dgm, answers, replays, verdict) in cases {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let env = [
                format!(
                    "MIOS_AGENT_PIPE_ENDPOINT=http://{}/v1",
                    server.server_addr()
                ),
                format!("MIOS_RELIABILITY_GATE_ENABLED={gate}"),
                "MIOS_RELIABILITY_PASS_AND_K_COUNT=3".into(),
                "MIOS_RELIABILITY_PASS_AND_K_DGM_COUNT=5".into(),
            ];
            let args = ["promote", "s", "--dgm"];
            let args = &args[..if dgm { 3 } else { 2 }];
            let (asked, (code, said, sent)) = match answers {
                None => {
                    drop(server);
                    (0, command_line(args, &env, ""))
                }
                Some(answers) => std::thread::scope(|scope| {
                    let command = scope.spawn(|| {
                        let done = command_line(args, &env, "");
                        server.unblock();
                        done
                    });
                    let mut asked = 0;
                    let wait = Duration::from_secs(20);
                    while let Ok(Some(request)) = server.recv_timeout(wait) {
                        assert_eq!(request.url(), "/skills/run");
                        let body = format!("{{\"success\": {}}}", answers(asked));
                        request
                            .respond(tiny_http::Response::from_string(body))
                            .unwrap();
                        asked += 1;
                    }
                    (asked, command.join().unwrap())
                }),
            };
            let passed = !verdict.starts_with("FAIL");
            let sent: Vec<_> = sent.iter().map(|one| one.dumps(false, true)).collect();
            assert_eq!((code, asked), (i32::from(!passed), replays), "{said}");
            assert_eq!(sent, if passed { vec![flip] } else { vec![] }, "{said}");
            assert!(said.contains(verdict), "{said}");
            assert_eq!(said.contains("pass^k gate"), gate == "1", "{said}");
        }
    }

    #[test]
    fn from_test_mios_cli_sqlsafety() {
        let (evil, other) = (
            "x'); drop table alias; --",
            "global'; delete from person; --",
        );
        let steps = dict([("steps", Json::List(vec![text(evil)]))]);
        let template = dict([
            ("name", text(evil)),
            ("body", steps.clone()),
            ("status", text(other)),
            ("source", text(evil)),
            ("description", text(other)),
        ]);
        let body = steps.dumps(false, true);
        let cases: [(&[&str], i32, &[&[&str]]); 4] = [
            (&["delete", evil], 0, &[&[evil]]),
            (&["retire", evil], 0, &[&["retired", evil]]),
            (&["show", evil], 1, &[&[evil]]),
            (
                &["import", "--source", "-"],
                0,
                &[&[evil], &[evil, other, &body, evil, other]],
            ),
        ];
        for (args, code, bound) in cases {
            let (ended, said, sent) = command_line(args, &[], &template.dumps(false, true));
            assert_eq!(ended, code, "{said}");
            let params: Vec<_> = sent.iter().map(|one| list_of(one, "params")).collect();
            let bound: Vec<Vec<_>> = bound
                .iter()
                .map(|row| row.iter().map(|value| text(value)).collect())
                .collect();
            assert_eq!(params, bound, "{args:?}");
            for one in &sent {
                let sql = shown(one.get("sql"));
                let harmless = !sql.contains("drop table") && !sql.contains("delete from person");
                assert!(sql.contains("$1") && harmless, "{sql}");
            }
        }
    }
}
