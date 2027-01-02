// AI-hint: Searches the Open WebUI knowledge collections for agents outside it, and the local pgvector knowledge when no web UI login is available.
// AI-related: usr/libexec/mios/mios-knowledge-search, usr/libexec/mios/mios-pg-query, src/mios-rs/mios-runtime/src/shared/mios_agent_helpers.rs, src/mios-rs/mios-runtime/src/shared/mios_credentials.rs
use crate::{
    shared::{mios_agent_helpers::kb_embed, mios_credentials, sqlite::Sqlite},
    support::{at, http, quiet_pipe, run, Json, Outcome},
};
use std::{env, fs, path::Path, time::Duration};

pub const TOOLS: &[crate::Tool] = &[("mios-knowledge-search", main)];

const USAGE: &str = "usage: mios-knowledge-search [-h] [--collection COLLECTION] [--top-k TOP_K]
                             [--threshold THRESHOLD] [--json]
                             [--list-collections]
                             [query]
";
const OPTIONS: [&str; 6] = [
    "--help",
    "--collection",
    "--top-k",
    "--threshold",
    "--json",
    "--list-collections",
];

struct Args {
    query: String,
    collection: String,
    top_k: i64,
    threshold: f64,
    json: bool,
    list: bool,
}

fn main(argv: &[String]) -> i32 {
    let mut args = match defaults() {
        Ok(args) => args,
        Err(why) => {
            eprintln!("mios-knowledge-search: {why}");
            return 1;
        }
    };
    let top_k = args.top_k;
    match parse(argv, &mut args) {
        Ok(true) => {}
        Ok(false) => {
            quiet_pipe();
            print!("{USAGE}{}", help(top_k));
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}mios-knowledge-search: error: {why}");
            return 2;
        }
    }
    let port = || mios_resolver::runtime::require("MIOS_PORTS_OPEN_WEBUI");
    let local = || port().map(|port| format!("http://localhost:{port}"));
    let url = match env::var("MIOS_OWUI_URL").or_else(|_| local()) {
        Ok(url) => url,
        Err(why) => {
            eprintln!("mios-knowledge-search: {why}");
            return 1;
        }
    };
    let db =
        env::var("MIOS_OWUI_DB").unwrap_or_else(|_| "/var/lib/mios/open-webui/webui.db".into());
    let answer = answer(&args, url.trim_end_matches('/'), &db);
    let code = i32::from(answer.is_err());
    quiet_pipe();
    match answer {
        Err(text) if !args.json => eprintln!("{text}"),
        Ok(text) | Err(text) => println!("{text}"),
    }
    code
}

fn defaults() -> Result<Args, String> {
    let set = |name: &str, or: &str| env::var(name).unwrap_or_else(|_| or.into());
    let top_k = set("MIOS_KNOWLEDGE_SEARCH_TOP_K", "5");
    let threshold = set("MIOS_KNOWLEDGE_SEARCH_THRESHOLD", "0.0");
    Ok(Args {
        query: String::new(),
        collection: String::new(),
        top_k: (top_k.trim().parse())
            .map_err(|_| format!("MIOS_KNOWLEDGE_SEARCH_TOP_K is not a whole number: {top_k:?}"))?,
        threshold: (threshold.trim().parse()).map_err(|_| {
            format!("MIOS_KNOWLEDGE_SEARCH_THRESHOLD is not a number: {threshold:?}")
        })?,
        json: false,
        list: false,
    })
}

/// The option `arg` names, by a unique prefix too, with its `=value`; None for a plain word.
/// An unknown option has an empty name. A query with a space or a negative number is a word.
fn option(arg: &str) -> Result<Option<(&'static str, Option<&str>)>, String> {
    if arg.starts_with("-h") {
        return Ok(Some(("--help", None)));
    }
    if !arg.starts_with('-') || arg == "-" {
        return Ok(None);
    }
    let (name, value) = match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    };
    let named: Vec<_> = OPTIONS
        .into_iter()
        .filter(|option| name.starts_with("--") && option.starts_with(name))
        .collect();
    match named[..] {
        [one] => Ok(Some((one, value))),
        [] if arg.contains(' ')
            || (arg.parse::<f64>().is_ok() && !arg.contains(['e', 'E', 'n'])) =>
        {
            Ok(None)
        }
        [] => Ok(Some(("", None))),
        _ => Err(format!(
            "ambiguous option: {arg} could match {}",
            named.join(", ")
        )),
    }
}

/// Ok(false) when the caller asked for help.
fn parse(argv: &[String], args: &mut Args) -> Result<bool, String> {
    let (mut words, mut unknown) = (Vec::new(), Vec::new());
    let mut rest = argv.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            words.extend(rest);
            break;
        }
        let Some((name, given)) = option(arg)? else {
            words.push(arg);
            continue;
        };
        match name {
            "" => unknown.push(arg),
            "--help" | "--json" | "--list-collections" => {
                if let Some(given) = given {
                    return Err(format!(
                        "argument {name}: ignored explicit argument '{given}'"
                    ));
                }
                match name {
                    "--help" => return Ok(false),
                    "--json" => args.json = true,
                    _ => args.list = true,
                }
            }
            _ => {
                let next = || {
                    rest.next()
                        .filter(|word| *word != "--" && option(word) == Ok(None))
                };
                let value = given
                    .or_else(next)
                    .ok_or_else(|| format!("argument {name}: expected one argument"))?;
                let invalid = |kind| format!("argument {name}: invalid {kind} value: '{value}'");
                match name {
                    "--top-k" => {
                        args.top_k = value.trim().parse().map_err(|_| invalid("int"))?;
                    }
                    "--threshold" => {
                        args.threshold = value.trim().parse().map_err(|_| invalid("float"))?;
                    }
                    _ => args.collection = value.into(),
                }
            }
        }
    }
    unknown.extend(words.iter().skip(1));
    if !unknown.is_empty() {
        return Err(format!("unrecognized arguments: {}", unknown.join(" ")));
    }
    args.query = words.first().copied().unwrap_or_default().into();
    if args.query.is_empty() && !args.list {
        return Err("query is required (or --list-collections)".into());
    }
    Ok(true)
}

fn help(top_k: i64) -> String {
    format!(
        "
positional arguments:
  query                 Search query string.

options:
  -h, --help            show this help message and exit
  --collection COLLECTION
                        Collection name or id to scope the search. Empty =
                        search across all collections.
  --top-k TOP_K         Number of chunks to return (default {top_k}).
  --threshold THRESHOLD
                        Min relevance score (default 0.0).
  --json                Emit JSON instead of human-readable text.
  --list-collections    List known knowledge collections + exit.
"
    )
}

/// What to print; an error is a failed search and goes to stderr unless JSON was asked for.
fn answer(args: &Args, url: &str, db: &str) -> Result<String, String> {
    let token = admin_token(url, db);
    let token = token.as_deref();
    if args.list {
        return Ok(listing(&collections(url, db, token), args.json));
    }
    let Some(token) = token else {
        return fallback(args, "/usr/libexec/mios/mios-pg-query");
    };
    let wanted = args.collection.trim();
    let ids: Vec<Json> = if wanted.is_empty() && !args.collection.is_empty() {
        Vec::new()
    } else {
        let known = collections(url, db, Some(token));
        if wanted.is_empty() {
            known.iter().map(|c| text(field(c, "id"))).collect()
        } else {
            vec![text(resolve(&known, wanted))]
        }
    };
    let (asked, scope) = (text(&args.query), text(&args.collection));
    match query(url, token, &ids, args) {
        Ok(reply) if !args.json => Ok(readable(args, &hits(&reply, args.top_k))),
        Ok(reply) => Ok(dict([
            ("ok", Json::Bool(true)),
            ("query", asked),
            ("collection", scope),
            ("collection_ids", Json::List(ids.clone())),
            ("searched", Json::Int(ids.len() as i64)),
            ("hits", Json::List(hits(&reply, args.top_k))),
        ])
        .dumps(false, true)),
        Err((error, detail)) if args.json => Err(dict([
            ("ok", Json::Bool(false)),
            ("query", asked),
            ("collection", scope),
            ("error", error),
            ("detail", text(&detail)),
        ])
        .dumps(false, true)),
        Err((error, detail)) => Err(format!("ERROR: {}\n{detail}", plain(&error))
            .trim_end()
            .into()),
    }
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.to_owned(), value)).into())
}

/// The text at `key`; anything else is empty.
fn field<'a>(row: &'a Json, key: &str) -> &'a str {
    row.get(key).and_then(Json::as_str).unwrap_or_default()
}

fn first(value: &str, chars: usize) -> String {
    value.chars().take(chars).collect()
}

fn list<'a>(row: &'a Json, key: &str) -> &'a [Json] {
    match row.get(key) {
        Some(Json::List(rows)) => rows,
        _ => &[],
    }
}

/// A web UI admin's credential: a key from the environment or a key file, the newest admin
/// key in webui.db, else a sign-in with the operator's credential.
fn admin_token(url: &str, db: &str) -> Option<String> {
    let set = |name| env::var(name).unwrap_or_default().trim().to_owned();
    let named = |path: &str| {
        let key = Path::new(path).is_file().then(|| fs::read_to_string(path));
        key.and_then(Result::ok).map(|key| key.trim().to_owned())
    };
    let stored = || {
        let sql = "SELECT a.key AS key FROM api_key a JOIN user u ON u.id = a.user_id \
                   WHERE u.role = 'admin' ORDER BY a.created_at DESC LIMIT 1;";
        rows(db, sql)
            .first()
            .map(|row| field(row, "key").to_owned())
    };
    let given = |key: &String| !key.is_empty();
    Some(set("MIOS_OWUI_API_KEY"))
        .filter(given)
        .or_else(|| named("/etc/mios/owui-admin.key").filter(given))
        .or_else(|| named(&env::var("MIOS_OWUI_API_KEY_FILE").ok()?).filter(given))
        .or_else(|| stored().filter(given))
        .or_else(|| sign_in(url).ok().filter(given))
}

fn sign_in(url: &str) -> Outcome<String> {
    let data = mios_credentials::operator_load()?.data;
    let password = mios_credentials::surface_password("owui", &data)?.value;
    if password == mios_credentials::RANDOM_OPT_IN {
        return Err("the admin password is a generated one".into());
    }
    let email = at(&data, "identity.email").and_then(toml::Value::as_str);
    let body = dict([
        ("email", text(email.ok_or("no [identity].email")?)),
        ("password", text(&password)),
    ]);
    let reply = request(
        "POST",
        &format!("{url}/api/v1/auths/signin"),
        None,
        Some(&body),
        10,
    )?;
    if !(200..300).contains(&reply.status) {
        return Err(format!("sign-in: http {}", reply.status).into());
    }
    let reply = Json::parse(&String::from_utf8_lossy(&reply.body))?;
    Ok(field(&reply, "token").to_owned())
}

fn request(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&Json>,
    limit: u64,
) -> Outcome<crate::support::Reply> {
    let bearer = token.map(|token| format!("Bearer {token}"));
    let mut headers = Vec::new();
    headers.extend(bearer.as_deref().map(|bearer| ("Authorization", bearer)));
    headers.extend(body.map(|_| ("Content-Type", "application/json")));
    let body = body.map(|body| body.dumps(false, true));
    let body = body.as_deref().map(str::as_bytes);
    http(method, url, &headers, body, Duration::from_secs(limit))
}

/// The rows of a query on webui.db; none when it cannot be read.
fn rows(db: &str, sql: &str) -> Vec<Json> {
    let db = Sqlite {
        path: Path::new(db),
        wait: Duration::from_secs(60),
        limit: Some(Duration::from_secs(65)),
    };
    db.read(sql).unwrap_or_default()
}

/// Each collection's id, name and description: from the web UI, else from webui.db.
fn collections(url: &str, db: &str, token: Option<&str>) -> Vec<Json> {
    let listed = |token| {
        let reply = request(
            "GET",
            &format!("{url}/api/v1/knowledge/"),
            Some(token),
            None,
            15,
        );
        let reply = reply
            .ok()
            .filter(|reply| (200..300).contains(&reply.status))?;
        match Json::parse(&String::from_utf8_lossy(&reply.body)).ok()? {
            Json::List(rows) => Some(rows),
            page @ Json::Dict(_) => ["items", "data"]
                .map(|key| list(&page, key))
                .into_iter()
                .find(|rows| !rows.is_empty())
                .or(Some(&[]))
                .map(<[Json]>::to_vec),
            _ => None,
        }
    };
    let sql = "SELECT id, name, description FROM knowledge ORDER BY created_at DESC;";
    token
        .and_then(listed)
        .unwrap_or_else(|| rows(db, sql))
        .iter()
        .filter(|row| !field(row, "id").is_empty())
        .map(|row| dict(["id", "name", "description"].map(|key| (key, text(field(row, key))))))
        .collect()
}

/// The id of the collection `wanted` names, by id before name; an unknown one is taken as an id.
fn resolve<'a>(known: &'a [Json], wanted: &'a str) -> &'a str {
    let by_name = |c: &&Json| field(c, "name").to_lowercase() == wanted.to_lowercase();
    if known.iter().any(|c| field(c, "id") == wanted) {
        return wanted;
    }
    known
        .iter()
        .find(by_name)
        .map_or(wanted, |c| field(c, "id"))
}

fn listing(known: &[Json], json: bool) -> String {
    if json {
        return dict([("collections", Json::List(known.to_vec()))]).pretty(2, false, true);
    }
    if known.is_empty() {
        return "(no collections)".into();
    }
    let line = |c: &Json| format!("  {}  {}", field(c, "id"), field(c, "name"));
    known.iter().map(line).collect::<Vec<_>>().join("\n")
}

/// How many characters of a query are sent.
fn longest(set: Option<String>) -> usize {
    let set = set.and_then(|set| set.trim().parse::<i64>().ok());
    set.map_or(4000, |set| set.max(1) as usize)
}

/// The web UI's reply, or what failed and up to 400 characters of its answer.
fn query(url: &str, token: &str, ids: &[Json], args: &Args) -> Result<Json, (Json, String)> {
    let longest = longest(env::var("MIOS_KNOWLEDGE_SEARCH_MAX_QUERY_CHARS").ok());
    let body = dict([
        ("collection_names", Json::List(ids.to_vec())),
        ("query", text(&first(&args.query, longest))),
        ("k", Json::Int(args.top_k)),
        ("r", Json::Float(args.threshold)),
    ]);
    let url = format!("{url}/api/v1/retrieval/query/collection");
    let failed = |why: &dyn std::fmt::Display| (text(&why.to_string()), String::new());
    let reply = request("POST", &url, Some(token), Some(&body), 15).map_err(|e| failed(&e))?;
    let said = String::from_utf8_lossy(&reply.body);
    if !(200..300).contains(&reply.status) {
        return Err((text(&format!("http {}", reply.status)), first(&said, 400)));
    }
    let reply = Json::parse(&said).map_err(|e| failed(&e))?;
    match reply.get("error").filter(|error| truthy(error)) {
        Some(error) => Err((error.clone(), first(field(&reply, "body"), 400))),
        None if matches!(reply, Json::Dict(_)) => Ok(reply),
        None => Err(failed(&"the web UI did not answer with an object")),
    }
}

fn truthy(value: &Json) -> bool {
    match value {
        Json::Null | Json::Bool(false) | Json::Int(0) => false,
        Json::Float(value) => *value != 0.0,
        Json::Str(value) => !value.is_empty(),
        Json::List(rows) => !rows.is_empty(),
        Json::Dict(rows) => !rows.is_empty(),
        _ => true,
    }
}

/// `str(value)`, except that a list or object prints as JSON.
fn plain(value: &Json) -> String {
    match value {
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        Json::Str(value) => value.clone(),
        other => other.dumps(false, false),
    }
}

/// Score, source and snippet of each chunk. A negative `limit` drops that many from the end.
fn hits(reply: &Json, limit: i64) -> Vec<Json> {
    // The web UI answers one list per query; some versions send that list bare.
    let column = |key| match list(reply, key) {
        [Json::List(rows), ..] => rows,
        rows => rows,
    };
    let (chunks, metas) = (column("documents"), column("metadatas"));
    let distances = column("distances");
    let size = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
    let take = if limit < 0 {
        chunks.len().saturating_sub(size)
    } else {
        size
    };
    let hit = |(index, chunk): (usize, &Json)| {
        let distance = match distances.get(index) {
            Some(Json::Float(distance)) => Some(*distance),
            Some(Json::Int(distance)) => Some(*distance as f64),
            _ => None,
        };
        // Formatting rounds the exact value, where multiplying by 1000 would not.
        let score = distance.and_then(|d| format!("{:.3}", 1.0 - d).parse().ok());
        let source = ["source", "name", "file_id"]
            .iter()
            .find_map(|key| metas.get(index)?.get(key).filter(|value| truthy(value)));
        dict([
            ("score", score.map_or(Json::Null, Json::Float)),
            (
                "source",
                source.cloned().unwrap_or_else(|| text("(unknown)")),
            ),
            ("snippet", text(&first(plain(chunk).trim(), 400))),
        ])
    };
    chunks.iter().take(take).enumerate().map(hit).collect()
}

/// `str.splitlines()`
fn split_lines(value: &str) -> Vec<String> {
    let ends = |c| {
        matches!(
            c,
            '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{1c}'
                ..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    let value = value.replace("\r\n", "\n");
    let mut lines: Vec<_> = value.split(ends).map(str::to_owned).collect();
    lines.pop_if(|last| last.is_empty());
    lines
}

fn readable(args: &Args, hits: &[Json]) -> String {
    let collection = Some(args.collection.as_str()).filter(|name| !name.is_empty());
    let mut out = format!(
        "query: {}\ncollection: {}\nhits: {}\n\n",
        args.query,
        collection.unwrap_or("(all)"),
        hits.len()
    );
    if hits.is_empty() {
        return out + "(no matching chunks above threshold)";
    }
    for (index, hit) in hits.iter().enumerate() {
        let shown = |key| plain(hit.get(key).unwrap_or(&Json::Null));
        out += &format!(
            "  {}. [{}] {}\n",
            index + 1,
            shown("score"),
            shown("source")
        );
        for line in split_lines(field(hit, "snippet")).iter().take(4) {
            out += &format!("     {line}\n");
        }
        out.push('\n');
    }
    out.pop();
    out
}

/// The same question to the local knowledge table, for a caller with no web UI login.
fn fallback(args: &Args, pg_query: &str) -> Result<String, String> {
    let hits = match local_hits(args, pg_query) {
        Ok(hits) => hits,
        Err(why) => {
            let detail = format!("pgvector fallback failed: {why}");
            let hint = "operator: grant OWUI key or run mios-owui-install-pipe";
            return Err(if args.json {
                dict([
                    ("ok", Json::Bool(false)),
                    ("error", text("no_admin_api_key")),
                    ("detail", text(&detail)),
                    ("hint", text(hint)),
                ])
                .dumps(false, true)
            } else {
                format!("ERROR: {detail}")
            });
        }
    };
    if args.json {
        return Ok(dict([
            ("ok", Json::Bool(true)),
            ("query", text(&args.query)),
            ("source", text("pgvector_knowledge_fallback")),
            ("count", Json::Int(hits.len() as i64)),
            ("hits", Json::List(hits)),
        ])
        .dumps(false, true));
    }
    let mut out = "(pgvector knowledge fallback -- OWUI admin key unavailable)".to_owned();
    for hit in &hits {
        let score = hit.get("score").map(plain).unwrap_or_default();
        out += &format!("\n  [{score}] {}", first(field(hit, "q"), 80));
    }
    Ok(out)
}

fn local_hits(args: &Args, pg_query: &str) -> Outcome<Vec<Json>> {
    let vector = kb_embed(&args.query)?;
    if vector.is_empty() {
        return Err("embed_failed".into());
    }
    let vector: Vec<_> = vector.iter().map(|x| format!("{x:.6}")).collect();
    let sql = format!(
        "SELECT translate(coalesce(q,''), E'\\n\\t\\r', '   '), \
         translate(coalesce(answer,''), E'\\n\\t\\r', '   '), score \
         FROM hindsight_search('{}', '[{}]'::vector, {})",
        args.query.replace('\'', "''"),
        vector.join(","),
        args.top_k
    );
    let done = run(&[pg_query, &sql], None, Some(Duration::from_secs(45)))
        .map_err(|error| format!("{pg_query}: {error}"))?;
    if done.timed_out {
        return Err(format!("{pg_query} timed out").into());
    }
    if done.code != 0 {
        return Err(first(&String::from_utf8_lossy(&done.stderr), 200).into());
    }
    let floor = env::var("MIOS_KNOWLEDGE_FALLBACK_FLOOR").ok();
    let floor = floor
        .and_then(|set| set.trim().parse().ok())
        .unwrap_or(0.62);
    let gate = args.threshold.max(floor);
    let hit = |line: &str| {
        let mut cells = line.split('\t');
        let (q, answer, score) = (cells.next()?, cells.next()?, cells.next()?);
        let score = score.trim().parse().unwrap_or(0.0);
        (score >= gate).then(|| {
            dict([
                ("q", text(q)),
                ("answer", text(answer)),
                ("score", Json::Float(score)),
            ])
        })
    };
    let out = String::from_utf8_lossy(&done.stdout);
    Ok(out.lines().filter_map(hit).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(argv: &[&str]) -> Result<Args, String> {
        let argv: Vec<_> = argv.iter().map(|arg| arg.to_string()).collect();
        let mut args = Args {
            query: String::new(),
            collection: String::new(),
            top_k: 5,
            threshold: 0.0,
            json: false,
            list: false,
        };
        parse(&argv, &mut args).map(|_| args)
    }

    #[test]
    fn arguments_and_the_query_limit_read_as_the_python_read_them() {
        for (argv, expected) in [
            (
                &["--js", "-q w", "--top=2", "--collection", "MiOS Docs"][..],
                ("-q w", "MiOS Docs", 2, true),
            ),
            (&["-5", "--top-k", "-1"], ("-5", "", -1, false)),
            (&["--", "-q"], ("-q", "", 5, false)),
        ] {
            let args = parsed(argv).unwrap();
            let read = (&*args.query, &*args.collection, args.top_k, args.json);
            assert_eq!(read, expected, "{argv:?}");
        }
        for (argv, why) in [
            (&["--json"][..], "query is required (or --list-collections)"),
            (&["-1e5", "q"], "unrecognized arguments: -1e5"),
            (&["a", "b", "--bogus"], "unrecognized arguments: --bogus b"),
            (
                &["--t", "3", "q"],
                "ambiguous option: --t could match --top-k, --threshold",
            ),
            (
                &["--top-k", "x"],
                "argument --top-k: invalid int value: 'x'",
            ),
            (
                &["--collection", "--json"],
                "argument --collection: expected one argument",
            ),
            (
                &["--json=1", "q"],
                "argument --json: ignored explicit argument '1'",
            ),
        ] {
            assert_eq!(parsed(argv).err().as_deref(), Some(why), "{argv:?}");
        }
        for (set, want) in [
            (None, 4000),
            (Some("120"), 120),
            (Some("x"), 4000),
            (Some("0"), 1),
        ] {
            assert_eq!(longest(set.map(str::to_owned)), want, "{set:?}");
        }
    }

    #[test]
    fn a_search_ranks_the_chunks_and_reports_a_refused_or_unreadable_reply() {
        let known = r#"{"items":[{"id":"c1","name":"MiOS Dócs","description":null},{"id":""},7]}"#;
        let found = r#"{"documents":[["  a\nb ","third","no meta"]],
            "metadatas":[[{"source":"s.md"},{"source":"","file_id":"f"}]],"distances":[[0.1234567,1]]}"#;
        let long = "é".repeat(500);
        let replies: [(u16, &str); 6] = [
            (200, known),
            (200, found),
            (500, long.as_str()),
            (200, "<html>"),
            (200, "[1]"),
            (200, "{}"),
        ];
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.server_addr());
        let args = parsed(&["hello", "--threshold", "0.25"]).unwrap();
        let wordy = parsed(&["x".repeat(10000).as_str()]).unwrap();
        let (reply, failed, sent) = std::thread::scope(|scope| {
            let ui = scope.spawn(|| {
                replies.map(|(status, body)| {
                    let wait = Duration::from_secs(5);
                    let mut request = server.recv_timeout(wait).unwrap().unwrap();
                    let mut sent = String::new();
                    request.as_reader().read_to_string(&mut sent).unwrap();
                    let bearer = request
                        .headers()
                        .iter()
                        .find(|h| h.field.equiv("Authorization"));
                    let bearer = bearer.map_or("", |h| h.value.as_str());
                    let seen = format!("{} {} {bearer} {sent}", request.method(), request.url());
                    let reply = tiny_http::Response::from_string(body);
                    request.respond(reply.with_status_code(status)).unwrap();
                    seen
                })
            });
            let known = collections(&url, "/nonexistent", Some("tok"));
            assert_eq!(listing(&known, false), "  c1  MiOS Dócs");
            assert_eq!(resolve(&known, "mios dÓcs"), "c1");
            assert_eq!(resolve(&known, "other"), "other");
            let ask = || query(&url, "tok", &[text("c1")], &args);
            let reply = ask().unwrap();
            let failed = [ask(), ask(), ask()].map(Result::unwrap_err);
            query(&url, "tok", &[], &wordy).unwrap();
            (reply, failed, ui.join().unwrap())
        });
        assert_eq!(
            sent[..2],
            [
                "GET /api/v1/knowledge/ Bearer tok ",
                r#"POST /api/v1/retrieval/query/collection Bearer tok {"collection_names": ["c1"], "query": "hello", "k": 5, "r": 0.25}"#
            ]
        );
        assert!(sent[5].contains(&format!(r#""query": "{}""#, "x".repeat(4000))));
        assert_eq!(
            Json::List(hits(&reply, 5)).dumps(false, true),
            r#"[{"score": 0.877, "source": "s.md", "snippet": "a\nb"}, {"score": 0.0, "source": "f", "snippet": "third"}, {"score": null, "source": "(unknown)", "snippet": "no meta"}]"#
        );
        assert_eq!(hits(&reply, -1).len(), 2);
        assert_eq!(split_lines("a\r\nb\rc\n\u{2028}"), ["a", "b", "c", ""]);
        assert_eq!(
            readable(&args, &hits(&reply, 1)),
            "query: hello\ncollection: (all)\nhits: 1\n\n  1. [0.877] s.md\n     a\n     b\n"
        );
        assert_eq!(failed[0], (text("http 500"), "é".repeat(400)));
        assert!(plain(&failed[1].0).starts_with("Expecting value"));
        assert!(plain(&failed[2].0).contains("object"));
    }

    #[test]
    fn webui_db_gives_what_it_holds_and_nothing_when_unreadable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("web.db");
        let db = path.to_str().unwrap();
        let known = || listing(&collections("", db, None), false);
        assert_eq!(known(), "(no collections)");
        assert!(!path.exists());
        let writer = rusqlite::Connection::open(&path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode=WAL;
                 CREATE TABLE knowledge(id, name, description, created_at);
                 INSERT INTO knowledge VALUES ('a', 'old', NULL, 1), ('b', 'nëw', 'x', 2), (7, 'n', '', 3);
                 BEGIN IMMEDIATE; DELETE FROM knowledge;",
            )
            .unwrap();
        assert_eq!(known(), "  b  nëw\n  a  old");
        let link = dir.path().join("elsewhere/web.db");
        fs::create_dir(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink("../web.db", &link).unwrap();
        let linked = collections("", link.to_str().unwrap(), None);
        assert_eq!(listing(&linked, false), known());
        assert!(rows(db, "SELECT key FROM api_key").is_empty());
        drop(writer);
        // The log stays when a program that another test starts holds the last read's lock meanwhile.
        fs::remove_file(dir.path().join("web.db-wal")).ok();
        fs::write(&path, "no database at all, only text").unwrap();
        assert_eq!(known(), "(no collections)");
    }
}
