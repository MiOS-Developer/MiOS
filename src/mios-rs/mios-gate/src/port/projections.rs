// AI-hint: Law 8 projection registry check: every registered generator and gate function exists, and each row's rendered output passes the validator its consumer runs.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh
use super::support::{at, repr, repr_list, repr_str, ssot, strings, text, tool_present, under};
use super::support::{Check, Ctx, SSOT};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

pub const CHECKS: &[super::Named] = &[("projection-registry", projection_registry)];
pub const TOOLS: &[super::Tool] = &[];

const DRIFT: &str = "automation/98-drift-checks.sh";
const EXEC_TIMEOUT_S: u64 = 120;

fn projection_registry(ctx: &Ctx) -> Check {
    let root = &ctx.root;
    if !(root.join(SSOT).is_file() && root.join(DRIFT).is_file()) {
        return Check::cannot_run(
            "check_projection_registry: a required SSOT file is missing, so nothing was compared",
        );
    }
    let (gate, policy) = match (text(&root.join(DRIFT)), ssot(root)) {
        (Ok(gate), Ok(policy)) => (format!("\n{gate}"), policy),
        (Err(e), _) | (_, Err(e)) => return Check::cannot_run(e),
    };
    let registry = at(&policy, "laws.projection_registry");
    let rows = registry
        .and_then(|r| r.get("surfaces")?.as_array())
        .filter(|rows| !rows.is_empty());
    let (Some(registry), Some(rows)) = (registry, rows) else {
        return Check::cannot_run("[laws.projection_registry].surfaces is absent or empty");
    };

    let mut findings = Vec::new();
    for row in rows {
        let (generator, check) = (field(row, "generator"), field(row, "check"));
        if !generator.is_empty() && !tool_present(root, &root.join(&generator)) {
            findings.push(format!(
                "Projection generator '{generator}' missing from disk"
            ));
        }
        let defined = |(at, name): (usize, &str)| {
            let rest = gate[at + name.len()..].trim_start();
            rest.starts_with("()")
        };
        if !check.is_empty() && !gate.match_indices(&format!("\n{check}")).any(defined) {
            findings.push(format!(
                "Projection check function '{check}' missing from 98-drift-checks.sh"
            ));
        }
    }
    let mut notes = Vec::new();
    consumers(root, registry, rows, &mut findings, &mut notes);
    Check {
        notes,
        ..Check::of(findings, format!("{} registered projections", rows.len()))
    }
}

/// A row's key as text; a value of the wrong type stays visible instead of reading as unset.
fn field(row: &toml::Value, key: &str) -> String {
    let value = row.get(key);
    value.map_or_else(String::new, |v| {
        v.as_str().map_or_else(|| repr(v), str::to_owned)
    })
}

/// Runs the validator each row names on that row's rendered output.
fn consumers(
    root: &Path,
    registry: &toml::Value,
    rows: &[toml::Value],
    findings: &mut Vec<String>,
    notes: &mut Vec<String>,
) {
    let key_of = |row| format!("{}::{}", field(row, "generator"), field(row, "check"));
    let exempt: BTreeSet<_> = strings(registry, "consumer_exempt").into_iter().collect();
    match at(registry, "max_consumer_exempt").and_then(toml::Value::as_integer) {
        None => findings.push("[laws.projection_registry].max_consumer_exempt is absent".into()),
        Some(max) if exempt.len() as i64 > max => findings.push(format!(
            "{} consumer-exempt row(s) against a ceiling of {max} -- the list only shrinks",
            exempt.len()
        )),
        Some(_) => {}
    }
    for row in rows {
        let (key, name) = (key_of(row), field(row, "consumer"));
        if name.is_empty() {
            if !exempt.contains(&key) {
                findings.push(format!(
                    "consumer: row '{key}' names no `consumer` and is not in consumer_exempt"
                ));
            }
            continue;
        }
        let mut twins = rows.iter().filter(|r| key_of(r) == key);
        if exempt.contains(&key) && twins.all(|r| !field(r, "consumer").is_empty()) {
            findings.push(format!(
                "consumer: row '{key}' declares a consumer but is still in consumer_exempt -- drop it"
            ));
        }
        let Some(spec) = registry.get("consumers").and_then(|c| c.get(&name)) else {
            findings.push(format!("consumer: row '{key}' names consumer '{name}', which is not in [laws.projection_registry.consumers]"));
            continue;
        };
        let patterns = strings(row, "consumer_paths");
        if patterns.is_empty() {
            findings.push(format!(
                "consumer: row '{key}' (consumer '{name}') lists no consumer_paths"
            ));
        }
        let declared_empty = field(spec, "kind") == "empty-set";
        for pattern in patterns {
            let files = match files(root, &pattern) {
                Ok(files) => files,
                Err(e) => {
                    findings.push(format!(
                        "consumer: row '{key}' path '{pattern}' could not be read: {e}"
                    ));
                    continue;
                }
            };
            if declared_empty {
                findings.extend(files.iter().map(|f| format!("consumer: row '{key}' is declared empty but {} exists -- name the consumer that reads it", under(f, root))));
                continue;
            }
            if files.is_empty() {
                findings.push(format!(
                    "consumer: row '{key}' path '{pattern}' matches nothing on disk"
                ));
            }
            for file in files {
                match validate(root, spec, &file) {
                    Ok(None) => {}
                    Ok(Some(skipped)) => {
                        notes.push(format!(
                            "note: consumer '{name}' skipped for row '{key}': {skipped}"
                        ));
                        break;
                    }
                    Err(e) => {
                        findings.push(format!("consumer '{name}' rejected row '{key}' output {e}"))
                    }
                }
            }
        }
    }
}

/// What `pattern` matches below `root`, in path order, as Python's `glob.glob` reads it: `**` is
/// `*`, and only a pattern that starts with a dot matches a dotfile.
fn files(root: &Path, pattern: &str) -> Result<Vec<PathBuf>, String> {
    use std::io::ErrorKind::{NotADirectory, NotFound};
    let top = if pattern.starts_with('/') {
        Path::new("/")
    } else {
        root
    };
    let mut hits = vec![top.to_owned()];
    for part in pattern.split('/').filter(|p| !p.is_empty()) {
        if !part.contains(['*', '?', '[']) {
            hits.iter_mut().for_each(|p| p.push(part));
            continue;
        }
        let wanted = glob::Pattern::new(&part.replace("**", "*")).map_err(|e| e.to_string())?;
        let mut found = Vec::new();
        for dir in hits {
            let entries = match std::fs::read_dir(&dir) {
                Err(e) if matches!(e.kind(), NotFound | NotADirectory) => continue,
                entries => entries.map_err(|e| format!("{}: {e}", dir.display()))?,
            };
            for entry in entries {
                let name = entry.map_err(|e| e.to_string())?.file_name();
                let text = name.to_string_lossy();
                if (part.starts_with('.') || !text.starts_with('.')) && wanted.matches(&text) {
                    found.push(dir.join(&name));
                }
            }
        }
        hits = found;
    }
    hits.retain(|p| p.exists());
    hits.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    Ok(hits)
}

/// One consumer on one path: accepted, skipped with the reason, or rejected.
fn validate(root: &Path, spec: &toml::Value, path: &Path) -> Result<Option<String>, String> {
    let rel = under(path, root);
    let kind = field(spec, "kind");
    if kind == "exec" {
        return run(spec, path, &rel);
    }
    let within = |e: String| format!("{rel}: {e}");
    let content = || {
        let bytes =
            std::fs::read(path).map_err(|e| within(os_error(&e, &path.to_string_lossy())))?;
        String::from_utf8(bytes).map_err(|e| within(format!("UnicodeDecodeError: {e}")))
    };
    let json = |s: &str| {
        serde_json::from_str::<Value>(s).map_err(|e| within(format!("JSONDecodeError: {e}")))
    };
    let document = || {
        let content = content()?;
        json(content.strip_prefix('\u{feff}').unwrap_or(&content))
    };
    match kind.as_str() {
        "parse-json" => {
            document()?;
        }
        "parse-toml" => {
            let content = content()?;
            if content.starts_with('\u{feff}') {
                return Err(within(
                    "TOMLDecodeError: byte order mark (at line 1)".into(),
                ));
            }
            content.parse::<toml::Table>().map_err(|e| {
                let before = &content[..e.span().map_or(0, |s| s.start)];
                let why = Some(e.message()).filter(|m| !m.is_empty());
                within(format!(
                    "TOMLDecodeError: {} (at line {})",
                    why.unwrap_or("invalid syntax").replace('\n', "; "),
                    before.matches('\n').count() + 1
                ))
            })?;
        }
        "json-enum" => {
            let document = document()?;
            let skip = strings(spec, "skip");
            let mut bad = Vec::new();
            let enums = at(spec, "enums").and_then(toml::Value::as_table);
            for (key, allowed) in enums.into_iter().flatten() {
                let allowed = allowed.as_array().into_iter().flatten();
                let allowed = allowed
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect();
                enum_walk(&document, key, &allowed, &skip, &mut bad);
            }
            if !bad.is_empty() {
                let bad: Vec<_> = bad.into_iter().map(within).collect();
                return Err(bad.join("; "));
            }
        }
        "parse-yaml" => {
            let documents = yaml(&content()?).map_err(|e| within(format!("YAMLError: {e}")))?;
            if documents.is_empty() {
                return Err(within("no YAML document".into()));
            }
            let require = strings(spec, "require");
            for (i, document) in documents.iter().enumerate() {
                let empty = |k: &&String| match document.get(k.as_str()) {
                    None | Some(Value::Null | Value::Bool(false)) => true,
                    Some(value) => value == "",
                };
                let missing: Vec<_> = require.iter().filter(empty).cloned().collect();
                if !missing.is_empty() {
                    let missing = missing.join(", ");
                    return Err(within(format!("document {} has no {missing}", i + 1)));
                }
            }
        }
        "parse-ini" => {
            let unique = at(spec, "unique").and_then(toml::Value::as_bool);
            ini(&content()?, unique.unwrap_or(false)).map_err(within)?;
        }
        "html-json-block" => {
            let html = content()?;
            let mut blocks = 0;
            for pattern in [
                r#"(?s)<script type="application/json"[^>]*>(.*?)</script>"#,
                r"(?s)<script[^>]*\bdata-ssot\b[^>]*>\s*window\.\w+\s*=\s*(.*?);\s*</script>",
            ] {
                for block in regex(pattern)?.captures_iter(&html) {
                    json(&block[1])?;
                    blocks += 1;
                }
            }
            if blocks == 0 {
                return Err(within(
                    "no JSON data block (application/json or data-ssot)".into(),
                ));
            }
        }
        _ => {
            return Err(format!(
                "consumer kind {} is not implemented",
                repr_str(&kind)
            ))
        }
    }
    Ok(None)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Text as Python's text mode reads it: every line end is a newline.
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Python's `str.isspace`, which counts the ASCII separators too.
fn space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// An OS error in the words of Python's `OSError`.
fn os_error(e: &std::io::Error, path: &str) -> String {
    let class = match e.kind() {
        std::io::ErrorKind::NotFound => "FileNotFoundError",
        std::io::ErrorKind::PermissionDenied => "PermissionError",
        std::io::ErrorKind::IsADirectory => "IsADirectoryError",
        _ => "OSError",
    };
    let Some(code) = e.raw_os_error() else {
        return format!("{class}: {e}");
    };
    let message = e.to_string().replace(&format!(" (os error {code})"), "");
    format!("{class}: [Errno {code}] {message}: {}", repr_str(path))
}

fn enum_walk(
    node: &Value,
    key: &str,
    allowed: &BTreeSet<String>,
    skip: &[String],
    bad: &mut Vec<String>,
) {
    match node {
        Value::Object(map) => {
            if let Some(Value::String(v)) = map.get(key) {
                if !allowed.contains(v) {
                    let allowed: Vec<_> = allowed.iter().collect();
                    let (v, allowed) = (repr_str(v), repr_list(&allowed));
                    bad.push(format!("{key}={v} is not one of {allowed}"));
                }
            }
            for (_, child) in map.iter().filter(|(k, _)| !skip.contains(k)) {
                enum_walk(child, key, allowed, skip, bad);
            }
        }
        Value::Array(items) => {
            for child in items {
                enum_walk(child, key, allowed, skip, bad);
            }
        }
        _ => {}
    }
}

/// Runs the consumer's own program on `path`.
fn run(spec: &toml::Value, path: &Path, rel: &str) -> Result<Option<String>, String> {
    let within = |e: String| format!("{rel}: {e}");
    let file = path.to_string_lossy();
    let fill = |s: &str| s.replace("{file}", &file).replace("{dir}", &file);
    let argv = strings(spec, "argv");
    let installed = |program: &String| {
        let on_path = |dir: PathBuf| {
            let found = dir.join(program).metadata();
            found.is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let path = std::env::var_os("PATH").unwrap_or_default();
        Path::new(program).exists() || std::env::split_paths(&path).any(on_path)
    };
    let Some(program) = argv.first().filter(|p| installed(p)) else {
        let program = repr_list(&argv[..argv.len().min(1)]);
        return Ok(Some(format!("validator {program} is not installed")));
    };
    // A validator older than the image's own refuses what it does not know yet: that says nothing of the file.
    if let Some(least) = at(spec, "min_major").and_then(toml::Value::as_integer) {
        let asked = Command::new(program)
            .arg(field(spec, "version_arg"))
            .output();
        let asked = asked.map_err(|e| within(os_error(&e, program)))?;
        let said = String::from_utf8_lossy(&asked.stdout);
        let major = regex("[0-9]+")?
            .find(&said)
            .and_then(|n| n.as_str().parse().ok());
        if major.is_some_and(|major: i64| major < least) {
            return Ok(Some(format!("validator {program} is older than {least}")));
        }
    }
    let argv: Vec<_> = argv.iter().map(|a| fill(a)).collect();
    let env = at(spec, "env").and_then(toml::Value::as_table);
    let env = env.into_iter().flatten();
    let env = env.filter_map(|(k, v)| v.as_str().map(|v| (k, fill(v))));

    // Files, not pipes: a validator that outruns a pipe buffer cannot block the wait below.
    let capture = || {
        let file = tempfile::NamedTempFile::new()?;
        let writer = file.reopen()?;
        Ok((file, writer))
    };
    let io = |e: std::io::Error| within(os_error(&e, program));
    let ((stdout, out), (stderr, err)) = (capture().map_err(io)?, capture().map_err(io)?);
    let mut child = Command::new(&argv[0])
        .args(&argv[1..])
        .envs(env)
        .stdout(out)
        .stderr(err)
        .spawn()
        .map_err(io)?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(io)? {
            break status;
        }
        if started.elapsed() >= Duration::from_secs(EXEC_TIMEOUT_S) {
            child.kill().and_then(|()| child.wait()).map_err(io)?;
            return Err(within(format!(
                "TimeoutExpired: Command '{}' timed out after {EXEC_TIMEOUT_S} seconds",
                repr_list(&argv)
            )));
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let read = |file: &Path| {
        String::from_utf8(std::fs::read(file).map_err(io)?)
            .map(|text| newlines(&text))
            .map_err(|e| within(format!("UnicodeDecodeError: {e}")))
    };
    let (stdout, stderr) = (read(stdout.path())?, read(stderr.path())?);
    if status.success() {
        return Ok(None);
    }
    let output = if stderr.is_empty() { stdout } else { stderr };
    let lines: Vec<_> = output.trim().lines().collect();
    let code = status.code().or(status.signal().map(|s| -s)).unwrap_or(-1);
    Err(within(format!(
        "{} exit {code}: {}",
        argv[0],
        lines[lines.len().saturating_sub(3)..].join(" | ")
    )))
}

/// The first syntax error of a section/key=value file (wsl.conf, systemd units). Comments start
/// with # or ;, a trailing backslash continues a value. `unique` also rejects a repeated section
/// or key, which systemd allows and wsl.conf does not.
fn ini(content: &str, unique: bool) -> Result<(), String> {
    let content = newlines(content);
    let mut section = "";
    let mut seen = HashSet::new();
    let mut continued = false;
    for (n, line) in content.split('\n').enumerate() {
        let (n, line) = (n + 1, line.trim_matches(space));
        if continued {
            continued = line.ends_with('\\');
            continue;
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if let Some(header) = line.strip_prefix('[') {
            section = header
                .strip_suffix(']')
                .filter(|s| !s.trim_matches(space).is_empty() && !s.contains(['[', ']']))
                .ok_or_else(|| format!("line {n}: malformed section header {}", repr_str(line)))?;
            if !seen.insert(("", section)) && unique {
                return Err(format!("line {n}: section [{section}] is repeated"));
            }
            continue;
        }
        let key = line.split_once('=').map(|(key, _)| key.trim_matches(space));
        let Some(key) = key.filter(|k| !k.is_empty() && !k.contains(space)) else {
            let line = repr_str(line);
            return Err(format!(
                "line {n}: neither a section, a comment nor key=value: {line}"
            ));
        };
        if section.is_empty() {
            let key = repr_str(key);
            return Err(format!("line {n}: {key} is assigned before any [section]"));
        }
        if !seen.insert((section, key)) && unique {
            let key = repr_str(key);
            return Err(format!("line {n}: {key} is repeated in [{section}]"));
        }
        continued = line.ends_with('\\');
    }
    Ok(())
}

/// The non-empty documents of a YAML file, in the forms the generators write: block mappings and
/// sequences, one-line scalars, one-line flow collections without nesting, and literal or folded
/// blocks. Anything else (anchors, tags, scalars over several lines) is an error, never a guess.
/// A scalar YAML reads as false or zero, and an empty collection, is `false`.
fn yaml(content: &str) -> Result<Vec<Value>, String> {
    let content = newlines(content);
    let unprintable =
        regex("[^\t\n -~\u{a0}-\u{2027}\u{202a}-\u{fefe}\u{ff00}-\u{fffd}\u{10000}-\u{10ffff}]")?;
    if let Some(at) = unprintable.find(&content) {
        let n = content[..at.start()].matches('\n').count() + 1;
        return Err(format!("line {n}: unprintable character"));
    }
    let quoted = r#"(?:'(?:[^']|'')*'|"(?:[^"\\]|\\(?:[0abt\tnvfre "/\\N_LP]|x[[:xdigit:]]{2}|u[[:xdigit:]]{4}|U00(?:0[[:xdigit:]]|10)[[:xdigit:]]{4}))*")"#;
    let item = format!(r#"(?:{quoted}|[A-Za-z_./][^\[\]{{}},:#?\t'"]*|[0-9]+) *"#);
    let pair = format!("{item}: +{item}");
    let indented = |line| {
        let body = str::trim_start_matches(line, ' ');
        (line.len() - body.len(), body.trim_end_matches(' '))
    };
    let mut reader = Yaml {
        lines: content.split('\n').map(indented).collect(),
        pos: 0,
        quoted: regex(&format!("^{quoted}"))?,
        flow: regex(&format!(
            r"^(?:\[ *(?:{item}(?:, *{item})*(?:, *)?)?\]|\{{ *(?:{pair}(?:, *{pair})*(?:, *)?)?\}})$"
        ))?,
        block: regex(r"^[|>](?:([1-9])[+-]?|[+-]?)(?: +#.*)?$")?,
        plain: regex(r#"^(?:[^\s\-?:,\[\]{}#&*!|>'"%@`]|[-?:]\S)[^\t]*$"#)?,
        refused: regex(r"^(?:=|<<|[-+]?0[bx]_+|[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}.*)$")?,
        date: regex(r"^[1-9][0-9]{3}-(?:0[1-9]|1[0-2])-(?:0[1-9]|1[0-9]|2[0-8])$")?,
        falsy: regex(
            r"^(?:no|No|NO|false|False|FALSE|off|Off|OFF|[-+]?(?:0[bx])?[0_]*\.?[0_]*(?:[eE][-+][0-9]+)?|[-+]?0[0_]*(?::00?)+\.[0_]*)$",
        )?,
    };
    let mut documents = Vec::new();
    let read = (|| {
        while reader.pos < reader.lines.len() {
            let document = reader.node(0)?;
            if !document.is_null() {
                documents.push(document);
            }
            if reader.peek().is_some() {
                return Err("unexpected content or indentation");
            }
            if let Some((_, marker)) = reader.lines.get(reader.pos) {
                if !comment_only(marker.strip_prefix("---").unwrap_or(marker)) {
                    return Err("unsupported document marker");
                }
                reader.pos += 1;
            }
        }
        Ok(())
    })();
    read.map_err(|e| format!("line {}: {e}", reader.pos + 1))?;
    Ok(documents)
}

/// Whether nothing but a comment follows.
fn comment_only(rest: &str) -> bool {
    let text = rest.trim_start_matches(' ');
    text.is_empty() || text.starts_with('#') && text.len() < rest.len()
}

struct Yaml<'a> {
    /// Indentation and text of each line.
    lines: Vec<(usize, &'a str)>,
    pos: usize,
    quoted: Regex,
    flow: Regex,
    block: Regex,
    plain: Regex,
    /// Plain scalars whose implicit type may not construct (a date, an empty number, a merge key).
    refused: Regex,
    /// Dates among those that exist in every year and month.
    date: Regex,
    falsy: Regex,
}

impl<'a> Yaml<'a> {
    /// The next line with content in this document, passing over blank and comment lines.
    fn peek(&mut self) -> Option<(usize, &'a str)> {
        while let Some(&(indent, line)) = self.lines.get(self.pos) {
            if indent == 0 && (line.starts_with("---") || line.starts_with("...")) {
                return None;
            }
            if !line.is_empty() && !line.starts_with('#') {
                return Some((indent, line));
            }
            self.pos += 1;
        }
        None
    }

    /// The node starting on the next line when it is indented by at least `min`, else null.
    fn node(&mut self, min: usize) -> Result<Value, &'static str> {
        match self.peek() {
            Some((indent, line)) if indent >= min => {
                if dash(line).is_some() {
                    self.sequence(indent)
                } else if self.key(line).is_some() {
                    self.mapping(indent)
                } else {
                    self.scalar(line, min)
                }
            }
            _ => Ok(Value::Null),
        }
    }

    fn sequence(&mut self, indent: usize) -> Result<Value, &'static str> {
        let mut items = Vec::new();
        while let Some((at, line)) = self.peek() {
            let Some(rest) = dash(line).filter(|_| at == indent) else {
                break;
            };
            // The item starts on this line, indented by what precedes it.
            self.lines[self.pos] = (indent + line.len() - rest.len(), rest);
            items.push(self.node(indent + 1)?);
        }
        Ok(Value::Array(items))
    }

    fn mapping(&mut self, indent: usize) -> Result<Value, &'static str> {
        let mut map = serde_json::Map::new();
        while let Some((at, line)) = self.peek() {
            if at != indent || dash(line).is_some() {
                break;
            }
            let (key, rest) = self.key(line).ok_or("expected `key: value`")?;
            let value = if comment_only(rest) {
                self.pos += 1;
                match self.peek() {
                    Some((at, line)) if at == indent && dash(line).is_some() => {
                        self.sequence(indent)?
                    }
                    _ => self.node(indent + 1)?,
                }
            } else {
                self.scalar(rest.trim_start_matches(' '), indent + 1)?
            };
            map.insert(key.to_owned(), value);
        }
        Ok(Value::Object(map))
    }

    /// `key: rest` when `line` is a mapping entry.
    fn key(&self, line: &'a str) -> Option<(&'a str, &'a str)> {
        let (key, rest) = match self.quoted.find(line) {
            Some(m) => {
                let rest = line[m.end()..].trim_start_matches(' ').strip_prefix(':')?;
                (&line[1..m.end() - 1], rest)
            }
            None => {
                let end = line.find(": ").or(line.strip_suffix(':').map(str::len))?;
                let key = line[..end].trim_end_matches(' ');
                if !self.plain.is_match(key) || key.contains(" #") {
                    return None;
                }
                (key, &line[end + 1..])
            }
        };
        let known = !self.refused.is_match(key) && (rest.is_empty() || rest.starts_with(' '));
        known.then_some((key, rest))
    }

    /// The scalar or flow collection `text` on the current line; a block scalar's lines are
    /// indented by at least `min`.
    fn scalar(&mut self, text: &str, min: usize) -> Result<Value, &'static str> {
        if let Some(m) = self.quoted.find(text) {
            if !comment_only(&text[m.end()..]) {
                return Err("unexpected text after a quoted scalar");
            }
            self.pos += 1;
            return Ok(text[1..m.end() - 1].into());
        }
        if let Some(header) = self.block.captures(text) {
            self.pos += 1;
            let deeper = header.get(1).and_then(|d| d.as_str().parse().ok());
            return Ok(self.block_scalar(min.max(1), deeper));
        }
        let text = text
            .split(" #")
            .next()
            .unwrap_or(text)
            .trim_end_matches(' ');
        if self.flow.is_match(text) {
            self.pos += 1;
            return Ok((!text[1..text.len() - 1].trim().is_empty()).into());
        }
        if !self.plain.is_match(text)
            || text.contains(": ")
            || text.ends_with(':')
            || self.refused.is_match(text) && !self.date.is_match(text)
        {
            return Err("unsupported or malformed value");
        }
        self.pos += 1;
        Ok(match text {
            "~" | "null" | "Null" | "NULL" => Value::Null,
            _ if self.falsy.is_match(text) => Value::Bool(false),
            _ => text.into(),
        })
    }

    /// The lines of a block scalar, `deeper` being its header's indentation indicator.
    fn block_scalar(&mut self, min: usize, deeper: Option<usize>) -> Value {
        let rest = &self.lines[self.pos..];
        let first = rest.iter().position(|(_, line)| !line.is_empty());
        let head = &rest[..first.map_or(rest.len(), |i| i + 1)];
        let indent = deeper.map_or_else(
            || head.iter().map(|l| l.0).fold(min, usize::max),
            |deeper| min + deeper - 1,
        );
        let body = rest
            .iter()
            .take_while(|(at, line)| *at >= indent || line.is_empty());
        let filled = first.is_some_and(|i| rest[i].0 >= indent);
        self.pos += body.count();
        filled.into()
    }
}

/// What follows a sequence entry's dash.
fn dash(line: &str) -> Option<&str> {
    let rest = line.strip_prefix('-')?;
    (rest.is_empty() || rest.starts_with(' ')).then(|| rest.trim_start_matches(' '))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::port::registrations::fixture::*;

    const ROWS: &str = r#"[laws.projection_registry]
max_consumer_exempt = 1
consumer_exempt = ["gen.rs::check_a"]
surfaces = [
  { generator = "gen.rs", check = "check_a" },
  { generator = "gen.rs", check = "check_b", consumer = "policy", consumer_paths = ["policy.json"] },
  { generator = "gen.rs", check = "check_c", consumer = "manifest", consumer_paths = ["k/*.yaml"] },
  { generator = "gen.rs", check = "check_d", consumer = "ini", consumer_paths = ["wsl.conf"] },
  { generator = "gen.rs", check = "check_e", consumer = "none", consumer_paths = ["empty/*"] },
  { generator = "gen.rs", check = "check_f", consumer = "page", consumer_paths = ["page.html"] },
  { generator = "gen.rs", check = "check_g", consumer = "grep", consumer_paths = ["page.html"] },
  { generator = "gen.rs", check = "check_h", consumer = "absent", consumer_paths = ["page.html"] },
  { generator = "gen.rs", check = "check_i", consumer = "json", consumer_paths = ["m.json"] },
  { generator = "gen.rs", check = "check_j", consumer = "toml", consumer_paths = ["m.toml"] },
]
[laws.projection_registry.consumers]
policy = { kind = "json-enum", enums = { type = ["reject", "accept"] }, skip = ["other"] }
manifest = { kind = "parse-yaml", require = ["kind", "metadata"] }
ini = { kind = "parse-ini", unique = true }
none = { kind = "empty-set" }
page = { kind = "html-json-block" }
grep = { kind = "exec", argv = ["sh", "-c", "grep -q ssot \"$PAGE\" || { echo no ssot >&2; exit 3; }"], env = { PAGE = "{file}" } }
absent = { kind = "exec", argv = ["no-such-validator", "{file}"] }
json = { kind = "parse-json" }
toml = { kind = "parse-toml" }
"#;
    const GATE: &str = "check_a() {\ncheck_b() {\ncheck_c() {\ncheck_d ()\ncheck_e() {\ncheck_f() {\ncheck_g() {\ncheck_h() {\ncheck_i() {\ncheck_j() {\n";
    const MANIFEST: &str = "# c\n---\nkind: List\nmetadata:\n  name: a\n  args:\n  - --x=1\n  - run: |\n      a: b\n\n       c\n";
    /// What a clean run says too: one validator is not installed.
    const NOTE: &str = "note: consumer 'absent' skipped for row 'gen.rs::check_h': validator ['no-such-validator'] is not installed";

    /// Name, the planted changes and what the check says before that note.
    type Row = (
        &'static str,
        &'static [Edit<'static>],
        &'static [&'static str],
    );

    const AS_NEW: Edit = Swap(
        SSOT,
        "argv = [\"sh\"",
        "version_arg = \"--version\", min_major = 2, argv = [\"bash\"",
    );
    const OLDER: &str =
        "note: consumer 'grep' skipped for row 'gen.rs::check_g': validator bash is older than 999";
    const REGISTRY: &[Row] = &[
        ("a clean tree", &[], &[]),
        (
            "a check the gate does not define",
            &[Swap(DRIFT, "check_e()", "check_e_2()")],
            &["Projection check function 'check_e' missing from 98-drift-checks.sh"],
        ),
        (
            "a generator that is gone",
            &[Swap(SSOT, "gen.rs\", check = \"check_c", "gone.rs\", check = \"check_c")],
            &["Projection generator 'gone.rs' missing from disk"],
        ),
        (
            "a policy value its consumer does not know",
            &[Put("policy.json", r#"{"a": [{"type": "allow"}], "type": "reject", "b": {"type": "x"}}"#)],
            &["consumer 'policy' rejected row 'gen.rs::check_b' output policy.json: type='allow' is not one of ['accept', 'reject']; policy.json: type='x' is not one of ['accept', 'reject']"],
        ),
        (
            "a manifest that does not say what it is",
            &[Put("k/b.yaml", "kind: \"\"\n"), Put("k/c.yaml", "kind: a\nmetadata: {a: b}\n---\n---\nkind: a\nmetadata: []\n")],
            &[
                "consumer 'manifest' rejected row 'gen.rs::check_c' output k/b.yaml: document 1 has no kind, metadata",
                "consumer 'manifest' rejected row 'gen.rs::check_c' output k/c.yaml: document 2 has no metadata",
            ],
        ),
        (
            "a manifest that is empty or no YAML",
            &[Put("k/b.yaml", "# only\n"), Put("k/c.yaml", "a: [b")],
            &[
                "consumer 'manifest' rejected row 'gen.rs::check_c' output k/b.yaml: no YAML document",
                "consumer 'manifest' rejected row 'gen.rs::check_c' output k/c.yaml: YAMLError: line 1: unsupported or malformed value",
            ],
        ),
        (
            "a stray line",
            &[Put("wsl.conf", "[boot]\nstray\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 2: neither a section, a comment nor key=value: 'stray'"],
        ),
        (
            "a key with a space",
            &[Put("wsl.conf", "[boot]\na b = 1\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 2: neither a section, a comment nor key=value: 'a b = 1'"],
        ),
        (
            "a key before any section",
            &[Put("wsl.conf", "; c\n\na = 1\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 3: 'a' is assigned before any [section]"],
        ),
        (
            "a malformed section",
            &[Put("wsl.conf", "[boot\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 1: malformed section header '[boot'"],
        ),
        (
            "a section without a name",
            &[Put("wsl.conf", "[ ]\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 1: malformed section header '[ ]'"],
        ),
        (
            "a repeated section",
            &[Put("wsl.conf", "[boot]\n[boot]\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 2: section [boot] is repeated"],
        ),
        (
            "a repeated key",
            &[Put("wsl.conf", "[boot]\na = 1\n[x]\na = 1\na = 2\n")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: line 5: 'a' is repeated in [x]"],
        ),
        (
            "a continued value, and repeats where they are allowed",
            &[
                Swap(SSOT, ", unique = true", ""),
                Put("wsl.conf", "[boot]\na = 1 \\\n  no key \\\n  nor here\na = 2\n[boot]\n"),
            ],
            &[],
        ),
        (
            "a file in a set declared empty",
            &[Put("empty/x", "")],
            &["consumer: row 'gen.rs::check_e' is declared empty but empty/x exists -- name the consumer that reads it"],
        ),
        (
            "a page without data",
            &[Put("page.html", "<html>ssot</html>")],
            &["consumer 'page' rejected row 'gen.rs::check_f' output page.html: no JSON data block (application/json or data-ssot)"],
        ),
        (
            "a page whose second block does not parse",
            &[Put("page.html", "<script type=\"application/json\" id=\"a\">{\"ssot\": 1}</script><script type=\"application/json\">{</script>")],
            &["consumer 'page' rejected row 'gen.rs::check_f' output page.html: JSONDecodeError: *"],
        ),
        (
            "output its consumer's program rejects",
            &[Put("page.html", "<script type=\"application/json\">1</script>")],
            &["consumer 'grep' rejected row 'gen.rs::check_g' output page.html: sh exit 3: no ssot"],
        ),
        (
            "a validator as new as the image's rejects the output",
            &[AS_NEW, Put("page.html", "<script type=\"application/json\">1</script>")],
            &["consumer 'grep' rejected row 'gen.rs::check_g' output page.html: bash exit 3: no ssot"],
        ),
        (
            "an older validator judges nothing, and the check says so",
            &[AS_NEW, Swap(SSOT, "min_major = 2", "min_major = 999"), Put("page.html", "<script type=\"application/json\">1</script>")],
            &[OLDER],
        ),
        (
            "broken JSON",
            &[Put("m.json", "{broken")],
            &["consumer 'json' rejected row 'gen.rs::check_i' output m.json: JSONDecodeError: *"],
        ),
        (
            "broken TOML",
            &[Put("m.toml", "a = 1\nb = \n")],
            &["consumer 'toml' rejected row 'gen.rs::check_j' output m.toml: TOMLDecodeError: *"],
        ),
        (
            "TOML behind a byte order mark",
            &[Put("m.toml", "\u{feff}a = 1\n")],
            &["consumer 'toml' rejected row 'gen.rs::check_j' output m.toml: TOMLDecodeError: byte order mark (at line 1)"],
        ),
        (
            "output that cannot be read",
            &[Del("wsl.conf"), Put("wsl.conf/x", "")],
            &["consumer 'ini' rejected row 'gen.rs::check_d' output wsl.conf: IsADirectoryError: [Errno 21] Is a directory: 'ROOT/wsl.conf'"],
        ),
        (
            "output that is not there",
            &[Del("k"), Del("m.json")],
            &[
                "consumer: row 'gen.rs::check_c' path 'k/*.yaml' matches nothing on disk",
                "consumer: row 'gen.rs::check_i' path 'm.json' matches nothing on disk",
            ],
        ),
        (
            "rows that are not wired up",
            &[
                Swap(SSOT, "exempt = 1", "exempt = 0"),
                Swap(SSOT, "\"policy.json\"", ""),
                Swap(SSOT, ", consumer = \"ini\"", ""),
                Swap(SSOT, "consumer = \"none\"", "consumer = \"nobody\""),
                Swap(SSOT, "page = { kind = \"html-json-block\"", "page = { kind = \"magic\""),
            ],
            &[
                "1 consumer-exempt row(s) against a ceiling of 0 -- the list only shrinks",
                "consumer: row 'gen.rs::check_b' (consumer 'policy') lists no consumer_paths",
                "consumer: row 'gen.rs::check_d' names no `consumer` and is not in consumer_exempt",
                "consumer: row 'gen.rs::check_e' names consumer 'nobody', which is not in [laws.projection_registry.consumers]",
                "consumer 'page' rejected row 'gen.rs::check_f' output consumer kind 'magic' is not implemented",
            ],
        ),
        (
            "no exemption and no ceiling",
            &[Swap(SSOT, "max_consumer_exempt = 1\nconsumer_exempt = [\"gen.rs::check_a\"]\n", "")],
            &[
                "[laws.projection_registry].max_consumer_exempt is absent",
                "consumer: row 'gen.rs::check_a' names no `consumer` and is not in consumer_exempt",
            ],
        ),
        (
            "an exempt row that declares a consumer",
            &[Swap(SSOT, "check = \"check_a\"", "check = \"check_a\", consumer = \"json\", consumer_paths = [\"m.json\"]")],
            &["consumer: row 'gen.rs::check_a' declares a consumer but is still in consumer_exempt -- drop it"],
        ),
        (
            "an exempt row beside one of its name with a consumer",
            &[Swap(SSOT, "check = \"check_a\" },", "check = \"check_a\" },\n  { generator = \"gen.rs\", check = \"check_a\", consumer = \"json\", consumer_paths = [\"m.json\"] },")],
            &[],
        ),
    ];

    /// Subjects that are not there: nothing is compared, so not even the note is given.
    const UNREADABLE: &[Row] = &[
        ("no registry", &[Put(SSOT, "")], &["cannot run: [laws.projection_registry].surfaces is absent or empty"]),
        ("an SSOT that does not parse", &[Put(SSOT, "x = [")], &["cannot run: ROOT/usr/share/mios/mios.toml: *"]),
        ("no SSOT", &[Del(SSOT)], &["cannot run: check_projection_registry: a required SSOT file is missing, so nothing was compared"]),
        ("no gate", &[Del(DRIFT)], &["cannot run: check_projection_registry: a required SSOT file is missing, so nothing was compared"]),
    ];

    #[test]
    fn projection_registry_names_every_row_and_output_a_consumer_rejects() {
        let mut table = Rows::default();
        let clean = [
            (SSOT, ROWS),
            (DRIFT, GATE),
            ("gen.rs", ""),
            (
                "policy.json",
                r#"{"a": [{"type": "reject"}], "other": {"type": "x"}}"#,
            ),
            ("k/a.yaml", MANIFEST),
            ("wsl.conf", "# c\n[boot]\nsystemd = true\n"),
            (
                "page.html",
                "<script data-ssot>\nwindow.D = {\"ssot\": 1};\n</script>",
            ),
            ("m.json", "[1]"),
            ("m.toml", "a = 1\n"),
        ];
        for (rows, note) in [(REGISTRY, Some(NOTE)), (UNREADABLE, None)] {
            for (name, edits, want) in rows {
                let tmp = tree(&clean);
                plant(tmp.path(), edits);
                let check = projection_registry(&Ctx {
                    root: tmp.path().to_owned(),
                    args: Vec::new(),
                });
                let want: Vec<_> = want.iter().copied().chain(note).collect();
                table.row(name, &said(check, tmp.path()), &want);
            }
        }
        table.done();
    }

    /// YAML the generators may write, and YAML the reader refuses rather than guess at.
    const DOCUMENTS: &[(&str, &str)] = &[
        (
            "a: 2024-10-21\nb: |2-\n    x\n  y\nc: 0:0.0\n",
            r#"[{"a":"2024-10-21","b":true,"c":false}]"#,
        ),
        ("# only\n---\n---\n", "[]"),
        ("a: b: c", "line 1: unsupported or malformed value"),
        (
            "a:\n  b: 1\n c: 2",
            "line 3: unexpected content or indentation",
        ),
        ("a: 'x", "line 1: unsupported or malformed value"),
        ("a: [b", "line 1: unsupported or malformed value"),
        ("a: {b?: c}", "line 1: unsupported or malformed value"),
        ("a: &x 1", "line 1: unsupported or malformed value"),
        ("a:\tb", "line 1: unsupported or malformed value"),
        ("a: \t[b]", "line 1: unsupported or malformed value"),
        ("a\t: b", "line 1: unsupported or malformed value"),
        ("a: \"\\q\"", "line 1: unsupported or malformed value"),
        ("a: 2024-13-45", "line 1: unsupported or malformed value"),
        ("a: |2\n x\n", "line 2: unexpected content or indentation"),
        ("a\nb: 1", "line 2: unexpected content or indentation"),
        (
            "a: |\n    \n  x\n",
            "line 3: unexpected content or indentation",
        ),
        ("a: 1\n...\nb: 2", "line 2: unsupported document marker"),
        ("- a\nb: 1", "line 2: unexpected content or indentation"),
        ("a: \u{7}", "line 1: unprintable character"),
    ];

    const PATTERNS: &[(&str, &[&str])] = &[
        ("d/*", &["d/a", "d/s", "d/\u{fffd}"]),
        ("d/.*", &["d/.h"]),
        ("d/**/b", &["d/s/b"]),
        ("d/a/*", &[]),
        ("gone/*", &[]),
        ("d/[!s]", &["d/a", "d/\u{fffd}"]),
    ];

    #[test]
    fn yaml_and_path_patterns_are_read_as_their_consumers_read_them() {
        let mut table = Rows::default();
        for (text, want) in DOCUMENTS {
            let got = yaml(text).map(|documents| Value::Array(documents).to_string());
            table.row(&format!("{text:?}"), &[got.unwrap_or_else(|e| e)], &[want]);
        }
        let tmp = tree(&[("d/a", ""), ("d/.h", ""), ("d/s/b", "")]);
        let odd = std::os::unix::ffi::OsStrExt::from_bytes(b"d/\xff");
        std::fs::write(tmp.path().join::<&std::ffi::OsStr>(odd), "").unwrap();
        for (pattern, want) in PATTERNS {
            let hits = files(tmp.path(), pattern).unwrap();
            let hits: Vec<_> = hits.iter().map(|p| under(p, tmp.path())).collect();
            table.row(pattern, &hits, want);
        }
        table.done();
    }
}
