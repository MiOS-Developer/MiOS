// AI-hint: mios-kg, the operator's command for the person, app and alias tables that turn a phrase into a launch target.
// AI-related: usr/libexec/mios/mios-db, usr/libexec/mios/mios-apps, usr/share/mios/postgres/schema-init.sql
use crate::support::{self, Finished};
use serde_json::{json, Value};
use std::{
    fmt::Write as _,
    io::{Read, Write as _},
    sync::mpsc,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-kg", main)];

/// An exit status with the text for stderr.
type Failure = (i32, String);
/// A command's name, its option's value and its positionals.
type Parsed = (&'static str, String, Vec<String>);

const HELP: &str = "\
usage: mios-kg [-h] COMMAND ...

  bootstrap [--source SOURCE]  Create person + ingest inventory. SOURCE is an
                               NDJSON file or `-` for stdin (default: run
                               mios-apps --json)
  who                          Print person row
  apps [--filter FILTER]       List app_install rows holding a substring
  lookup PHRASE                Resolve a phrase via the graph
  alias add PHRASE TARGET      Add an alias, e.g. 'my browser' app:chromedev
  alias rm PHRASE              Remove an alias
  alias list                   List all aliases
";

/// Each command with its option and its positionals.
const COMMANDS: &[(&str, &str, &[&str])] = &[
    ("bootstrap", "--source", &[]),
    ("who", "", &[]),
    ("apps", "--filter", &[]),
    ("lookup", "", &["phrase"]),
    ("alias add", "", &["phrase", "target"]),
    ("alias rm", "", &["phrase"]),
    ("alias list", "", &[]),
];

fn main(args: &[String]) -> i32 {
    let mut out = String::new();
    let result = run("/usr/libexec/mios/mios-db", args, &mut out);
    let written = std::io::stdout().write_all(out.as_bytes());
    match result {
        Ok(code) if written.is_ok() => code,
        Ok(_) => 1,
        Err((code, text)) => {
            let _ = std::io::stderr().write_all(text.as_bytes());
            code
        }
    }
}

fn run(db: &str, args: &[String], out: &mut String) -> Result<i32, Failure> {
    let Some((command, option, words)) = parse(args, out)? else {
        return Ok(0);
    };
    Ok(match (command, words.as_slice()) {
        ("bootstrap", _) => return bootstrap(db, &option, out),
        ("who", _) => who(db, out),
        ("apps", _) => apps(db, &option, out),
        ("lookup", [phrase]) => lookup(db, phrase, out),
        ("alias add", [phrase, target]) => return alias_add(db, phrase, target, out),
        ("alias rm", [phrase]) => alias_rm(db, phrase, out),
        _ => alias_list(db, out),
    })
}

/// None once help is written.
fn parse(args: &[String], out: &mut String) -> Result<Option<Parsed>, Failure> {
    let wrong = |what: String| {
        let usage = HELP.lines().next().unwrap_or_default();
        (2, format!("{usage}\nmios-kg: error: {what}\n"))
    };
    let help_asked = |arg: &str| arg == "-h" || (arg.len() > 2 && "--help".starts_with(arg));
    let words = if args.first().is_some_and(|word| word == "alias") {
        2
    } else {
        1
    };
    let (named, rest) = args.split_at(words.min(args.len()));
    if named.last().is_some_and(|word| help_asked(word)) {
        out.push_str(HELP);
        return Ok(None);
    }
    if named.len() < words {
        return Err(wrong("a command is required".into()));
    }
    let named = named.join(" ");
    let (name, option, slots) = COMMANDS
        .iter()
        .find(|command| command.0 == named)
        .ok_or_else(|| wrong(format!("invalid choice: {}", quoted(&named))))?;

    let (mut value, mut words, mut extra) = (String::new(), Vec::new(), Vec::new());
    let mut rest = rest.iter();
    let mut literal = false;
    while let Some(arg) = rest.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), None), |(flag, text)| (flag, Some(text)));
        if !literal && arg == "--" {
            literal = true;
        } else if !literal && help_asked(arg) {
            out.push_str(HELP);
            return Ok(None);
        } else if !literal && flag.len() > 2 && option.starts_with(flag) {
            value = inline
                .or_else(|| rest.next().map(String::as_str).filter(|v| !is_flag(v)))
                .ok_or_else(|| wrong(format!("argument {option}: expected one argument")))?
                .to_owned();
        } else if words.len() < slots.len() && (literal || !is_flag(arg)) {
            words.push(arg.clone());
        } else {
            extra.push(arg.as_str());
        }
    }
    if words.len() < slots.len() {
        let missing = slots[words.len()..].join(", ");
        return Err(wrong(format!(
            "the following arguments are required: {missing}"
        )));
    }
    if !extra.is_empty() {
        return Err(wrong(format!(
            "unrecognized arguments: {}",
            extra.join(" ")
        )));
    }
    Ok(Some((name, value, words)))
}

/// `-`, a negative number and anything with a space are values, so "-5" and "- my app" need no `--`.
fn is_flag(arg: &str) -> bool {
    arg.strip_prefix('-').is_some_and(|rest| {
        !rest.is_empty()
            && !rest.contains(' ')
            && !(rest.ends_with(|c: char| c.is_ascii_digit())
                && rest.matches('.').count() < 2
                && rest.chars().all(|c| c.is_ascii_digit() || c == '.'))
    })
}

/// `support::run` with a limit that holds even when something the command started keeps its pipes open.
fn timed(argv: &[&str], input: Option<Vec<u8>>, limit: Duration) -> std::io::Result<Finished> {
    let argv: Vec<String> = argv.iter().map(|arg| arg.to_string()).collect();
    let (tell, told) = mpsc::channel();
    std::thread::spawn(move || {
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let _ = tell.send(support::run(&argv, input.as_deref(), Some(limit)));
    });
    let done = told
        .recv_timeout(limit + Duration::from_millis(500))
        .unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))?;
    if done.timed_out {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    Ok(done)
}

/// Send one envelope through mios-db, which binds the values apart from the SQL.
/// Any failure is an empty answer: a database that is down never breaks the command.
fn send(db: &str, envelope: Value) -> String {
    timed(
        &[db, "--pg-json"],
        Some(envelope.to_string().into_bytes()),
        Duration::from_secs(15),
    )
    .ok()
    .and_then(|done| String::from_utf8(done.stdout).ok())
    .unwrap_or_default()
}

/// Statements that commit together.
fn batch(db: &str, statements: &[(&str, &[&str])]) {
    let statements: Vec<_> = statements
        .iter()
        .map(|(sql, params)| json!({"sql": sql, "params": params}))
        .collect();
    send(db, json!({ "statements": statements }));
}

fn select(db: &str, inner: &str, params: &[&str]) -> Vec<Value> {
    let sql = format!("SELECT coalesce(json_agg(row_to_json(t)),'[]') FROM ({inner}) t;");
    serde_json::from_str(&send(db, json!({"sql": sql, "params": params}))).unwrap_or_default()
}

/// The first of `keys` with something in it, as text.
fn field(row: &Value, keys: &[&str]) -> String {
    keys.iter()
        .find_map(|key| match row.get(key)? {
            Value::String(text) if !text.is_empty() => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
        .unwrap_or_default()
}

/// `text` in the quotes Python's repr() gives it.
fn quoted(text: &str) -> String {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(mark);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == '\\' || c == mark => out.extend(['\\', c]),
            c if c.is_control() => {
                let _ = write!(out, "\\x{:02x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push(mark);
    out
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

fn bootstrap(db: &str, source: &str, out: &mut String) -> Result<i32, Failure> {
    let cap = std::env::var("MIOS_PKG_BOOTSTRAP_PER_SOURCE_CAP").unwrap_or_else(|_| "200".into());
    let cap: usize = cap.trim().parse().map_err(|_| {
        let what = "bootstrap: MIOS_PKG_BOOTSTRAP_PER_SOURCE_CAP is not a count";
        (1, format!("{what}: {}\n", quoted(&cap)))
    })?;
    let username = ["MIOS_IDENTITY_USERNAME", "USER", "LOGNAME"]
        .into_iter()
        .find_map(setting)
        .unwrap_or_else(|| "operator".into());
    let hostname = setting("MIOS_IDENTITY_HOSTNAME").unwrap_or_else(|| {
        let name = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        name.trim_end().to_owned()
    });
    batch(
        db,
        &[
            ("DELETE FROM person WHERE username = $1", &[&username]),
            (
                "INSERT INTO person (username, hostname, created_at) VALUES ($1, $2, now())",
                &[&username, &hostname],
            ),
        ],
    );
    let person = select(
        db,
        "SELECT id FROM person WHERE username = $1 LIMIT 1",
        &[&username],
    );
    let Some(person) = person.first() else {
        return Err((1, "bootstrap: failed to create person row\n".into()));
    };
    let id = field(person, &["id"]);
    let _ = writeln!(
        out,
        "person: {id} (username={username}, hostname={hostname})"
    );

    // Rows go in source by source: `alias add` takes the first row a name has.
    let mut sources: Vec<(String, Vec<Value>)> = Vec::new();
    for entry in inventory(source)?
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        if !entry.is_object() {
            continue;
        }
        let mut origin = field(&entry, &["category"]);
        if origin.is_empty() {
            origin = "unknown".into();
        }
        match sources.iter_mut().find(|row| row.0 == origin) {
            Some(row) => row.1.push(entry),
            None => sources.push((origin, vec![entry])),
        }
    }
    let mut inserted = 0;
    // An entry without a name still uses up its place under the cap.
    for (origin, entry) in sources
        .iter()
        .flat_map(|(origin, entries)| entries.iter().take(cap).map(move |entry| (origin, entry)))
    {
        let name = field(entry, &["name", "short_name"]);
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let description = field(entry, &["description"]);
        let mut app_id = field(entry, &["app_id", "id"]);
        if app_id.is_empty() {
            app_id = trailing_id(&description).unwrap_or_default().to_owned();
        }
        let label = if description.is_empty() {
            name
        } else {
            &description
        };
        let launch = field(entry, &["launch", "launch_cmd"]);
        batch(
            db,
            &[
                (
                    "DELETE FROM app_install WHERE short_name = $1 AND source = $2",
                    &[name, origin],
                ),
                (
                    "INSERT INTO app_install (short_name, app_id, source, label, launch_hint) \
                     VALUES ($1, $2, $3, $4, $5)",
                    &[name, &app_id, origin, label, &launch],
                ),
            ],
        );
        inserted += 1;
    }
    let _ = writeln!(out, "bootstrap: ingested {inserted} app_install rows");
    Ok(0)
}

/// The NDJSON to ingest: a file, `-` for stdin, or what mios-apps reports.
fn inventory(source: &str) -> Result<String, Failure> {
    let unreadable = |e| (2, format!("bootstrap: cannot read {source}: {e}\n"));
    match source {
        "" => {
            let done = timed(&["mios-apps", "--json"], None, Duration::from_secs(60))
                .map_err(|e| (2, format!("bootstrap: mios-apps --json failed: {e}\n")))?;
            Ok(String::from_utf8_lossy(&done.stdout).into_owned())
        }
        "-" => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(unreadable)?;
            Ok(text)
        }
        path => std::fs::read_to_string(path).map_err(unreadable),
    }
}

/// `org.x.App` in "Some App (org.x.App)".
fn trailing_id(description: &str) -> Option<&str> {
    let inner = description.trim_end().strip_suffix(')')?;
    let id = &inner[inner.rfind(['(', ')'])?..];
    id.strip_prefix('(').filter(|id| !id.is_empty())
}

fn alias_add(db: &str, phrase: &str, target: &str, out: &mut String) -> Result<i32, Failure> {
    let phrase = phrase.trim().to_lowercase();
    let target = target.trim();
    if phrase.is_empty() || target.is_empty() {
        let what = "alias add: <phrase> and <target> required\n";
        return Err((64, what.into()));
    }
    let target = target.strip_prefix("app:").unwrap_or(target);
    let found = select(
        db,
        "SELECT app_id FROM app_install WHERE short_name = $1 LIMIT 1",
        &[target],
    );
    let app_id = found
        .first()
        .map(|row| field(row, &["app_id"]))
        .unwrap_or_default();
    if app_id.is_empty() {
        let name = quoted(target);
        return Err((
            1,
            format!(
                "alias add: no app_install with short_name = {name}. \
                 Try `mios-kg apps` to see the list.\n"
            ),
        ));
    }
    batch(
        db,
        &[
            ("DELETE FROM alias WHERE phrase = $1", &[&phrase]),
            ("INSERT INTO alias (phrase) VALUES ($1)", &[&phrase]),
            ("DELETE FROM resolves_to WHERE phrase = $1", &[&phrase]),
            (
                "INSERT INTO resolves_to (phrase, app_id) VALUES ($1, $2)",
                &[&phrase, &app_id],
            ),
        ],
    );
    let _ = writeln!(out, "alias: {} -> app:{target} ({app_id})", quoted(&phrase));
    Ok(0)
}

fn alias_rm(db: &str, phrase: &str, out: &mut String) -> i32 {
    let phrase = phrase.trim().to_lowercase();
    batch(
        db,
        &[
            ("DELETE FROM resolves_to WHERE phrase = $1", &[&phrase]),
            ("DELETE FROM alias WHERE phrase = $1", &[&phrase]),
        ],
    );
    let _ = writeln!(out, "alias: removed {}", quoted(&phrase));
    0
}

fn alias_list(db: &str, out: &mut String) -> i32 {
    let rows = select(
        db,
        "SELECT al.phrase AS phrase, coalesce(json_agg(ai.short_name) \
         FILTER (WHERE ai.short_name IS NOT NULL), '[]') AS targets \
         FROM alias al LEFT JOIN resolves_to r ON r.phrase = al.phrase \
         LEFT JOIN app_install ai ON ai.app_id = r.app_id \
         GROUP BY al.phrase ORDER BY al.phrase",
        &[],
    );
    if rows.is_empty() {
        out.push_str("(no aliases configured)\n");
    }
    for row in &rows {
        let targets: Vec<_> = list(row, "targets")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let targets = if targets.is_empty() {
            "(unresolved)".into()
        } else {
            targets.join(", ")
        };
        let phrase = quoted(&field(row, &["phrase"]));
        let _ = writeln!(out, "  {phrase} -> {targets}");
    }
    0
}

fn list<'a>(row: &'a Value, key: &str) -> &'a [Value] {
    row.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn lookup(db: &str, asked: &str, out: &mut String) -> i32 {
    let phrase = asked.trim().to_lowercase();
    let aliases = |condition: &str| {
        let sql = format!(
            "SELECT al.phrase AS phrase, json_agg(json_build_object('id', ai.id, \
             'short_name', ai.short_name, 'app_id', ai.app_id, 'source', ai.source, \
             'label', ai.label, 'launch_hint', ai.launch_hint)) AS app \
             FROM alias al JOIN resolves_to r ON r.phrase = al.phrase \
             JOIN app_install ai ON ai.app_id = r.app_id WHERE {condition}"
        );
        select(db, &sql, &[&phrase])
    };
    let line = |out: &mut String, app: &Value| {
        let [name, source, id, label] =
            ["short_name", "source", "app_id", "label"].map(|key| field(app, &[key]));
        let _ = writeln!(out, "{name}  [{source}] {id} -- {label}");
    };
    let mut rows = aliases("al.phrase = $1 GROUP BY al.phrase LIMIT 1");
    if rows.is_empty() {
        rows = aliases(
            "al.phrase ILIKE '%' || $1 || '%' OR $1 ILIKE '%' || al.phrase || '%' \
             GROUP BY al.phrase LIMIT 3",
        );
    }
    let asked = quoted(asked);
    if !rows.is_empty() {
        let _ = writeln!(out, "── alias match for {asked}");
        for row in &rows {
            let phrase = quoted(&field(row, &["phrase"]));
            for app in list(row, "app") {
                let _ = write!(out, "  {phrase} -> ");
                line(out, app);
            }
        }
        return 0;
    }
    rows = select(
        db,
        "SELECT id, short_name, app_id, source, label, launch_hint FROM app_install \
         WHERE short_name ILIKE '%' || $1 || '%' OR $1 ILIKE '%' || short_name || '%' LIMIT 5",
        &[&phrase],
    );
    if rows.is_empty() {
        let _ = writeln!(out, "(no match for {asked})");
        return 1;
    }
    let _ = writeln!(out, "── direct app_install match for {asked}");
    for row in &rows {
        out.push_str("  ");
        line(out, row);
    }
    0
}

fn apps(db: &str, filter: &str, out: &mut String) -> i32 {
    let filter = filter.trim().to_lowercase();
    let rows = if filter.is_empty() {
        select(
            db,
            "SELECT short_name, source, label FROM app_install ORDER BY short_name LIMIT 50",
            &[],
        )
    } else {
        select(
            db,
            "SELECT short_name, source, label FROM app_install \
             WHERE short_name ILIKE '%' || $1 || '%' ORDER BY short_name LIMIT 50",
            &[&filter],
        )
    };
    if rows.is_empty() {
        out.push_str("(no apps)\n");
    }
    for row in &rows {
        let [name, source, label] = ["short_name", "source", "label"].map(|key| field(row, &[key]));
        let _ = writeln!(out, "  {name:30}  [{source:14}]  {label}");
    }
    0
}

fn who(db: &str, out: &mut String) -> i32 {
    let rows = select(
        db,
        "SELECT id, username, hostname, created_at::text AS created_at FROM person",
        &[],
    );
    if rows.is_empty() {
        out.push_str("(no person row -- run `mios-kg bootstrap`)\n");
        return 1;
    }
    for row in &rows {
        let [id, user, host, since] =
            ["id", "username", "hostname", "created_at"].map(|key| field(row, &[key]));
        let since = if since.is_empty() { "?" } else { &since };
        let _ = writeln!(out, "  {id}  {user}@{host}  (since {since:.19})");
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for mios-db that logs each envelope and answers by query.
    fn on(script: &str, args: &[&str]) -> (Result<i32, Failure>, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("db").display().to_string();
        let text = format!("#!/bin/sh\nin=$(cat); echo \"$in\" >> $0.log\n{script}\n");
        // A child writes it: a descriptor open here could leak into another test's fork and block the exec.
        let write = ["sh", "-c", "cat > $0 && chmod 700 $0", &path];
        support::run(&write, Some(text.as_bytes()), None).unwrap();
        let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
        let mut out = String::new();
        let result = run(&path, &args, &mut out);
        let log = std::fs::read_to_string(path + ".log").unwrap_or_default();
        (result, out, log)
    }

    #[test]
    fn commands_print_what_the_database_answers() {
        let app = r#"{"short_name":"code","app_id":"com.x.Code","source":"flatpak","label":null}"#;
        let alias = format!(r#"echo '[{{"phrase":"ed","app":[{app}]}}]'"#);
        let direct = format!("case $in in *al.phrase*) echo '[]';; *) echo '[{app}]';; esac");
        let down = "echo 'not json'; exit 3";
        let no_app = "alias add: no app_install with short_name = 'nope'. \
                      Try `mios-kg apps` to see the list.\n";
        // The last column counts the envelopes sent.
        let answers = [
            (
                r#"echo '[{"phrase":"it\u0027s","targets":["code","edit"]},{"phrase":"b","targets":[]}]'"#,
                &["alias", "list"][..],
                Ok(0),
                "  \"it's\" -> code, edit\n  'b' -> (unresolved)\n",
                1,
            ),
            (
                r#"echo '[{"short_name":"code","source":"flatpak","label":"Code"},{"short_name":"é","source":"a-very-long-source","label":null}]'"#,
                &["apps"],
                Ok(0),
                "  code                            [flatpak       ]  Code\n  é                               [a-very-long-source]  \n",
                1,
            ),
            (
                r#"echo '[{"id":7,"username":"ada","hostname":"box","created_at":"2026-01-02 03:04:05.678+00"}]'"#,
                &["who"],
                Ok(0),
                "  7  ada@box  (since 2026-01-02 03:04:05)\n",
                1,
            ),
            (
                &alias,
                &["lookup", " ED "],
                Ok(0),
                "── alias match for ' ED '\n  'ed' -> code  [flatpak] com.x.Code -- \n",
                1,
            ),
            (
                &direct,
                &["lookup", "CO"],
                Ok(0),
                "── direct app_install match for 'CO'\n  code  [flatpak] com.x.Code -- \n",
                3,
            ),
            (
                "",
                &["lookup", "--", "-x"],
                Ok(1),
                "(no match for '-x')\n",
                3,
            ),
            (
                down,
                &["who"],
                Ok(1),
                "(no person row -- run `mios-kg bootstrap`)\n",
                1,
            ),
            // Nothing is written without a target.
            (
                down,
                &["alias", "add", "x", "nope"],
                Err((1, no_app.into())),
                "",
                1,
            ),
        ];
        for (script, args, result, text, sent) in answers {
            let (got, out, log) = on(script, args);
            assert_eq!(
                (got, out.as_str(), log.lines().count()),
                (result, text, sent),
                "{args:?} on {script}"
            );
        }

        let refused: [(i32, &[&str]); 9] = [
            (2, &[]),
            (2, &["alias"]),
            (2, &["bogus"]),
            (2, &["alias", "add", "x"]),
            (2, &["lookup", "-x"]),
            (2, &["lookup", "-."]),
            (2, &["lookup", "a", "b"]),
            (2, &["apps", "--filter"]),
            (64, &["alias", "add", " ", "x"]),
        ];
        for (code, args) in refused {
            let (result, out, log) = on("", args);
            assert_eq!(result.unwrap_err().0, code, "{args:?}");
            assert_eq!((out, log), (String::new(), String::new()), "{args:?}");
        }

        // The time limit holds while a grandchild keeps the pipe open.
        let begun = std::time::Instant::now();
        let argv = ["sh", "-c", "sleep 4 & sleep 4"];
        assert!(timed(&argv, None, Duration::from_millis(50)).is_err());
        assert!(begun.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn writes_bind_their_values_and_stay_within_the_login_rights() {
        let source = tempfile::NamedTempFile::new().unwrap();
        let entries = r#"{"category":"flatpak","name":" code ","description":"Code (com.x.Code) ","launch":"run x"}
not json
{"short_name":"bare","id":"b.id"}

{"category":"flatpak","name":"","description":"nameless"}
{"category":"flatpak","name":"late","app_id":"l.id"}
"#;
        std::fs::write(source.path(), entries).unwrap();
        let path = source.path().display().to_string();
        let mut all = String::new();
        let mut ask = |args: &[&str]| {
            let (result, out, log) = on(r#"echo '[{"id":7,"app_id":"com.x.Code"}]'"#, args);
            assert_eq!(result, Ok(0), "{args:?}");
            all += &log;
            let sent = log.lines().map(serde_json::from_str::<Value>);
            (out, sent.map(Result::unwrap).collect::<Vec<_>>())
        };

        let (out, sent) = ask(&["bootstrap", "--source", &path]);
        assert!(out.starts_with("person: 7 (username="));
        assert!(out.ends_with("bootstrap: ingested 3 app_install rows\n"));
        let bound = sent[2..].iter().map(|one| &one["statements"][1]["params"]);
        assert_eq!(
            json!(bound.collect::<Vec<_>>()),
            json!([
                [
                    "code",
                    "com.x.Code",
                    "flatpak",
                    "Code (com.x.Code) ",
                    "run x"
                ],
                ["late", "l.id", "flatpak", "late", ""],
                ["bare", "b.id", "unknown", "bare", ""]
            ])
        );

        // An alias is replaced in one batch.
        let (out, sent) = ask(&["alias", "add", " My ED ", " app:code "]);
        assert_eq!(out, "alias: 'my ed' -> app:code (com.x.Code)\n");
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["params"], json!(["code"]));
        let written = sent[1]["statements"].as_array().unwrap().iter().map(|row| {
            let sql = row["sql"].as_str().unwrap();
            let start = sql.split(['(', '=']).next().unwrap().trim();
            json!([start, row["params"]])
        });
        assert_eq!(
            json!(written.collect::<Vec<_>>()),
            json!([
                ["DELETE FROM alias WHERE phrase", ["my ed"]],
                ["INSERT INTO alias", ["my ed"]],
                ["DELETE FROM resolves_to WHERE phrase", ["my ed"]],
                ["INSERT INTO resolves_to", ["my ed", "com.x.Code"]]
            ])
        );

        let evil = "x'); drop table alias; --";
        let (out, sent) = ask(&["alias", "rm", evil]);
        assert_eq!(out, format!("alias: removed \"{evil}\"\n"));
        assert_eq!(sent.len(), 1);
        for statement in sent[0]["statements"].as_array().unwrap() {
            assert_eq!(statement["params"], json!([evil]));
            assert!(!statement["sql"].as_str().unwrap().contains("drop"));
        }
        // No row matches, so a lookup goes through all of its queries.
        for (args, queries) in [(&["lookup", evil][..], 3), (&["apps", "--filter", evil], 1)] {
            let log = on("", args).2;
            assert_eq!(log.lines().count(), queries, "{args:?}");
            for line in log.lines() {
                let sent: Value = serde_json::from_str(line).unwrap();
                assert_eq!(sent["params"], json!([evil]), "{args:?}");
                let sql = sent["sql"].as_str().unwrap();
                assert!(sql.contains("$1") && !sql.contains("drop"), "{sql}");
            }
        }

        for args in [
            &["alias", "list"][..],
            &["lookup", "x"],
            &["apps"],
            &["who"],
        ] {
            ask(args);
        }
        let used = ["DELETE", "INSERT", "SELECT"].map(|verb| {
            ["alias", "app_install", "person", "resolves_to"].map(|table| format!("{verb} {table}"))
        });
        assert_eq!(
            crate::port::mios_backup_pgvector::allowed("mios_agents", &all),
            used.concat()
        );
    }

    #[test]
    fn from_test_mios_cli_sqlsafety() {
        let evil = "x'); drop table alias; --";
        for (args, sent) in [
            (["lookup", evil].as_slice(), 3),
            (&["apps", "--filter", evil], 1),
        ] {
            let (_, _, log) = on("echo '[]'", args);
            assert_eq!(log.lines().count(), sent);
            for line in log.lines() {
                let statement: Value = serde_json::from_str(line).unwrap();
                assert_eq!(statement["params"], json!([evil]));
                let sql = statement["sql"].as_str().unwrap();
                assert!(sql.contains("$1") && !sql.contains("drop"), "{sql}");
            }
        }
    }
}
