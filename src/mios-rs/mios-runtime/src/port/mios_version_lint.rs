// AI-hint: The version-pin linter of a source tree and the read-only viking:// view of local skills, knowledge and memory.
// AI-related: automation/98-drift-checks.sh, usr/share/mios/mios.toml, usr/libexec/mios/mios-db, src/mios-rs/mios-runtime/src/shared/mios_comments.rs
use std::{
    ffi::CString,
    fs, io,
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};

use mios_resolver::layers;
use regex::Regex;

use crate::{
    shared::{mios_agent_helpers::pg_rows, mios_comments::iter_tracked_files},
    support::{at, quiet_pipe, run, standard_flags, Json, Outcome},
};

pub const TOOLS: &[crate::Tool] = &[("mios-version-lint", lint), ("mios-viking", viking)];

// ---- mios-version-lint ----

const LINT_DOC: &str = "NO-HARDCODE-VERSION law enforcement: forbid hand-pinned versions in URLs, package pins, and image digests unless allowlisted.";
const EXEMPT: &str = "automation/lib/globals.* MiOS-SBOM.csv usr/share/mios/artifacts/sbom/* usr/share/doc/* tests/* *.md *.tsv *.json";
const SCAN_EXT: &str = "sh bash py toml yml yaml container image";
const SKIP_DIRS: &str = ".git .gemini .claude .agents .system_generated node_modules venv __pycache__ .tox target build";

static PINS: LazyLock<Vec<(&str, Regex)>> = LazyLock::new(|| {
    [
        (
            "URL version literal",
            r#"https?://[^\s'"]+?/(?:releases/download|archive|releases/tag)/v?[0-9]+\.[0-9]+"#,
        ),
        (
            "pip/npm/bun pinned version",
            r"\b(?:pip|pip3|npm|bun)\s+install\s+.*?\b(?:==|~=|@)[0-9]+\.[0-9]+",
        ),
        ("Hardcoded @sha256 image digest", r"@sha256:[a-fA-F0-9]{64}"),
    ]
    .into_iter()
    .filter_map(|(what, pattern)| Some((what, Regex::new(pattern).ok()?)))
    .collect()
});

/// `[build.float]` of the vendor tier: the lower-case URL parts that may be pinned, and the
/// path patterns never read. A tree whose vendor tier is unreadable keeps the built-in patterns.
fn allowlist(root: Option<&Path>) -> (Vec<String>, Vec<String>) {
    let (vendor, fragments, ..) = layers::resolve_tier_dirs(root);
    let mut files = vec![vendor];
    files.extend(layers::fragments(&fragments));
    let merged = layers::merge_layer_files(&files).or_else(|_| {
        // One broken file does not take the others' entries with it.
        files.retain(|file| layers::merge_layer_files(&[file]).is_ok());
        layers::merge_layer_files(&files)
    });
    let merged = merged.ok();
    let texts = |key| -> Vec<String> {
        let rows = merged.as_ref().and_then(|table| at(table, key)?.as_array());
        let rows = rows.into_iter().flatten();
        rows.filter_map(|row| row.as_str().map(String::from))
            .collect()
    };
    let mut exempt: Vec<_> = EXEMPT.split(' ').map(String::from).collect();
    exempt.extend(texts("build.float.exempt_globs"));
    (texts("build.float.pinned_refs"), exempt)
}

fn is_exempt(rel: &str, globs: &[String]) -> bool {
    let c = |text: &str| CString::new(text).unwrap_or_default();
    let (path, base) = (c(rel), c(rel.rsplit('/').next().unwrap_or(rel)));
    globs.iter().any(|glob| {
        let glob = c(glob);
        // SAFETY: every string ends in NUL and outlives the calls.
        let fits = |text: &CString| unsafe {
            libc::fnmatch(glob.as_ptr(), text.as_ptr(), libc::FNM_NOESCAPE) == 0
        };
        fits(&path) || fits(&base)
    })
}

fn violations(rel: &str, text: &str, pinned: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    // A lone carriage return ends a line too.
    for (index, line) in text.replace("\r\n", "\n").split(['\n', '\r']).enumerate() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        for (kind, (what, pin)) in PINS.iter().enumerate() {
            let allowed = || {
                let lower = line.to_lowercase();
                kind == 0 && pinned.iter().any(|part| lower.contains(part))
            };
            if pin.is_match(line) && !allowed() {
                let shown: String = line.chars().take(80).collect();
                found.push(format!("{rel}:{}: {what}: {shown}", index + 1));
            }
        }
    }
    found
}

fn is_source(path: &Path) -> bool {
    let ext = path.extension().unwrap_or_default().to_ascii_lowercase();
    SCAN_EXT.split(' ').any(|known| ext == known)
}

fn is_skipped(name: &str) -> bool {
    SKIP_DIRS.split(' ').any(|skipped| skipped == name)
}

/// Sources of a checkout, tracked or not. Links are left out: a tracked one may name a path of
/// the image that this host lacks, and its target is scanned where it is tracked.
fn walk(dir: &Path, top: bool, found: &mut Vec<PathBuf>) -> Outcome<()> {
    let named = |error: io::Error| format!("{}: {error}", dir.display());
    let entries = fs::read_dir(dir).map_err(named)?;
    let entries: Vec<_> = entries.collect::<Result<_, _>>().map_err(named)?;
    let nested_checkout = !top && entries.iter().any(|entry| entry.file_name() == ".git");
    let mut below = Vec::new();
    for entry in entries {
        let (path, kind) = (entry.path(), entry.file_type().map_err(named)?);
        if kind.is_dir() {
            below.push((path, entry.file_name()));
        } else if !nested_checkout && !kind.is_symlink() && is_source(&path) {
            found.push(path);
        }
    }
    if nested_checkout {
        return Ok(());
    }
    below.retain(|(_, name)| !is_skipped(&name.to_string_lossy()));
    below
        .iter()
        .try_for_each(|(path, _)| walk(path, false, found))
}

/// The whole filesystem is read through its Git index: a walk would leave the checkout.
fn sources(root: &Path, whole_filesystem: bool) -> Outcome<Vec<PathBuf>> {
    let mut found = Vec::new();
    if !whole_filesystem {
        walk(root, true, &mut found)?;
        return Ok(found);
    }
    for (rel, full) in iter_tracked_files(&root.to_string_lossy())? {
        if !rel.split('/').any(is_skipped) && is_source(Path::new(&rel)) {
            found.push(full.into());
        }
    }
    if found.is_empty() {
        return Err("filesystem-root source census has no candidate files".into());
    }
    Ok(found)
}

fn scan(root: &Path, whole: bool, pinned: &[String], exempt: &[String]) -> Outcome<Vec<String>> {
    let mut found = Vec::new();
    for path in sources(root, whole)? {
        let rel = path.strip_prefix(root)?.to_string_lossy();
        if !is_exempt(&rel, exempt) {
            let bytes = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            // Bytes that are not UTF-8 are dropped, so they cannot split a pin.
            let text: String = bytes.utf8_chunks().map(|chunk| chunk.valid()).collect();
            found.extend(violations(&rel, &text, pinned));
        }
    }
    Ok(found)
}

fn lint(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-version-lint", LINT_DOC, args) {
        return code;
    }
    let root = args.first().filter(|root| !root.is_empty());
    let root = PathBuf::from(root.map_or(".", String::as_str));
    let resolved = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let whole = resolved.is_absolute() && resolved.parent().is_none();
    let (pinned, exempt) = allowlist(None);
    match scan(
        if whole { &resolved } else { &root },
        whole,
        &pinned,
        &exempt,
    ) {
        Err(error) => {
            eprintln!("[mios-version-lint] ERROR: source inspection failed: {error}");
            2
        }
        Ok(found) if found.is_empty() => 0,
        Ok(found) => {
            let found = found.join("\n  ");
            eprintln!("NO-HARDCODE-VERSION violations found:\n  {found}");
            if std::env::var("MIOS_VERSION_LINT_SOFT").as_deref() != Ok("1") {
                return 1;
            }
            println!("[mios-version-lint] SOFT mode enabled -- exiting 0");
            0
        }
    }
}

// ---- mios-viking ----

const USAGE: &str = "usage: mios-viking [-h] {ls,cat,find} ...";
const VERBS: [(&str, &str); 3] = [
    ("ls", "[-h] [--limit LIMIT] [--query QUERY] ns"),
    ("cat", "[-h] [--tier {l0,l1,l2}] node"),
    ("find", "[-h] [--ns NS] [--limit LIMIT] query"),
];

/// What a verb was given: its one argument and its options by full name.
#[derive(Default)]
struct Asked {
    subject: Option<String>,
    options: Vec<(&'static str, String)>,
    help: bool,
}

/// Why the arguments were refused, and whether the verb's own usage goes with it.
type Refusal = (bool, String);

impl Asked {
    fn parse(usage: &'static str, args: &[String]) -> Result<Asked, Refusal> {
        let known = usage
            .split_whitespace()
            .filter_map(|word| word.strip_prefix('['));
        let known: Vec<_> = known
            .filter(|w| w.starts_with("--"))
            .chain(["--help"])
            .collect();
        let is_flag = |arg: &str| {
            arg.len() > 1
                && arg.starts_with('-')
                && !arg.contains(' ')
                && (arg.parse::<f64>().is_err() || arg.contains(char::is_alphabetic))
        };
        let (mut asked, mut extra, mut only_words) = (Asked::default(), Vec::new(), false);
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            if arg == "--" && !only_words {
                only_words = true;
                continue;
            }
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let given = !only_words && name.len() > 2 && name.starts_with("--");
            let option = known
                .iter()
                .find(|option| given && option.starts_with(name));
            if (arg == "-h" && !only_words) || option == Some(&"--help") {
                asked.help = true;
                return Ok(asked);
            }
            let Some(option) = option else {
                if asked.subject.is_none() && (only_words || !is_flag(arg)) {
                    asked.subject = Some(arg.clone());
                } else {
                    extra.push(arg.as_str());
                }
                continue;
            };
            let refuse = |why: String| (true, format!("argument {option}: {why}"));
            let value = inline.or_else(|| args.next().filter(|arg| !is_flag(arg)).cloned());
            let value = value.ok_or_else(|| refuse("expected one argument".into()))?;
            if *option == "--limit" && value.trim().parse::<i64>().is_err() {
                return Err(refuse(format!("invalid int value: '{value}'")));
            }
            if *option == "--tier" && !["l0", "l1", "l2"].contains(&value.as_str()) {
                let why = format!("invalid choice: '{value}' (choose from 'l0', 'l1', 'l2')");
                return Err(refuse(why));
            }
            asked.options.push((option, value));
        }
        if asked.subject.is_none() {
            let name = usage.rsplit(' ').next().unwrap_or_default();
            return Err((
                true,
                format!("the following arguments are required: {name}"),
            ));
        }
        if !extra.is_empty() {
            return Err((
                false,
                format!("unrecognized arguments: {}", extra.join(" ")),
            ));
        }
        Ok(asked)
    }

    fn get<'a>(&'a self, name: &str, default: &'a str) -> &'a str {
        let last = self.options.iter().rev().find(|row| row.0 == name);
        last.map_or(default, |row| &row.1)
    }
}

fn setting(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| default.into())
}

fn skills_dir() -> PathBuf {
    setting(
        "MIOS_SKILLS_EPISODIC_DIR",
        "/var/lib/mios/ai/skills/episodic",
    )
    .into()
}

fn knowledge_table() -> String {
    setting("MIOS_KNOWLEDGE_TABLE", "knowledge")
}

/// `rows[:limit]`: a negative limit drops that many from the end.
fn cut<T>(rows: &mut Vec<T>, limit: i64) {
    let count = usize::try_from(limit.unsigned_abs()).unwrap_or(usize::MAX);
    rows.truncate(if limit < 0 {
        rows.len().saturating_sub(count)
    } else {
        count
    });
}

/// A column as text; SQL NULL reads "None", as readers of this output already see it.
fn column(row: &Json, name: &str) -> String {
    match row.get(name) {
        Some(Json::Str(text)) => text.clone(),
        Some(Json::Null) => "None".into(),
        Some(other) => other.dumps(false, false),
        None => String::new(),
    }
}

fn abstract_of(row: &Json) -> String {
    column(row, "q").chars().take(160).collect()
}

fn text(value: impl Into<String>) -> Json {
    Json::Str(value.into())
}

fn dict<const N: usize>(rows: [(&str, Json); N]) -> Json {
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).into())
}

fn node(id: String, l0: String) -> Json {
    dict([("id", text(id)), ("l0", text(l0))])
}

fn listed(rows: &[Json]) -> Json {
    Json::Int(rows.len() as i64)
}

fn failed(error: String) -> Json {
    dict([("ok", Json::Bool(false)), ("error", text(error))])
}

fn read_text(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    Ok(String::from_utf8_lossy(&bytes)
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

fn names(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).and_then(Iterator::collect::<io::Result<Vec<_>>>);
    let entries = entries.unwrap_or_default().into_iter();
    let mut names: Vec<_> = entries
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn ls_skills(dir: &Path, limit: i64) -> Vec<Json> {
    let mut files = names(dir);
    files.reverse();
    cut(&mut files, limit);
    files.retain(|name| name.ends_with(".md"));
    let goal = |name: &str| {
        let skill = read_text(&dir.join(name)).ok()?;
        let goal = skill.lines().find_map(|line| line.strip_prefix("goal:"))?;
        let goal = goal.trim().trim_matches(['\'', '"']);
        (!goal.is_empty()).then(|| goal.to_owned())
    };
    let rows = files.into_iter();
    rows.map(|name| node(format!("skills/{name}"), goal(&name).unwrap_or(name)))
        .collect()
}

fn ls_knowledge(limit: i64, query: &str) -> Vec<Json> {
    let (filter, params) = match query {
        "" => ("", vec![]),
        query => (
            "WHERE position($1 in lower(q)) > 0 ",
            vec![text(query.to_lowercase())],
        ),
    };
    let table = knowledge_table();
    let sql = format!("SELECT id, q FROM {table} {filter}ORDER BY ts DESC LIMIT {limit}");
    let rows = pg_rows(&sql, &params);
    let rows = rows.iter();
    rows.map(|row| node(format!("knowledge/{}", column(row, "id")), abstract_of(row)))
        .collect()
}

fn ls_memory(limit: i64) -> Vec<Json> {
    let dir = setting("MIOS_AI_MEMORY_DIR", "/var/lib/mios/ai/memory");
    let mut files = names(Path::new(&dir));
    cut(&mut files, limit);
    files
        .into_iter()
        .map(|name| node(format!("memory/{name}"), name))
        .collect()
}

/// One tier of a summary, or "" when the summarizer gives none.
fn summary(raw: &str, tiers: &str, wanted: &[&str]) -> Json {
    let program = setting("MIOS_SUMMARIZE_BIN", "mios-summarize");
    let argv = [&program, "--text", raw, "--tiers", tiers, "--json"];
    let done = run(&argv, None, Some(Duration::from_secs(130))).ok();
    let reply = done
        .filter(|done| !done.timed_out)
        .and_then(|done| Json::parse(std::str::from_utf8(&done.stdout).ok()?).ok());
    let found = wanted.iter().find_map(|tier| reply.as_ref()?.get(tier));
    found.cloned().unwrap_or_else(|| text(""))
}

fn cat(node: &str, tier: &str) -> Option<Json> {
    let content = if let Some(name) = node.strip_prefix("skills/") {
        let path = skills_dir().join(name);
        match (read_text(&path), tier) {
            (Err(e), _) => return Some(failed(format!("not found: {}: {e}", path.display()))),
            (Ok(raw), "l2") => text(raw),
            (Ok(raw), "l1") => summary(&raw, "l0,l1", &["l1", "l0"]),
            (Ok(raw), _) => summary(&raw, "l0", &["l0"]),
        }
    } else {
        let rid = node.strip_prefix("knowledge/")?;
        // Older ids read knowledge:<number>.
        let Ok(id) = rid.rsplit(':').next().unwrap_or(rid).trim().parse() else {
            return Some(failed(format!("bad knowledge id: {rid}")));
        };
        let sql = format!("SELECT q, answer FROM {} WHERE id = $1", knowledge_table());
        let rows = pg_rows(&sql, &[Json::Int(id)]);
        let Some(row) = rows.first() else {
            return Some(failed(format!("not found: {rid}")));
        };
        let raw = format!("Q: {}\n\nA: {}", column(row, "q"), column(row, "answer"));
        match tier {
            "l2" => text(raw),
            "l1" => summary(&raw, "l1", &["l1"]),
            _ => text(abstract_of(row)),
        }
    };
    let (ok, id, tier) = (Json::Bool(true), text(node), text(tier));
    Some(dict([
        ("ok", ok),
        ("id", id),
        ("tier", tier),
        ("content", content),
    ]))
}

fn find(query: &str, namespaces: &str, limit: i64) -> Json {
    let searched = |ns| namespaces.split(',').any(|name| name.trim() == ns);
    let mut hits = Vec::new();
    if searched("skills") {
        let lower = query.to_lowercase();
        hits = ls_skills(&skills_dir(), 200);
        hits.retain(|hit| column(hit, "l0").to_lowercase().contains(&lower));
        cut(&mut hits, limit);
    }
    if searched("knowledge") {
        hits.extend(ls_knowledge(limit, query));
    }
    let count = listed(&hits);
    cut(&mut hits, limit);
    let (ok, hits) = (Json::Bool(true), Json::List(hits));
    dict([
        ("ok", ok),
        ("query", text(query)),
        ("count", count),
        ("hits", hits),
    ])
}

fn answer(verb: &str, asked: &Asked) -> (i32, Json) {
    let subject = asked.subject.as_deref().unwrap_or_default();
    let limit = asked.get("--limit", "20").trim().parse().unwrap_or(20);
    if verb == "find" {
        return (
            0,
            find(subject, asked.get("--ns", "skills,knowledge"), limit),
        );
    }
    let path = subject.replace("viking://", "");
    let path = path.trim_matches('/');
    if verb == "cat" {
        let missing = || failed("node must be skills/<f> or knowledge/<id>".into());
        let shown = cat(path, asked.get("--tier", "l0"));
        return (
            if shown.is_some() { 0 } else { 2 },
            shown.unwrap_or_else(missing),
        );
    }
    let nodes = match path {
        "skills" => ls_skills(&skills_dir(), limit),
        "knowledge" => ls_knowledge(limit, asked.get("--query", "")),
        "memory" => ls_memory(limit),
        _ => {
            let error = format!("unknown namespace '{path}' (skills|knowledge|memory)");
            return (2, failed(error));
        }
    };
    let (ok, count) = (Json::Bool(true), listed(&nodes));
    let nodes = Json::List(nodes);
    (
        0,
        dict([
            ("ok", ok),
            ("ns", text(path)),
            ("count", count),
            ("nodes", nodes),
        ]),
    )
}

fn viking(args: &[String]) -> i32 {
    let args = args.strip_prefix(&["--".to_owned()]).unwrap_or(args);
    let verb = args.first().map_or("", String::as_str);
    if ["-h", "--help"].contains(&verb) {
        quiet_pipe();
        println!("{USAGE}");
        for (verb, usage) in VERBS {
            println!("       mios-viking {verb} {usage}");
        }
        return 0;
    }
    let Some((verb, usage)) = VERBS.into_iter().find(|known| known.0 == verb) else {
        let error = if verb.is_empty() || verb.starts_with('-') {
            "the following arguments are required: cmd".into()
        } else {
            format!("argument cmd: invalid choice: '{verb}' (choose from 'ls', 'cat', 'find')")
        };
        eprintln!("{USAGE}\nmios-viking: error: {error}");
        return 2;
    };
    match Asked::parse(usage, &args[1..]) {
        Ok(asked) if asked.help => {
            quiet_pipe();
            println!("usage: mios-viking {verb} {usage}");
            0
        }
        Ok(asked) => {
            let (code, reply) = answer(verb, &asked);
            // Only now: a mios-db that exits before reading its request must not end this process.
            quiet_pipe();
            println!("{}", reply.dumps(false, true));
            code
        }
        Err((true, error)) => {
            eprintln!("usage: mios-viking {verb} {usage}\nmios-viking {verb}: error: {error}");
            2
        }
        Err((false, error)) => {
            eprintln!("{USAGE}\nmios-viking: error: {error}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIN: &str = "fetch=https://example.invalid/p/releases/download/v9.8.7/payload\n";

    fn write(root: &Path, rel: &str, body: &[u8]) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn scanned(root: &Path, whole: bool) -> Vec<String> {
        let exempt: Vec<_> = EXEMPT.split(' ').map(String::from).collect();
        let mut found = scan(root, whole, &["allowed.invalid".into()], &exempt).unwrap();
        found.sort();
        found
    }

    #[test]
    fn pins_are_reported_as_the_python_reported_them() {
        let digest = "0123456789abcdef".repeat(4);
        let text = format!(
            "# https://x.y/releases/download/v1.2.3/f\n  curl https://x.y/releases/download/v1.2.3/f\r\n\
             pip install foo==1.2 @sha256:{digest}\rnpm install a@b1.2 -g c@4.5\npip install foo>=1.2==\n\
             https://ALLOWED.invalid/archive/2.0\nhttps://x.y/archive/v2.x\n"
        );
        let shown = &format!("pip install foo==1.2 @sha256:{digest}")[..80];
        assert_eq!(
            violations("a.sh", &text, &["allowed.invalid".into()]),
            [
                "a.sh:2: URL version literal: curl https://x.y/releases/download/v1.2.3/f"
                    .to_owned(),
                format!("a.sh:3: pip/npm/bun pinned version: {shown}"),
                format!("a.sh:3: Hardcoded @sha256 image digest: {shown}"),
                "a.sh:4: pip/npm/bun pinned version: npm install a@b1.2 -g c@4.5".into(),
            ]
        );
    }

    #[test]
    fn the_allowlist_is_the_vendor_tier_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let table = |keys: &str| format!("[build.float]\n{keys}\n").into_bytes();
        let vendor = table("pinned_refs = ['a.invalid']\nexempt_globs = ['v/*']");
        write(root, "usr/share/mios/mios.toml", &vendor);
        write(root, "etc/mios/mios.toml", &table("exempt_globs = ['*']"));
        write(root, "etc/mios/mios.d/1.toml", &table("pinned_refs = ['']"));
        let read = || {
            let (pinned, exempt) = allowlist(Some(root));
            (pinned.join(" "), exempt.join(" "))
        };
        assert_eq!(read(), ("a.invalid".into(), format!("{EXEMPT} v/*")));
        write(root, "usr/lib/mios/mios.d/2.toml", b"broken = [");
        let fragment = table("exempt_globs = ['w/*']");
        write(root, "usr/lib/mios/mios.d/1.toml", &fragment);
        assert_eq!(read(), ("a.invalid".into(), format!("{EXEMPT} w/*")));
    }

    #[test]
    fn a_checkout_is_walked_without_exempt_nested_built_or_linked_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".git/x.sh", PIN.as_bytes());
        for rel in [
            "n.txt",
            "a.md",
            "tests/x/a.sh",
            "sub/build/a.sh",
            "nested/a.sh",
            ".sh",
        ] {
            write(root, rel, PIN.as_bytes());
        }
        write(root, "nested/.git", b"gitdir: elsewhere\n");
        write(
            root,
            "sub/B.YAML",
            b"ok\n\xff\xfehttps://a/b/arch\xffive/v1.2\n",
        );
        std::os::unix::fs::symlink("sub/B.YAML", root.join("l.sh")).unwrap();
        std::os::unix::fs::symlink("/missing", root.join("m.toml")).unwrap();
        assert_eq!(
            scanned(root, false),
            ["sub/B.YAML:2: URL version literal: https://a/b/archive/v1.2"]
        );
        assert!(scan(&root.join("missing"), false, &[], &[]).is_err());
    }

    #[test]
    fn a_filesystem_root_is_read_through_its_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap();
        let git = |args: &[&str]| {
            let mut git = std::process::Command::new("git");
            assert!(git
                .current_dir(&root)
                .args(args)
                .status()
                .unwrap()
                .success());
        };
        git(&["init", "-q"]);
        write(&root, "untracked.sh", PIN.as_bytes());
        let error = scan(&root, true, &[], &[]).unwrap_err();
        assert!(error.to_string().contains("no candidate files"));
        write(&root, "good.ImAgE", b"clean\n");
        write(&root, "target/a.sh", PIN.as_bytes());
        git(&["add", "good.ImAgE", "target/a.sh"]);
        assert!(scanned(&root, true).is_empty());
        // The working file is read, not the version the index holds.
        write(&root, "good.ImAgE", PIN.as_bytes());
        let found = scanned(&root, true);
        assert!(
            found.len() == 1 && found[0].starts_with("good.ImAgE:1: URL"),
            "{found:?}"
        );
        let exempt = ["*.ImAgE".to_owned()];
        assert!(scan(&root, true, &[], &exempt).unwrap().is_empty());
        write(&root, ".git/index", b"invalid index");
        assert!(scan(&root, true, &[], &[]).is_err());
    }

    #[test]
    fn skills_list_newest_first_with_their_goal() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.md", b"---\r\ngoal: \"Fix the \xc3\xa9\"\r\n");
        write(dir.path(), "b.md", b"no goal\n");
        write(dir.path(), "c.md", b"goal: x goal: y\n");
        write(dir.path(), "z.txt", b"hi\n");
        let rows = |limit| Json::List(ls_skills(dir.path(), limit)).dumps(false, true);
        let c = r#"{"id": "skills/c.md", "l0": "x goal: y"}"#;
        let b = r#"{"id": "skills/b.md", "l0": "b.md"}"#;
        let a = r#"{"id": "skills/a.md", "l0": "Fix the \u00e9"}"#;
        assert_eq!(rows(20), format!("[{c}, {b}, {a}]"));
        // The limit counts every file, as before; a negative one drops from the end.
        assert_eq!(rows(2), format!("[{c}]"));
        assert_eq!(rows(-1), format!("[{c}, {b}]"));
        assert!(ls_skills(&dir.path().join("missing"), 5).is_empty());
    }

    #[test]
    fn arguments_are_read_as_argparse_read_them() {
        let parse = |verb: usize, line: &str| {
            let args: Vec<_> = line.split('|').map(String::from).collect();
            Asked::parse(VERBS[verb].1, &args)
        };
        let error = |verb, line| parse(verb, line).err().unwrap();
        let asked = parse(2, "--l=3|a b|--ns=|--limit|-1").ok().unwrap();
        assert_eq!(asked.subject.as_deref(), Some("a b"));
        assert_eq!(
            (asked.get("--limit", ""), asked.get("--ns", "x")),
            ("-1", "")
        );
        assert_eq!(parse(0, "-5").ok().unwrap().subject.as_deref(), Some("-5"));
        assert!(parse(0, "-inf").is_err() && parse(0, "-1e5").is_err());
        assert!(parse(0, "--bogus|-h").ok().unwrap().help);
        assert_eq!(
            error(2, "--|-dash|--ns|skills"),
            (false, "unrecognized arguments: --ns skills".into())
        );
        assert_eq!(
            error(2, "-x"),
            (true, "the following arguments are required: query".into())
        );
        assert_eq!(
            error(0, "a|--limit|--query"),
            (true, "argument --limit: expected one argument".into())
        );
        let tier = "argument --tier: invalid choice: 'l9' (choose from 'l0', 'l1', 'l2')";
        assert_eq!(error(1, "a|--tier|l9"), (true, tier.into()));
    }

    #[test]
    fn nodes_outside_the_stores_are_refused() {
        let ask = |verb: &str, subject: &str| {
            let subject = Some(subject.to_owned());
            let (code, reply) = answer(
                verb,
                &Asked {
                    subject,
                    ..Asked::default()
                },
            );
            (code, reply.dumps(false, true))
        };
        let refused = r#"{"ok": false, "error": "node must be skills/<f> or knowledge/<id>"}"#;
        assert_eq!(ask("cat", "viking://memory/x"), (2, refused.into()));
        assert_eq!(ask("cat", "knowledge/"), (2, refused.into()));
        let bad = r#"{"ok": false, "error": "bad knowledge id: abc"}"#;
        assert_eq!(ask("cat", "knowledge/abc"), (0, bad.into()));
        assert_eq!(ask("ls", "nope").0, 2);
    }
}
