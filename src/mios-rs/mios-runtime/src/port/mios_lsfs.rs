// AI-hint: Semantic filesystem CLI: versioned files under a root directory, indexed in pgvector for search by meaning, plus the durable cross-turn tasks table.
// AI-related: usr/share/mios/mios.toml [lsfs] [verbs.lsfs_*], usr/share/mios/postgres/schema-init.sql, usr/libexec/mios/mios-db
use crate::support::{self, Json, Outcome};
use std::{
    cmp::Reverse,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::mpsc,
    time::Duration,
};

pub const TOOLS: &[crate::Tool] = &[("mios-lsfs", main)];

const USAGE: &str = "usage: mios-lsfs COMMAND

  mount                            create the root directory
  create PATH
  write PATH CONTENT               new version (history kept, pruned to the configured count)
  search QUERY [--top-k N]         by meaning; by word when there is no index or embedder
  rollback PATH [--version N]      restore N (default: previous) as a NEW version
  share PATH                       print the canonical file:// URI
  tasks list [--status S] [--agent A]
  tasks add TITLE [--status S] [--agent A] [--notes T]
  tasks set ID [--status S] [--notes T]

Output is one JSON object. S is backlog, in-progress or done.
Env: MIOS_LSFS_ROOT_DIR, MIOS_LSFS_MAX_VERSIONS, MIOS_LSFS_EMBED_MODEL, MIOS_LSFS_INDEX=off (files only).
";
const HIST: &str = ".versions";
const WAIT: Duration = Duration::from_secs(20);
type Row = Vec<(String, Json)>;

struct Lsfs {
    root: PathBuf,
    keep: usize,
    model: String,
    embed_url: String,
    db: Option<String>,
}

struct Args {
    words: Vec<String>,
    options: Vec<(&'static str, String)>,
}

impl Args {
    /// argparse's rules: `--opt V`, `--opt=V`, unique prefixes, `--`, and dashed text that holds
    /// a space or is a number counts as a word.
    fn parse(args: &[String], count: usize, known: &[&'static str]) -> io::Result<Args> {
        let find = |arg: &str| {
            let name = arg.split('=').next().unwrap_or(arg);
            let mut all = known.iter().filter(|_| name.len() > 2);
            all.find(|option| option.starts_with(name)).copied()
        };
        let is_option = |arg: &str| {
            let digits = |text: &str| text.bytes().all(|b| b.is_ascii_digit() || b == b'.');
            let number = arg.strip_prefix('-').is_some_and(digits) && arg.parse::<f64>().is_ok();
            let word = number || arg.contains(' ');
            arg.len() > 1 && arg.starts_with('-') && (find(arg).is_some() || !word)
        };
        let (mut words, mut options) = (Vec::new(), Vec::new());
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            if arg == "--" {
                words.extend(rest.by_ref().cloned());
            } else if !is_option(arg) {
                words.push(arg.clone());
            } else {
                let name =
                    find(arg).ok_or_else(|| usage(format!("unrecognized arguments: {arg}")))?;
                let next = || rest.next().map(String::as_str).filter(|v| !is_option(v));
                let value = arg.split_once('=').map(|pair| pair.1).or_else(next);
                let value = value
                    .ok_or_else(|| usage(format!("argument {name}: expected one argument")))?;
                if name == "--status" && !["backlog", "in-progress", "done"].contains(&value) {
                    return Err(usage(format!(
                        "argument --status: invalid choice: '{value}'"
                    )));
                }
                options.push((name, value.to_owned()));
            }
        }
        if words.len() != count {
            let found = words.len();
            return Err(usage(format!(
                "expected {count} positional arguments, got {found}"
            )));
        }
        Ok(Args { words, options })
    }
    fn get(&self, name: &str) -> Option<&str> {
        let found = self.options.iter().rev().find(|o| o.0 == name);
        found.map(|o| o.1.as_str())
    }
    fn number(&self, name: &str) -> io::Result<Option<i64>> {
        let bad = |v: &str| usage(format!("argument {name}: invalid int value: '{v}'"));
        let parse = |v: &str| v.trim().parse().map_err(|_| bad(v));
        self.get(name).map(parse).transpose()
    }
}

fn answer(ok: bool, fields: Vec<(&str, Json)>) -> Row {
    let mut all = row(vec![("ok", Json::Bool(ok))]);
    all.extend(row(fields));
    all
}

fn row(fields: Vec<(&str, Json)>) -> Row {
    fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

fn text(value: &str) -> Json {
    Json::Str(value.to_owned())
}

/// A malformed command line: reported with the usage text and status 2.
fn usage(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why)
}

/// Unusable input, as opposed to a filesystem failure: reported as JSON with status 2.
fn invalid(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

fn safe(path: &str) -> io::Result<String> {
    let path = path.trim().trim_start_matches('/');
    let parts: Vec<_> = path.split('/').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|p| [HIST, ".."].contains(p)) {
        return Err(invalid(format!("invalid path: '{path}'")));
    }
    Ok(parts.join("/"))
}

/// Text with line ends normalised to \n; not-UTF-8 is InvalidData.
fn read(path: &Path) -> io::Result<String> {
    Ok(fs::read_to_string(path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn lines(output: &str) -> impl Iterator<Item = &str> {
    output
        .split(|c| matches!(c, '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))
        .filter(|line| !line.is_empty())
}

impl Lsfs {
    fn from_env() -> io::Result<Lsfs> {
        let env = |name: &str, or: &str| std::env::var(name).unwrap_or_else(|_| or.to_owned());
        let port = env("MIOS_PORTS_LLM_LIGHT", "8500");
        let base = env(
            "MIOS_RAG_EMBED_ENDPOINT",
            &format!("http://localhost:{port}"),
        );
        let base = base.trim_end_matches('/');
        let base = base.strip_suffix("/v1").unwrap_or(base);
        if base.starts_with("http://") {
            // The HTTP client would send plain http through these too; only http_proxy applies.
            for name in ["ALL_PROXY", "all_proxy", "HTTPS_PROXY", "https_proxy"] {
                std::env::remove_var(name);
            }
        }
        let keep = env("MIOS_LSFS_MAX_VERSIONS", "10").trim().parse::<i64>();
        let keep = keep.map_err(|e| io::Error::other(format!("MIOS_LSFS_MAX_VERSIONS: {e}")))?;
        Ok(Lsfs {
            root: env("MIOS_LSFS_ROOT_DIR", "/var/lib/mios/lsfs").into(),
            // Zero or less keeps every version.
            keep: usize::try_from(keep)
                .ok()
                .filter(|k| *k > 0)
                .unwrap_or(usize::MAX),
            model: env("MIOS_LSFS_EMBED_MODEL", "nomic-embed-text"),
            embed_url: format!("{base}/v1/embeddings"),
            db: (env("MIOS_LSFS_INDEX", "") != "off")
                .then(|| env("MIOS_LSFS_DB_BIN", "/usr/libexec/mios/mios-db")),
        })
    }

    fn history(&self, path: &str) -> PathBuf {
        self.root.join(HIST).join(path)
    }

    fn versions(&self, path: &str) -> Vec<i64> {
        let names = fs::read_dir(self.history(path)).into_iter().flatten();
        let names = names
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok());
        let mut found: Vec<i64> = names
            .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|n| n.parse().ok())
            .collect();
        found.sort_unstable();
        found
    }

    /// The statement's output, or None when the index is off or failed.
    fn query(&self, sql: &str, params: &[&str]) -> Option<String> {
        let params = params.iter().map(|p| text(p)).collect();
        let request = Json::Dict(row(vec![
            ("sql", text(sql)),
            ("params", Json::List(params)),
        ]));
        let request = request.dumps(false, true);
        let db = self.db.clone()?;
        // On a thread: a grandchild that keeps the pipes open would outlast run()'s own limit.
        let (send, reply) = mpsc::channel();
        std::thread::spawn(move || {
            let argv = [db.as_str(), "--pg-json"];
            send.send(support::run(&argv, Some(request.as_bytes()), Some(WAIT)))
        });
        let done = reply.recv_timeout(WAIT + Duration::from_secs(1));
        let done = done.ok()?.ok()?;
        let output = String::from_utf8(done.stdout).ok()?;
        (done.code == 0 && !done.timed_out).then(|| output.trim().to_owned())
    }

    /// The pgvector literal for `content`, or None when no embedder answers.
    fn embed(&self, content: &str) -> Option<String> {
        let ask = || -> Outcome<Option<String>> {
            let input: String = content.chars().take(4000).collect();
            let body = Json::Dict(row(vec![
                ("model", text(&self.model)),
                ("input", text(&input)),
            ]));
            let reply = support::http(
                "POST",
                &self.embed_url,
                &[("Content-Type", "application/json")],
                Some(body.dumps(false, true).as_bytes()),
                WAIT,
            )?;
            if !(200..300).contains(&reply.status) {
                return Err(format!("HTTP {}", reply.status).into());
            }
            let reply = Json::parse(std::str::from_utf8(&reply.body)?)?;
            let holder = match reply.get("data") {
                Some(Json::List(rows)) if !rows.is_empty() => &rows[0],
                _ => &reply,
            };
            let Some(Json::List(values)) = holder.get("embedding") else {
                return Ok(None);
            };
            let digits: Option<Vec<String>> = values
                .iter()
                .map(|value| match value {
                    Json::Int(n) => Some(format!("{n}.000000")),
                    Json::Float(n) => Some(format!("{n:.6}")),
                    _ => None,
                })
                .collect();
            Ok(digits
                .filter(|d| !d.is_empty())
                .map(|d| format!("[{}]", d.join(","))))
        };
        ask().ok().flatten()
    }

    /// Store `content` as the next version of `path`, drop the oldest versions and index it.
    fn commit(&self, path: &str, content: &str) -> io::Result<Row> {
        let version = self.versions(path).last().map_or(1, |last| last + 1);
        let (history, current) = (self.history(path), self.root.join(path));
        fs::create_dir_all(&history)?;
        fs::write(history.join(version.to_string()), content)?;
        fs::create_dir_all(current.parent().unwrap_or(&self.root))?;
        fs::write(&current, content)?;
        let versions = self.versions(path);
        for old in &versions[..versions.len().saturating_sub(self.keep)] {
            fs::remove_file(history.join(old.to_string()))?;
        }
        let vector = self.embed(content);
        let number = version.to_string();
        let mut params = vec![path, &number, content];
        let slots = vector.as_ref().map_or("NULL, NULL", |vector| {
            params.extend([vector.as_str(), &self.model]);
            "$4::vector, $5"
        });
        let sql = format!(
            "INSERT INTO lsfs_entries (path, version, content, emb, emb_model) VALUES ($1, $2::int, $3, {slots}) ON CONFLICT (path, version) DO NOTHING"
        );
        Ok(answer(
            true,
            vec![
                ("path", text(path)),
                ("version", Json::Int(version)),
                ("indexed", Json::Bool(self.query(&sql, &params).is_some())),
                ("embedded", Json::Bool(vector.is_some())),
            ],
        ))
    }

    fn lexical(&self, query: &str, limit: usize) -> Vec<Json> {
        let query = query.to_lowercase();
        let words: Vec<_> = query
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|word| word.chars().nth(1).is_some())
            .collect();
        let mut hits = Vec::new();
        let mut pending = vec![self.root.clone()];
        while let Some(dir) = pending.pop() {
            let mut below = Vec::new();
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if entry.file_name() != HIST {
                        below.push(path);
                    }
                } else if path.is_file() {
                    let Ok(content) = read(&path) else { continue };
                    let lower = content.to_lowercase();
                    let score: usize = words.iter().map(|w| lower.matches(w).count()).sum();
                    if score > 0 {
                        let snippet: String = content.chars().take(200).collect();
                        let name = path.strip_prefix(&self.root).unwrap_or(&path);
                        hits.push((score, name.to_string_lossy().into_owned(), snippet));
                    }
                }
            }
            pending.extend(below.into_iter().rev());
        }
        hits.sort_by_key(|hit| Reverse(hit.0));
        let hits = hits.into_iter().take(limit);
        hits.map(|(score, path, snippet)| {
            Json::Dict(row(vec![
                ("path", Json::Str(path)),
                ("score", Json::Float(score as f64)),
                ("snippet", Json::Str(snippet)),
            ]))
        })
        .collect()
    }

    fn semantic(&self, query: &str, limit: usize) -> io::Result<Vec<Json>> {
        let Some(vector) = self.embed(query) else {
            return Ok(Vec::new());
        };
        let sql = format!(
            "SELECT path, version, round((1-(emb <=> $1::vector))::numeric,4), left(content,200) FROM lsfs_entries e WHERE emb IS NOT NULL AND version = (SELECT max(version) FROM lsfs_entries WHERE path = e.path) ORDER BY emb <=> $1::vector LIMIT {limit}"
        );
        let output = self.query(&sql, &[&vector]).unwrap_or_default();
        let rows = lines(&output).map(|line| line.split('\t').collect::<Vec<_>>());
        rows.filter(|cells| cells.len() >= 4)
            .map(|cells| {
                let bad =
                    |cell: &str| invalid(format!("not a number in the index reply: '{cell}'"));
                let version = cells[1].trim().parse().map_err(|_| bad(cells[1]))?;
                let score = cells[2].trim().parse().map_err(|_| bad(cells[2]))?;
                Ok(Json::Dict(row(vec![
                    ("path", text(cells[0])),
                    ("version", Json::Int(version)),
                    ("score", Json::Float(score)),
                    ("snippet", text(cells[3])),
                ])))
            })
            .collect()
    }

    fn tasks(&self, command: &str, args: &Args) -> (Row, i32) {
        let agent = args.get("--agent").unwrap_or("global");
        let (status, notes) = (args.get("--status"), args.get("--notes"));
        let (ok, field, value) = match command {
            "add" => {
                let id = self.query(
                    "INSERT INTO tasks (title, status, agent, notes) VALUES ($1,$2,$3,$4) RETURNING id",
                    &[&args.words[0], status.unwrap_or("backlog"), agent, notes.unwrap_or("")],
                );
                let first = id.as_deref().and_then(|o| lines(o).next());
                (id.is_some(), "id", first.map_or(Json::Null, text))
            }
            "set" => {
                let (mut sets, mut params) = ("updated_at = now()".to_owned(), Vec::new());
                for (column, value) in [("status", status), ("notes", notes)] {
                    if let Some(value) = value {
                        params.push(value);
                        sets.push_str(&format!(", {column} = ${}", params.len()));
                    }
                }
                params.push(&args.words[0]);
                let id = params.len();
                let sql = format!("UPDATE tasks SET {sets} WHERE id = ${id}::uuid RETURNING id");
                let changed = self.query(&sql, &params).is_some_and(|o| !o.is_empty());
                (changed, "id", text(&args.words[0]))
            }
            _ => {
                let mut params = vec![agent];
                params.extend(status);
                let and = status.map_or("", |_| " AND status = $2");
                let sql = format!("SELECT id, status, agent, title, notes FROM tasks WHERE agent = $1{and} ORDER BY updated_at DESC LIMIT 200");
                let output = self.query(&sql, &params);
                let columns = ["id", "status", "agent", "title", "notes"];
                let rows = lines(output.as_deref().unwrap_or(""))
                    .map(|l| {
                        Json::Dict(row(columns
                            .into_iter()
                            .zip(l.split('\t').map(text))
                            .collect()))
                    })
                    .collect();
                (output.is_some(), "tasks", Json::List(rows))
            }
        };
        (answer(ok, vec![(field, value)]), i32::from(!ok))
    }

    fn file(&self, command: &str, args: &Args) -> io::Result<(Row, i32)> {
        let path = safe(&args.words[0])?;
        let current = self.root.join(&path);
        let refuse = |why: &str| answer(false, vec![("error", text(why))]);
        let done = match command {
            "create" if current.exists() => answer(
                true,
                vec![("path", text(&path)), ("existed", Json::Bool(true))],
            ),
            "create" => self.commit(&path, "")?,
            "write" => self.commit(&path, &args.words[1])?,
            "share" if !current.exists() => return Ok((refuse("not found"), 1)),
            "share" => {
                let uri = format!("file://{}", std::path::absolute(current)?.display());
                answer(true, vec![("uri", Json::Str(uri))])
            }
            _ => {
                let versions = self.versions(&path);
                let previous = versions.iter().rev().nth(1).copied();
                let wanted = args.number("--version")?.filter(|v| *v != 0).or(previous);
                let Some(target) = wanted.filter(|v| versions.contains(v)) else {
                    let mut refusal = refuse("no such version");
                    let versions = versions.into_iter().map(Json::Int).collect();
                    refusal.push(("versions".into(), Json::List(versions)));
                    return Ok((refusal, 1));
                };
                let content = read(&self.history(&path).join(target.to_string()))?;
                let mut done = self.commit(&path, &content)?;
                done.push(("restored_from".into(), Json::Int(target)));
                done
            }
        };
        Ok((done, 0))
    }

    /// The JSON object to print and the exit status.
    fn call(&self, args: &[String]) -> io::Result<(Row, i32)> {
        let split = |args: &[String]| match args.split_first() {
            Some((command, rest)) => Ok((command.clone(), rest.to_vec())),
            None => Err(usage("a command is required".into())),
        };
        let (command, rest) = split(args)?;
        match command.as_str() {
            "mount" => {
                Args::parse(&rest, 0, &[])?;
                fs::create_dir_all(&self.root)?;
                // create_dir_all accepts an empty path.
                fs::metadata(&self.root)?;
                let root = text(&self.root.to_string_lossy());
                Ok((answer(true, vec![("root", root)]), 0))
            }
            "create" | "share" => self.file(&command, &Args::parse(&rest, 1, &[])?),
            "write" => self.file(&command, &Args::parse(&rest, 2, &[])?),
            "rollback" => self.file(&command, &Args::parse(&rest, 1, &["--version"])?),
            "search" => {
                let args = Args::parse(&rest, 1, &["--top-k"])?;
                let limit = args.number("--top-k")?.unwrap_or(5).max(1) as usize;
                let query = &args.words[0];
                let (mut mode, mut hits) = ("semantic", self.semantic(query, limit)?);
                if hits.is_empty() {
                    (mode, hits) = ("lexical", self.lexical(query, limit));
                }
                let hits = ("hits", Json::List(hits));
                Ok((
                    answer(
                        true,
                        vec![("mode", text(mode)), ("query", text(query)), hits],
                    ),
                    0,
                ))
            }
            "tasks" => {
                let (command, rest) = split(&rest)?;
                let (count, known): (_, &[&'static str]) = match command.as_str() {
                    "list" => (0, &["--status", "--agent"]),
                    "add" => (1, &["--status", "--agent", "--notes"]),
                    "set" => (1, &["--status", "--notes"]),
                    other => return Err(usage(format!("tasks: invalid choice: '{other}'"))),
                };
                Ok(self.tasks(&command, &Args::parse(&rest, count, known)?))
            }
            other => Err(usage(format!("invalid choice: '{other}'"))),
        }
    }
}

fn main(args: &[String]) -> i32 {
    let mut flags = args.iter().take_while(|arg| *arg != "--");
    if flags.any(|arg| arg == "-h" || arg == "--help") {
        return i32::from(io::stdout().write_all(USAGE.as_bytes()).is_err());
    }
    let (reply, code) = match Lsfs::from_env().and_then(|lsfs| lsfs.call(args)) {
        Ok(done) => done,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => (
            answer(false, vec![("error", Json::Str(error.to_string()))]),
            2,
        ),
        Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
            eprintln!("{USAGE}mios-lsfs: error: {error}");
            return 2;
        }
        Err(error) => {
            eprintln!("mios-lsfs: {error}");
            return 1;
        }
    };
    match writeln!(io::stdout(), "{}", Json::Dict(reply).dumps(false, true)) {
        Ok(()) => code,
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn store(root: &Path) -> Lsfs {
        Lsfs {
            root: root.join("root"),
            keep: 3,
            model: "m".into(),
            embed_url: "http://127.0.0.1:1/v1/embeddings".into(),
            db: None,
        }
    }

    /// The printed JSON and exit status; usage errors are ("", 2) and file errors ("", 1).
    fn call(lsfs: &Lsfs, args: &[&str]) -> (String, i32) {
        let args: Vec<_> = args.iter().map(|a| a.to_string()).collect();
        match lsfs.call(&args) {
            Ok((row, code)) => (Json::Dict(row).dumps(false, true), code),
            Err(e) => match e.kind() {
                io::ErrorKind::InvalidData => (e.to_string(), 2),
                io::ErrorKind::InvalidInput => (String::new(), 2),
                _ => (String::new(), 1),
            },
        }
    }

    #[test]
    fn versions_are_kept_pruned_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let fs_ = store(dir.path());
        for body in ["one", "two", "three foo_bar FOO_BAR", "- four"] {
            assert_eq!(call(&fs_, &["write", "/a//b", body]).1, 0);
        }
        assert_eq!(fs_.versions("a/b"), [2, 3, 4]);
        assert_eq!(
            call(&fs_, &["rollback", "a/b"]),
            (r#"{"ok": true, "path": "a/b", "version": 5, "indexed": false, "embedded": false, "restored_from": 3}"#.into(), 0)
        );
        assert_eq!(
            call(&fs_, &["rollback", "a/b", "--vers=99"]),
            (
                r#"{"ok": false, "error": "no such version", "versions": [3, 4, 5]}"#.into(),
                1
            )
        );
        assert_eq!(
            call(&fs_, &["search", "--top-k", "-4", "foo_bar x"]),
            (r#"{"ok": true, "mode": "lexical", "query": "foo_bar x", "hits": [{"path": "a/b", "score": 2.0, "snippet": "three foo_bar FOO_BAR"}]}"#.into(), 0)
        );
    }

    #[test]
    fn bad_paths_text_and_arguments_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let fs_ = store(dir.path());
        for path in ["../x", "a/../x", ".versions/x", " / "] {
            assert_eq!(call(&fs_, &["write", path, "y"]).1, 2, "{path}");
        }
        assert!(!fs_.root.exists());
        let nowhere = Lsfs {
            root: PathBuf::new(),
            ..store(dir.path())
        };
        assert_eq!(call(&nowhere, &["mount"]), (String::new(), 1));
        assert_eq!(call(&fs_, &["write", "a", "-x"]), (String::new(), 2));
        assert_eq!(call(&fs_, &["write", "a", "--", "-x"]).1, 0);
        assert_eq!(call(&fs_, &["write", "a/b", "x"]).1, 1);
        fs::write(fs_.history("a").join("7"), b"\xff").unwrap();
        assert_eq!(call(&fs_, &["rollback", "a", "--version", "7"]).1, 2);
        assert_eq!(read(&fs_.root.join("a")).unwrap(), "-x");
        assert_eq!(call(&fs_, &["tasks", "add", "t", "--status", "bad"]).1, 2);
        assert_eq!(
            call(&fs_, &["tasks", "list"]),
            (r#"{"ok": false, "tasks": []}"#.into(), 1)
        );
    }

    #[test]
    fn index_requests_and_replies() {
        let dir = tempfile::tempdir().unwrap();
        let (db, log) = (dir.path().join("db"), dir.path().join("log"));
        let script = format!(
            "#!/bin/sh\ncat > {}\nprintf '1\\tdone\\t0.5\\tT\\n\\n2\\t4\\t0.9100\\tsnip\\n'\n",
            log.display()
        );
        fs::write(&db, script).unwrap();
        fs::set_permissions(&db, fs::Permissions::from_mode(0o755)).unwrap();
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let mut fs_ = store(dir.path());
        fs_.db = Some(db.display().to_string());
        fs_.embed_url = format!("http://{}/v1/embeddings", server.server_addr());
        assert_eq!(call(&fs_, &["tasks", "set", "9", "--notes", ""]).1, 0);
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            r#"{"sql": "UPDATE tasks SET updated_at = now(), notes = $1 WHERE id = $2::uuid RETURNING id", "params": ["", "9"]}"#
        );
        let worker = std::thread::spawn(move || {
            let reply = r#"{"data":[{"embedding":[0.1234567,-1,2e-7]}]}"#;
            for _ in 0..2 {
                let request = server.recv().unwrap();
                request
                    .respond(tiny_http::Response::from_string(reply))
                    .unwrap();
            }
        });
        // The stub's first row has no integer version.
        let refused = call(&fs_, &["search", "q"]);
        assert_eq!(refused.1, 2, "{}", refused.0);
        let good = "#!/bin/sh\ncat > /dev/null\nprintf 'p\\t4\\t0.9100\\tsnip\\n'\n";
        fs::write(dir.path().join("good"), good).unwrap();
        fs::set_permissions(dir.path().join("good"), fs::Permissions::from_mode(0o755)).unwrap();
        fs_.db = Some(dir.path().join("good").display().to_string());
        assert_eq!(
            call(&fs_, &["search", "q"]),
            (r#"{"ok": true, "mode": "semantic", "query": "q", "hits": [{"path": "p", "version": 4, "score": 0.91, "snippet": "snip"}]}"#.into(), 0)
        );
        worker.join().unwrap();
        let sent = fs::read_to_string(&log).unwrap();
        assert!(
            sent.ends_with(r#""params": ["[0.123457,-1.000000,0.000000]"]}"#),
            "{sent}"
        );
    }

    #[test]
    fn from_test_mios_lsfs() {
        let dir = tempfile::tempdir().unwrap();
        let fs_ = store(dir.path());
        let hit = |word: &str| {
            call(&fs_, &["search", word])
                .0
                .contains(r#""path": "n/a.md""#)
        };
        // Each step, and which of the two texts a search then finds: only the current one.
        for (step, firewall, backup) in [
            (
                &["write", "n/a.md", "firewall blocks port 8080"][..],
                true,
                false,
            ),
            (&["write", "n/a.md", "nightly database backup"], false, true),
            (&["rollback", "n/a.md"], true, false),
        ] {
            assert_eq!(call(&fs_, step).1, 0, "{step:?}");
            assert_eq!(
                (hit("firewall"), hit("backup")),
                (firewall, backup),
                "{step:?}"
            );
        }
    }
}
