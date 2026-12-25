// AI-hint: Programs over built artifacts: name the first divergent path of two rootfs trees, and accept or reject a daily training bundle.
// AI-related: usr/share/mios/mios.toml, src/mios-rs/mios-gate/src/port/mod.rs
use super::support;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[];
pub const TOOLS: &[super::Tool] = &[
    ("mios-repro-compare.py", repro_compare),
    ("mios-artifact-ingest.py", artifact_ingest),
];

/// Exit status and standard output, or the message that goes to standard error with status 2.
type Outcome = Result<(i32, String), String>;

fn finish(outcome: Outcome) -> i32 {
    match outcome {
        Ok((status, text)) => {
            println!("{text}");
            status
        }
        Err(why) => {
            eprintln!("{why}");
            2
        }
    }
}

fn repro_compare(argv: &[String]) -> i32 {
    finish(compared(argv))
}

fn compared(argv: &[String]) -> Outcome {
    const USAGE: &str = "usage: mios-repro-compare.py ROOT_A ROOT_B [--toml FILE]";
    let flag = argv.iter().position(|a| a == "--toml");
    let toml = flag.and_then(|i| argv.get(i + 1));
    let roots: Vec<&Path> = argv
        .iter()
        .filter(|a| !a.starts_with("--") && Some(*a) != toml)
        .map(Path::new)
        .collect();
    let (&[a, b], true) = (roots.as_slice(), flag.is_some() == toml.is_some()) else {
        return Err(USAGE.to_owned());
    };
    if !a.is_dir() || !b.is_dir() {
        return Err(USAGE.to_owned());
    }
    let found = repro_config(toml)
        .and_then(|(ignore, mtime)| first_divergence(a, b, &ignore, mtime))
        .map_err(|why| format!("mios-repro-compare.py: {why}"))?;
    Ok(match found {
        None => (0, "reproducible: the two trees are identical".to_owned()),
        Some((path, why)) => (1, format!("NOT REPRODUCIBLE: first divergent path: /{path} ({why})\n  help: a build phase embedded a timestamp, hostname, build path or random ordering here")),
    })
}

/// `[repro_gate]` ignore patterns and compare_mtime; without the file nothing is ignored.
fn repro_config(toml: Option<&String>) -> Result<(Vec<String>, bool), String> {
    let Some(path) = toml.map(Path::new).filter(|p| p.is_file()) else {
        return Ok((Vec::new(), true));
    };
    let doc = support::toml_file(path)?;
    if doc.get("repro_gate").is_some_and(|gate| !gate.is_table()) {
        return Err(format!("{}: [repro_gate] is not a table", path.display()));
    }
    let ignore = match support::at(&doc, "repro_gate.ignore") {
        None => Some(Vec::new()),
        Some(v) => v.as_array().and_then(|list| {
            let patterns = list.iter().map(|p| p.as_str().map(str::to_owned));
            patterns.collect()
        }),
    };
    let mtime = support::at(&doc, "repro_gate.compare_mtime").map_or(Some(true), |v| v.as_bool());
    match (ignore, mtime) {
        (Some(ignore), Some(mtime)) => Ok((ignore, mtime)),
        _ => Err(format!(
            "{}: [repro_gate] needs ignore as a list of strings and compare_mtime as a boolean",
            path.display()
        )),
    }
}

/// Type, content, mode and mtime, in the order a difference names them.
type Entry = (&'static str, Vec<u8>, u32, (i64, i64));
/// Keyed by the relative path's bytes: Python sorts whole strings, not path components.
type Listing = BTreeMap<Vec<u8>, Entry>;

fn first_divergence(
    a: &Path,
    b: &Path,
    ignore: &[String],
    mtime: bool,
) -> Result<Option<(String, String)>, String> {
    let (mut la, mut lb) = (Listing::new(), Listing::new());
    list(a, b"", ignore, mtime, &mut la)?;
    list(b, b"", ignore, mtime, &mut lb)?;
    let first = la
        .keys()
        .chain(lb.keys())
        .filter(|rel| la.get(*rel) != lb.get(*rel))
        .min();
    Ok(first.map(|rel| {
        let why = match (la.get(rel), lb.get(rel)) {
            (Some(x), Some(y)) => {
                let what = [
                    ("type", x.0 != y.0),
                    ("content", x.1 != y.1),
                    ("mode", x.2 != y.2),
                    ("mtime", x.3 != y.3),
                ];
                let what: Vec<_> = what.iter().filter(|w| w.1).map(|w| w.0).collect();
                format!("differs in {}", what.join("/"))
            }
            (Some(_), None) => "only in first build".to_owned(),
            _ => "only in second build".to_owned(),
        };
        (String::from_utf8_lossy(rel).into_owned(), why)
    }))
}

/// Everything below `dir`. An ignored directory is still entered: only paths are ignored.
fn list(
    dir: &Path,
    prefix: &[u8],
    ignore: &[String],
    mtime: bool,
    out: &mut Listing,
) -> Result<(), String> {
    let fail = |path: &Path, e: io::Error| format!("{}: {e}", path.display());
    for item in std::fs::read_dir(dir).map_err(|e| fail(dir, e))? {
        let item = item.map_err(|e| fail(dir, e))?;
        let path = item.path();
        let rel = [prefix, item.file_name().as_bytes()].concat();
        let meta = item.metadata().map_err(|e| fail(&path, e))?;
        if meta.is_dir() {
            list(&path, &[&rel, &b"/"[..]].concat(), ignore, mtime, out)?;
        }
        let name: Vec<char> = String::from_utf8_lossy(&rel).chars().collect();
        if ignore
            .iter()
            .any(|p| fnmatch(&p.chars().collect::<Vec<_>>(), &name))
        {
            continue;
        }
        let (kind, content) = if meta.is_symlink() {
            let target = std::fs::read_link(&path).map_err(|e| fail(&path, e))?;
            ("symlink", target.into_os_string().into_vec())
        } else if meta.is_file() {
            let mut hash = Sha256::new();
            std::fs::File::open(&path)
                .and_then(|mut f| io::copy(&mut f, &mut hash))
                .map_err(|e| fail(&path, e))?;
            ("file", hash.finalize().to_vec())
        } else if meta.is_dir() {
            ("dir", Vec::new())
        } else {
            ("special", Vec::new())
        };
        let time = if mtime && (meta.is_symlink() || meta.is_file()) {
            (meta.mtime(), meta.mtime_nsec())
        } else {
            (0, 0)
        };
        out.insert(rel, (kind, content, meta.mode() & 0o7777, time));
    }
    Ok(())
}

/// Python's fnmatchcase: `*` and `?` also match `/`, and an unclosed `[` is itself.
pub fn fnmatch(pattern: &[char], name: &[char]) -> bool {
    let Some((&first, rest)) = pattern.split_first() else {
        return name.is_empty();
    };
    if first == '*' {
        return (0..=name.len()).any(|i| fnmatch(rest, &name[i..]));
    }
    let Some((&c, tail)) = name.split_first() else {
        return false;
    };
    if first == '[' {
        let negated = rest.first() == Some(&'!');
        let set = &rest[usize::from(negated)..];
        // A `]` in first position is a member, not the end.
        if let Some(end) = (1..set.len()).find(|&i| set[i] == ']') {
            return in_set(&set[..end], c) != negated && fnmatch(&set[end + 1..], tail);
        }
    }
    (first == '?' || first == c) && fnmatch(rest, tail)
}

fn in_set(set: &[char], c: char) -> bool {
    match set {
        [] => false,
        [low, '-', high, rest @ ..] => (*low <= c && c <= *high) || in_set(rest, c),
        [one, rest @ ..] => *one == c || in_set(rest, c),
    }
}

fn artifact_ingest(argv: &[String]) -> i32 {
    finish(match argv {
        [bundle] => judged(Path::new(bundle)),
        _ => Err("usage: mios-artifact-ingest.py <bundle-dir>".to_owned()),
    })
}

fn judged(bundle: &Path) -> Outcome {
    let mut lines = validate(bundle).map_err(|why| format!("mios-artifact-ingest.py: {why}"))?;
    let accepted = lines.is_empty();
    let verdict = if accepted { "ACCEPTED" } else { "REJECTED" };
    lines.push(format!("VERDICT: {verdict}"));
    Ok((i32::from(!accepted), lines.join("\n")))
}

fn validate(bundle: &Path) -> Result<Vec<String>, String> {
    let mut errs = Vec::new();
    let files: [(&str, RecordCheck); 2] = [("sft.jsonl", check_sft), ("dpo.jsonl", check_dpo)];
    for (name, check) in files {
        let path = bundle.join(name);
        let text = if path.is_file() {
            support::text(&path)?
        } else {
            String::new()
        };
        let mut lines = text.split(line_break).filter(|l| !blank(l)).peekable();
        if lines.peek().is_none() {
            errs.push(format!("{name}: missing or empty"));
        }
        for (i, line) in lines.enumerate() {
            let found = serde_json::from_str(line)
                .map_err(|_| unparseable("JSONDecodeError"))
                .and_then(|record| check(&record));
            if let Err(e) = found {
                errs.push(format!("{name}:{}: {e}", i + 1));
            }
        }
    }
    if let Err(class) = check_manifest(bundle, &mut errs) {
        errs.push(format!("manifest.json: unusable ({class})"));
    }
    Ok(errs)
}

/// Where `str.splitlines` splits; several of these may stand unescaped in a JSON string.
fn line_break(c: char) -> bool {
    matches!(
        c,
        '\n'..='\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// `not s.strip()`.
fn blank(s: &str) -> bool {
    s.chars()
        .all(|c| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

type Finding = Result<(), String>;
type RecordCheck = fn(&Value) -> Finding;

/// A record of the wrong shape, named by the Python exception class it stands for.
fn unparseable(class: &str) -> String {
    format!("unparseable ({class})")
}

/// `set(record) == set(want)`, then usable by key.
fn has_keys(record: &Value, want: &[&str]) -> Result<bool, String> {
    let same = |keys: &[&str]| {
        keys.iter().all(|k| want.contains(k)) && want.iter().all(|k| keys.contains(k))
    };
    match record {
        Value::Object(o) => Ok(same(&o.keys().map(String::as_str).collect::<Vec<_>>())),
        Value::String(_) => Ok(false),
        Value::Array(items) if !items.iter().any(|v| v.is_array() || v.is_object()) => {
            let strings: Vec<_> = items.iter().filter_map(Value::as_str).collect();
            if strings.len() == items.len() && same(&strings) {
                Err(unparseable("TypeError"))
            } else {
                Ok(false)
            }
        }
        _ => Err(unparseable("TypeError")),
    }
}

/// The messages when there are any; None for whatever Python calls false.
fn messages(value: &Value) -> Result<Option<&[Value]>, String> {
    let class = match value {
        Value::Array(m) => return Ok(Some(m.as_slice()).filter(|m| !m.is_empty())),
        Value::Null | Value::Bool(false) => return Ok(None),
        Value::Number(n) if n.as_f64() == Some(0.0) => return Ok(None),
        Value::String(s) if s.is_empty() => return Ok(None),
        Value::Object(o) if o.is_empty() => return Ok(None),
        Value::String(_) => "AttributeError",
        Value::Object(_) => "KeyError",
        _ => "TypeError",
    };
    Err(unparseable(class))
}

fn has_role(message: &Value, roles: &[&str]) -> Result<bool, String> {
    let Value::Object(fields) = message else {
        return Err(unparseable("AttributeError"));
    };
    let role = fields.get("role").and_then(Value::as_str);
    Ok(role.is_some_and(|r| roles.contains(&r)))
}

fn check_sft(record: &Value) -> Finding {
    let turns = if has_keys(record, &["messages"])? {
        messages(&record["messages"])?
    } else {
        None
    };
    let ends_well = |last: &Value| {
        let said = match &last["content"] {
            Value::String(s) => !blank(s),
            _ => last.get("content").is_some(),
        };
        Ok::<_, String>(has_role(last, &["assistant"])? && said)
    };
    let turns = turns.unwrap_or_default();
    if !turns.last().map_or(Ok(false), ends_well)? {
        return Err(
            "sft record must be exactly {messages} ending in a non-empty assistant turn".into(),
        );
    }
    for turn in turns {
        if !has_role(turn, &["system", "user", "assistant"])? {
            return Err("sft record has an unknown role".into());
        }
    }
    Ok(())
}

fn check_dpo(record: &Value) -> Finding {
    if !has_keys(
        record,
        &["input", "preferred_output", "non_preferred_output"],
    )? {
        return Err(
            "dpo record keys must be exactly input/preferred_output/non_preferred_output".into(),
        );
    }
    let last = messages(&record["input"]["messages"])?.and_then(<[Value]>::last);
    if !last.map_or(Ok(false), |m| has_role(m, &["user"]))? {
        return Err("dpo input.messages must end with a user turn".into());
    }
    let (good, bad) = (&record["preferred_output"], &record["non_preferred_output"]);
    if !one_assistant(good) || !one_assistant(bad) {
        return Err("each dpo output must be one non-empty assistant message".into());
    }
    if equal(good, bad) {
        return Err("dpo preferred and non-preferred are identical".into());
    }
    Ok(())
}

fn one_assistant(output: &Value) -> bool {
    let Some([message]) = output.as_array().map(Vec::as_slice) else {
        return false;
    };
    message["role"] == "assistant" && message["content"].as_str().is_some_and(|c| !blank(c))
}

/// Python's `==`, where 1, 1.0 and true are one value.
fn equal(a: &Value, b: &Value) -> bool {
    let number = |v: &Value| v.as_f64().or(v.as_bool().map(f64::from));
    match (a, b) {
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(x, y)| equal(x, y))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, v)| y.get(k).is_some_and(|w| equal(v, w)))
        }
        _ => a == b || number(a).is_some_and(|x| number(b) == Some(x)),
    }
}

/// Every listed file against its bytes; the error is the Python exception class.
fn check_manifest(bundle: &Path, errs: &mut Vec<String>) -> Result<(), &'static str> {
    let raw = std::fs::read(bundle.join("manifest.json")).map_err(|e| os_error(&e))?;
    let text = String::from_utf8(raw).map_err(|_| "UnicodeDecodeError")?;
    let manifest: Value = serde_json::from_str(&text).map_err(|_| "JSONDecodeError")?;
    let fields = manifest.as_object().ok_or("AttributeError")?;
    let files = match fields.get("files") {
        None => return Ok(()),
        Some(Value::Array(files)) => files,
        Some(Value::Object(o)) if o.is_empty() => return Ok(()),
        Some(Value::String(s)) if s.is_empty() => return Ok(()),
        Some(_) => return Err("TypeError"),
    };
    for file in files {
        let file = file.as_object().ok_or("TypeError")?;
        let field = |key: &str| file.get(key).ok_or("KeyError");
        let name = field("name")?.as_str().ok_or("TypeError")?;
        // `components` drops the trailing `/` or `/.` that pathlib drops.
        let path: PathBuf = bundle.join(name).components().collect();
        let bytes = std::fs::read(path).map_err(|e| os_error(&e))?;
        let intact = equal(field("bytes")?, &bytes.len().into())
            && *field("sha256")? == format!("{:x}", Sha256::digest(&bytes));
        if !intact {
            let path = field("path")?;
            let path = path
                .as_str()
                .map_or_else(|| path.to_string(), str::to_owned);
            errs.push(format!("manifest: {path} bytes/sha256 mismatch"));
        }
    }
    Ok(())
}

fn os_error(e: &io::Error) -> &'static str {
    match e.kind() {
        ErrorKind::NotFound => "FileNotFoundError",
        ErrorKind::PermissionDenied => "PermissionError",
        ErrorKind::IsADirectory => "IsADirectoryError",
        ErrorKind::NotADirectory => "NotADirectoryError",
        // A NUL in the name.
        ErrorKind::InvalidInput => "ValueError",
        _ => "OSError",
    }
}

#[cfg(test)]
mod tests {
    use super::super::unit_files::planted::shipped;
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::{Duration, SystemTime};

    /// A change to the second of two equal trees; a file written keeps its time.
    enum Change {
        Put(&'static str, &'static str),
        Gone(&'static str),
        Mode(&'static str, u32),
        Later(&'static str),
        Link(&'static str, &'static str),
    }
    use Change::*;

    fn put(root: &Path, name: &str, text: &str, seconds: u64) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(seconds);
        fs::File::options()
            .write(true)
            .open(path)
            .and_then(|f| f.set_modified(time))
            .unwrap();
    }

    const TIME: u64 = 1_700_000_000;
    const TREE: [(&str, &str); 5] = [
        ("etc.d", "same"),
        ("etc/x", "same"),
        ("usr/bin/a", "x"),
        ("usr/bin/z", "y"),
        ("var/log/b.log", "A"),
    ];
    /// No settings file at all: nothing is ignored.
    const NONE: &str = "";
    const UNTIMED: &str = "[repro_gate]\ncompare_mtime = false\n";
    const SAME: &str = "reproducible: the two trees are identical";

    #[test]
    fn the_first_divergent_path_is_named_with_what_differs() {
        let policy = shipped().join(support::SSOT);
        let ssot = support::toml_file(&policy).unwrap();
        let ours = fs::read_to_string(policy).unwrap();
        type Case<'a> = (&'a str, &'a str, &'a [Change], &'a str);
        let rows: &[Case] = &[
            ("equal trees", NONE, &[], SAME),
            (
                "declared varying path",
                &ours,
                &[Put("var/log/b.log", "B")],
                SAME,
            ),
            (
                "the same path undeclared",
                NONE,
                &[Put("var/log/b.log", "B")],
                "var/log/b.log (differs in content)",
            ),
            (
                "a build stamp",
                &ours,
                &[Put("usr/bin/stamp", "now")],
                "usr/bin/stamp (only in second build)",
            ),
            (
                "two changes",
                &ours,
                &[Put("usr/bin/z", "changed"), Put("usr/bin/a", "changed")],
                "usr/bin/a (differs in content)",
            ),
            (
                "time alone",
                &ours,
                &[Later("usr/bin/a")],
                "usr/bin/a (differs in mtime)",
            ),
            (
                "time alone, not compared",
                UNTIMED,
                &[Later("usr/bin/a")],
                SAME,
            ),
            (
                "a new directory",
                NONE,
                &[Put("srv/log/z", "")],
                "srv (only in second build)",
            ),
            (
                "its parent ignored",
                "[repro_gate]\nignore = ['srv']\n",
                &[Put("srv/log/z", "")],
                "srv/log (only in second build)",
            ),
            (
                "all of it ignored",
                "[repro_gate]\nignore = ['srv*']\n",
                &[Put("srv/log/z", "")],
                SAME,
            ),
            // `etc.d` sorts before `etc/x` as a string.
            (
                "content and mode",
                NONE,
                &[
                    Put("etc/x", "other"),
                    Put("etc.d", "other"),
                    Mode("etc.d", 0o600),
                ],
                "etc.d (differs in content/mode)",
            ),
            (
                "a file gone",
                NONE,
                &[Put("etc/x", "other"), Gone("etc.d")],
                "etc.d (only in first build)",
            ),
            (
                "a link's target",
                UNTIMED,
                &[Gone("etc/link"), Link("etc/link", "y")],
                "etc/link (differs in content)",
            ),
            (
                "a file turned link",
                UNTIMED,
                &[Gone("etc/x"), Link("etc/x", "same")],
                "etc/x (differs in type/content/mode)",
            ),
        ];
        let mut failed = Vec::new();
        for (case, toml, changes, want) in rows {
            let tmp = tempfile::tempdir().unwrap();
            let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
            for (name, text) in TREE {
                put(&a, name, text, TIME);
                put(&b, name, text, TIME);
                fs::set_permissions(a.join(name), fs::Permissions::from_mode(0o644)).unwrap();
                fs::set_permissions(b.join(name), fs::Permissions::from_mode(0o644)).unwrap();
            }
            symlink("x", a.join("etc/link")).unwrap();
            // One inode, so the two links share their time.
            fs::hard_link(a.join("etc/link"), b.join("etc/link")).unwrap();
            for change in *changes {
                match change {
                    Put(name, text) => put(&b, name, text, TIME),
                    Gone(name) => fs::remove_file(b.join(name)).unwrap(),
                    Mode(name, mode) => {
                        fs::set_permissions(b.join(name), fs::Permissions::from_mode(*mode))
                            .unwrap();
                    }
                    Later(name) => put(
                        &b,
                        name,
                        &fs::read_to_string(b.join(name)).unwrap(),
                        TIME + 1,
                    ),
                    Link(name, target) => symlink(target, b.join(name)).unwrap(),
                }
            }
            let mut argv = [&a, &b].map(|p| p.display().to_string()).to_vec();
            if !toml.is_empty() {
                put(tmp.path(), "mios.toml", toml, TIME);
                argv.extend([
                    "--toml".to_owned(),
                    tmp.path().join("mios.toml").display().to_string(),
                ]);
            }
            let want = if *want == SAME {
                (0, SAME.to_owned())
            } else {
                (1, format!("NOT REPRODUCIBLE: first divergent path: /{want}\n  help: a build phase embedded a timestamp, hostname, build path or random ordering here"))
            };
            let (got, code) = (compared(&argv), repro_compare(&argv));
            if got.as_ref() != Ok(&want) || code != want.0 {
                failed.push(format!("{case}: exit {code}, got {got:?}, want {want:?}"));
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        put(tmp.path(), "bad.toml", "[repro_gate]\nignore = 'x'\n", TIME);
        put(tmp.path(), "flat.toml", "repro_gate = 1\n", TIME);
        const USAGE: &str = "usage: mios-repro-compare.py ROOT_A ROOT_B [--toml FILE]";
        let refused: [(&str, &[&str], &str); 6] = [
            ("a root that is not there", &["@", "@/none"], USAGE),
            ("a root that is a file", &["@", "@/bad.toml"], USAGE),
            ("one root", &["@"], USAGE),
            ("--toml without a file", &["@", "@", "--toml"], USAGE),
            ("settings of another type", &["@", "@", "--toml", "@/bad.toml"], "mios-repro-compare.py: @/bad.toml: [repro_gate] needs ignore as a list of strings and compare_mtime as a boolean"),
            ("settings that are no table", &["@", "@", "--toml", "@/flat.toml"], "mios-repro-compare.py: @/flat.toml: [repro_gate] is not a table"),
        ];
        let root = tmp.path().display().to_string();
        for (case, argv, want) in refused {
            let argv: Vec<_> = argv.iter().map(|a| a.replace('@', &root)).collect();
            let (got, code) = (compared(&argv), repro_compare(&argv));
            if got != Err(want.replace('@', &root)) || code != 2 {
                failed.push(format!("{case}: exit {code}, got {got:?}, want {want}"));
            }
        }

        for (pattern, name, want) in [
            ("run/*", "run/a/b", true),
            ("run/*", "run", false),
            ("a?c", "a/c", true),
            ("[!a-c]x", "dx", true),
            ("[!a-c]x", "bx", false),
            ("[]-]", "]", true),
            ("[z-a]", "m", false),
            ("a[b", "a[b", true),
        ] {
            let chars = |s: &str| s.chars().collect::<Vec<_>>();
            if fnmatch(&chars(pattern), &chars(name)) != want {
                failed.push(format!("pattern {pattern} on {name}: want {want}"));
            }
        }

        // Two whole image builds are too costly for every push.
        let triggers = support::strings(&ssot, "repro_gate.trigger");
        if !triggers.iter().any(|t| t == "schedule") || triggers.iter().any(|t| t == "push") {
            failed.push(format!(
                "[repro_gate].trigger: {triggers:?}, want schedule and no push"
            ));
        }
        for key in [
            "repro_gate.compare_tool",
            "artifacts.daily.ingest_validator",
        ] {
            let tool = support::at(&ssot, key).and_then(|v| v.as_str());
            let name = tool.and_then(|t| t.rsplit(['/', ' ']).next());
            if !TOOLS.iter().any(|(n, _)| Some(*n) == name) {
                failed.push(format!("[{key}] names {tool:?}, which is no program here"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }

    const SFT: &str =
        r#"{"messages":[{"role":"user","content":"q"},{"role":"assistant","content":"a"}]}"#;
    const DPO: &str = r#"{"input":{"messages":[{"role":"user","content":"q"}]},"preferred_output":[{"role":"assistant","content":"a","weight":1}],"non_preferred_output":[{"role":"assistant","content":"b","weight":1.0}]}"#;
    // sha256 of "x".
    const MANIFEST: &str = r#"{"files":[{"name":"d","path":"out/d","bytes":1,"sha256":"2d711642b726b04401627ca9fbac32f5c8530fb1903cc4db02258717921a4881"}]}"#;

    #[test]
    fn only_a_sound_bundle_is_accepted() {
        const MISMATCH: &str = "manifest: out/d bytes/sha256 mismatch";
        const NOT_ONE: &str = "each dpo output must be one non-empty assistant message";
        const NO_TURN: &str =
            "sft record must be exactly {messages} ending in a non-empty assistant turn";
        const DPO_KEYS: &str =
            "dpo record keys must be exactly input/preferred_output/non_preferred_output";
        let lines = |all: &[&str]| all.join("\n");
        let numbered = |file: &str, from: usize, all: &[&str]| -> Vec<String> {
            let all = all.iter().enumerate();
            all.map(|(i, e)| format!("{file}:{}: {e}", i + from))
                .collect()
        };
        type Case<'a> = (&'a str, &'a [(&'a str, String)], Vec<String>);
        let rows: &[Case] = &[
            ("sound bundle", &[], vec![]),
            (
                "sft lines",
                &[(
                    "sft.jsonl",
                    lines(&[
                        SFT,
                        "",
                        "{",
                        "5",
                        r#"{"messages":[{"role":"user","content":"q"}]}"#,
                        r#"{"messages":[{"role":"tool"},{"role":"assistant","content":"a"}]}"#,
                        r#"{"messages":[{"role":"assistant","content":" "}]}"#,
                        r#"{"messages":[]}"#,
                        r#"{"messages":"q"}"#,
                        r#"{"messages":[{"role":"assistant","content":"a"}],"more":1}"#,
                    ]),
                )],
                numbered(
                    "sft.jsonl",
                    2,
                    &[
                        "unparseable (JSONDecodeError)",
                        "unparseable (TypeError)",
                        NO_TURN,
                        "sft record has an unknown role",
                        NO_TURN,
                        NO_TURN,
                        "unparseable (AttributeError)",
                        NO_TURN,
                    ],
                ),
            ),
            (
                "dpo lines",
                &[(
                    "dpo.jsonl",
                    lines(&[
                        r#"{"prompt":"q"}"#,
                        r#"{"prompt":"q","chosen":"a","rejected":"b"}"#,
                        &DPO.replace("\"user\"", "\"assistant\""),
                        &DPO.replace("\"b\"", "\" \""),
                        &DPO.replace("\"b\"", "\"a\""),
                        &DPO.replace(r#"[{"role":"user","content":"q"}]"#, "[]"),
                        &DPO.replace(r#"[{"role":"assistant","content":"a","weight":1}]"#, "[]"),
                    ]),
                )],
                numbered(
                    "dpo.jsonl",
                    1,
                    &[
                        DPO_KEYS,
                        DPO_KEYS,
                        "dpo input.messages must end with a user turn",
                        NOT_ONE,
                        "dpo preferred and non-preferred are identical",
                        "dpo input.messages must end with a user turn",
                        NOT_ONE,
                    ],
                ),
            ),
            (
                "a listed file changed",
                &[("d", "y".into())],
                vec![MISMATCH.into()],
            ),
            (
                "another hash listed",
                &[("manifest.json", MANIFEST.replace("2d71", "0000"))],
                vec![MISMATCH.into()],
            ),
            (
                "another size listed",
                &[(
                    "manifest.json",
                    MANIFEST.replace("\"bytes\":1", "\"bytes\":2"),
                )],
                vec![MISMATCH.into()],
            ),
            (
                "a listed file absent",
                &[("manifest.json", MANIFEST.replace("\"d\"", "\"e\""))],
                vec!["manifest.json: unusable (FileNotFoundError)".into()],
            ),
            (
                "manifest without sizes",
                &[("manifest.json", MANIFEST.replace("\"bytes\"", "\"size\""))],
                vec!["manifest.json: unusable (KeyError)".into()],
            ),
            (
                "manifest that is no JSON",
                &[("manifest.json", "{".into())],
                vec!["manifest.json: unusable (JSONDecodeError)".into()],
            ),
        ];
        let tmp = tempfile::tempdir().unwrap();
        let mut failed = Vec::new();
        let mut judge = |case: &str, bundle: &Path, mut want: Vec<String>| {
            let code = i32::from(!want.is_empty());
            let verdict = ["VERDICT: ACCEPTED", "VERDICT: REJECTED"][usize::from(!want.is_empty())];
            want.push(verdict.to_owned());
            let got = judged(bundle);
            let exit = artifact_ingest(&[bundle.display().to_string()]);
            if got != Ok((code, want.join("\n"))) || exit != code {
                failed.push(format!(
                    "{case}: exit {exit}, got {got:#?}, want {code} {want:#?}"
                ));
            }
        };
        for (case, changes, want) in rows {
            let bundle = tmp.path().join(case);
            for (name, text) in [
                ("sft.jsonl", SFT),
                ("dpo.jsonl", DPO),
                ("manifest.json", MANIFEST),
                ("d", "x"),
            ] {
                put(&bundle, name, text, TIME);
            }
            for (name, text) in *changes {
                put(&bundle, name, text, TIME);
            }
            judge(case, &bundle, want.clone());
        }
        let absent = [
            "sft.jsonl: missing or empty",
            "dpo.jsonl: missing or empty",
            "manifest.json: unusable (FileNotFoundError)",
        ];
        judge(
            "no bundle",
            &tmp.path().join("none"),
            absent.map(str::to_owned).to_vec(),
        );
        for argv in [&[][..], &["a".to_owned(), "b".to_owned()]] {
            if artifact_ingest(argv) != 2 {
                failed.push(format!("{argv:?}: not refused as bad usage"));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
