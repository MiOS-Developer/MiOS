// AI-hint: Checks that secrets stay out of the tree, the vendor AI endpoint stays local, memory is scanned for poisoning, and the account schema and router corpus cover their consumers.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/tests/router_corpus.json
use super::support::{at, present, repr, repr_list, repr_str, ssot, text, under, walk};
use super::support::{Check, Ctx, Walk, SSOT};
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{absolute, Path};
use std::rc::Rc;

pub const CHECKS: &[super::Named] = &[
    ("account-column-parity", |ctx| or_not_run(accounts(ctx))),
    ("router-intent-coverage", |ctx| or_not_run(intents(ctx))),
    ("memory-poisoning-scan", |ctx| or_not_run(memory_guard(ctx))),
    ("ai-endpoint-local", |ctx| or_not_run(endpoint(ctx))),
    ("secret-handling", |ctx| or_not_run(secrets(ctx))),
];
pub const TOOLS: &[super::Tool] = &[];

fn or_not_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// `open(path, errors="ignore").read()`: undecodable bytes dropped, every line end a newline.
fn text_ignore(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let kept: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
    Ok(kept.replace("\r\n", "\n").replace('\r', "\n"))
}

/// `str(value)`, "" when absent.
fn setting(ssot: &toml::Value, dotted: &str) -> String {
    match at(ssot, dotted) {
        None => String::new(),
        Some(toml::Value::String(s)) => s.clone(),
        Some(other) => repr(other),
    }
}

/// Columns the consumers of the account table project.
const ACCOUNT_COLUMNS: [&str; 10] = [
    "display",
    "enabled",
    "gid",
    "groups",
    "home_dir",
    "is_admin",
    "name",
    "password_hash",
    "shell",
    "uid",
];

fn accounts(ctx: &Ctx) -> Result<Check, String> {
    let schema = ctx.root.join("usr/share/mios/postgres/schema-init.sql");
    if !present(&ctx.root, &schema)? {
        return Ok(Check::pass("skipped: this tree has no account schema"));
    }
    let sql = text(&schema)?.replace("\r\n", "\n").replace('\r', "\n");
    let table = regex(r"(?is)CREATE TABLE (?:IF NOT EXISTS )?account \((.*?)\);")?;
    let added = regex(r"(?i)ALTER TABLE account ADD COLUMN (?:IF NOT EXISTS )?(\w+)")?;
    let mut columns = BTreeSet::new();
    let body = table.captures(&sql).and_then(|c| c.get(1));
    for line in body.map_or("", |m| m.as_str()).lines() {
        let upper = line.trim().to_uppercase();
        let skip = ["--", "CONSTRAINT", "PRIMARY"];
        if !skip.iter().any(|s| upper.starts_with(s)) {
            columns.extend(line.split_whitespace().next().map(|c| c.trim_matches('"')));
        }
    }
    columns.extend(
        added
            .captures_iter(&sql)
            .filter_map(|c| c.get(1))
            .map(|m| m.as_str()),
    );
    let missing: Vec<_> = ACCOUNT_COLUMNS
        .into_iter()
        .filter(|c| !columns.contains(c))
        .collect();
    let mut findings = Vec::new();
    if !missing.is_empty() {
        findings.push(format!(
            "Account schema missing column(s) required by consumer projections: {}",
            repr_list(&missing)
        ));
    }
    Ok(Check::of(
        findings,
        "the account schema has every projected column",
    ))
}

/// Operands: `[CORPUS [ROOT]]`.
fn intents(ctx: &Ctx) -> Result<Check, String> {
    let full = |p: &Path| absolute(p).map_err(|e| format!("{}: {e}", p.display()));
    let root = full(ctx.args.get(1).map_or(&ctx.root, |r| Path::new(r)))?;
    let pipe = root.join("usr/lib/mios/agent-pipe");
    let corpus = match ctx.args.first() {
        Some(path) => full(Path::new(path))?,
        None => pipe.join("tests/router_corpus.json"),
    };
    if !present(&root, &corpus)? {
        return Ok(Check::pass("skipped: this tree has no router corpus"));
    }
    let rows: Vec<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(&text(&corpus)?).map_err(|e| format!("{}: {e}", corpus.display()))?;
    let known: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get("input")?.get("intent")?.as_str())
        .map(|intent| intent.trim().to_lowercase())
        .collect();

    let mut sources = Vec::new();
    let server = pipe.join("server.py");
    if present(&root, &server)? {
        sources.push(server);
    }
    let package = pipe.join("mios_pipe");
    let pattern = format!(
        "{}/**/*.py",
        glob::Pattern::escape(&package.to_string_lossy())
    );
    let visible = glob::MatchOptions {
        require_literal_leading_dot: true,
        ..glob::MatchOptions::default()
    };
    for path in glob::glob_with(&pattern, visible).map_err(|e| e.to_string())? {
        sources.push(path.map_err(|e| e.to_string())?);
    }
    sources.retain(|p| {
        let test = p
            .file_name()
            .is_some_and(|n| n.to_string_lossy().contains("test_"));
        p.is_file() && !test
    });
    if sources.is_empty() {
        return Err(format!("no routing source under {}", pipe.display()));
    }

    let branch =
        regex(r#"(?:intent\s*==|get\s*\(\s*["']intent["']\s*\)\s*==)\s*["']([a-zA-Z0-9_]+)["']"#)?;
    let mut unmapped = BTreeSet::new();
    for path in &sources {
        for found in branch.captures_iter(&text(path)?) {
            let intent = found[1].to_lowercase();
            if !known.contains(&intent) {
                unmapped.insert((intent, under(path, &root)));
            }
        }
    }
    let findings = unmapped
        .iter()
        .map(|(intent, path)| format!("unmapped intent: {intent} in {path}"))
        .collect();
    Ok(Check::of(findings, "every routed intent has a corpus row"))
}

fn memory_guard(ctx: &Ctx) -> Result<Check, String> {
    if !ctx.root.join(SSOT).is_file() {
        return Err("SSOT mios.toml is missing".into());
    }
    let ssot = ssot(&ctx.root).map_err(|e| format!("failed to parse {e}"))?;
    let declared = |key: &str| setting(&ssot, key).trim().to_lowercase();
    let violation = |why: String| Ok(Check::of(vec![format!("Violation: {why}")], ""));

    let mode = declared("pgvector.memory_guard_mode");
    if !["log", "strip", "reject"].contains(&mode.as_str()) {
        let mode = repr_str(&mode);
        return violation(format!(
            "[pgvector].memory_guard_mode in SSOT is {mode}; must be 'log', 'strip', or 'reject'"
        ));
    }
    let judge = declared("pgvector.memguard_judge_mode");
    if judge != "model" {
        let judge = repr_str(&judge);
        return violation(format!(
            "[pgvector].memguard_judge_mode in SSOT is {judge}; must be 'model'"
        ));
    }
    for (path, off, why) in [
        (
            "usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py",
            r#"(?m)^\s*MEMORY_GUARD_MODE\s*=\s*["']off["']"#,
            "knowledge.py hardcodes MEMORY_GUARD_MODE = 'off' while SSOT declares active mode",
        ),
        (
            "usr/lib/mios/agent-pipe/server.py",
            r#"get\(["']memory_guard_mode["'],\s*["']off["']\)"#,
            "server.py falls back to memory_guard_mode = 'off' while SSOT declares active mode",
        ),
    ] {
        let path = ctx.root.join(path);
        if present(&ctx.root, &path)? && regex(off)?.is_match(&text_ignore(&path)?) {
            return violation(why.into());
        }
    }
    Ok(Check::pass(format!(
        "memory-poisoning scan enabled (mode={mode}, judge={judge}) matching SSOT"
    )))
}

fn endpoint(ctx: &Ctx) -> Result<Check, String> {
    let endpoint = setting(&ssot(&ctx.root)?, "ai.endpoint");
    let mut findings = Vec::new();
    if endpoint.is_empty() {
        findings.push(
            "[ai].endpoint is empty -- every client resolves MIOS_AI_ENDPOINT from it".to_owned(),
        );
    } else {
        let address = regex("^[a-z]+://")?.replace(&endpoint, "");
        let host = address.split(['/', ':']).next();
        if !matches!(host, Some("localhost" | "127.0.0.1")) {
            findings.push(format!("[ai].endpoint is {endpoint}: the VENDOR default must stay local (ADR-0016 D5). Point it off-box in /etc/mios, never in the shipped SSOT"));
        }
    }
    Ok(Check::of(findings, "the vendor [ai].endpoint is local"))
}

const BINARY_SUFFIXES: [&str; 16] = [
    ".png", ".jpg", ".tar", ".zip", ".exe", ".pyc", ".iso", ".qcow2", ".vhdx", ".so", ".rlib",
    ".rmeta", ".dylib", ".dll", ".a", ".whl",
];
/// Files that quote secret shapes on purpose.
const QUOTING_FILES: [&str; 3] = [
    "usr/share/doc/mios/reference/audit-security.md",
    "usr/share/doc/mios/reference/audit-deploy-plane.md",
    "tasks.jsonl",
];

fn secrets(ctx: &Ctx) -> Result<Check, String> {
    std::fs::read_dir(&ctx.root).map_err(|e| format!("{}: {e}", ctx.root.display()))?;
    let key_header = regex(r"-----BEGIN ((?:RSA|OPENSSH|EC|PGP|PRIVATE)[A-Z ]*KEY[A-Z ]*)-----\n")?;
    let key_body = regex(r"\A(?:[^\n]*\n){0,6}?[A-Za-z0-9+/=]{40,}")?;
    let connection = regex(r#"(?:postgres|mysql|mongodb|redis)://[a-zA-Z0-9_-]+:[^@\s"'`]{4,}@"#)?;
    let token = regex(r"\b(?:AKIA[0-9A-Z]{16}|ghp_[a-zA-Z0-9]{36}|glpat-[a-zA-Z0-9_-]{20})\b")?;
    let manifest = regex(r#"(?m)^\s*apiVersion\s*:|["']apiVersion["']\s*:"#)?;
    let rules = EnvRules::new()?;

    let mut findings = Vec::new();
    let everywhere_but_root_home = Walk {
        extra_skip: &["root"],
        ..Walk::default()
    };
    for path in walk(&ctx.root, everywhere_but_root_home) {
        let rel = under(&path, &ctx.root);
        // A dangling link has no content.
        if BINARY_SUFFIXES.iter().any(|s| rel.ends_with(s)) || !path.exists() {
            continue;
        }
        let content = match text_ignore(&path) {
            Ok(content) => content,
            Err(e) => {
                findings.push(format!("{rel}: could not be scanned for secrets ({e})"));
                continue;
            }
        };
        // The exemptions below cover secret shapes, not this.
        if rel.ends_with(".ps1") && content.contains("mios-secrets.env") {
            findings.push(format!(
                "{rel}: writes/reads secrets in plaintext %TEMP%\\mios-secrets.env"
            ));
        }
        let exempt = ["tests/", "scratch/", ".agents/"];
        if QUOTING_FILES.contains(&rel.as_str()) || exempt.iter().any(|d| rel.starts_with(d)) {
            continue;
        }
        let lower = rel.to_lowercase();
        if (lower.ends_with(".yaml") || lower.ends_with(".yml")) && manifest.is_match(&content) {
            findings.extend(rules.credentials(&content, &rel));
        }
        // A PUBLIC block is published on purpose.
        let private_key = key_header.captures_iter(&content).any(|c| {
            let end = c.get(0).map_or(0, |m| m.end());
            !c[1].contains("PUBLIC") && key_body.is_match(&content[end..])
        });
        if private_key {
            findings.push(format!("{rel}: contains un-allowlisted Private Key block"));
        }
        if connection.is_match(&content) {
            findings.push(format!(
                "{rel}: contains hardcoded database password connection string"
            ));
        }
        if token.is_match(&content) {
            findings.push(format!("{rel}: contains hardcoded API secret token"));
        }
    }
    Ok(Check::of(
        findings,
        "no secret shape or plaintext temp secret found",
    ))
}

/// Which literals in a Kubernetes `env` list are credentials: opaque values in credential-named
/// slots only, since image digests and ordinary strings are opaque too.
struct EnvRules {
    credential: Regex,
    opaque: Regex,
    number: Regex,
}

impl EnvRules {
    fn new() -> Result<EnvRules, String> {
        Ok(EnvRules {
            credential: regex(
                r"(?:^|_)(?:PASSWORD|SECRET|TOKEN|API_?KEY|API_SERVER_KEY)(?:_|\n?\z)",
            )?,
            opaque: regex(r"\A[A-Za-z0-9_./+=-]{24,}\z")?,
            number: regex(concat!(
                r"\A(?:[-+]?0b[01_]+|[-+]?0[0-7_]*|[-+]?[1-9][0-9_]*|[-+]?0x[0-9a-fA-F_]+",
                r"|[-+]?[0-9][0-9_]*\.[0-9_]*(?:[eE][-+][0-9]+)?|\.[0-9][0-9_]*(?:[eE][-+][0-9]+)?)\z"
            ))?,
        })
    }

    fn names_credential(&self, name: &str) -> bool {
        let key = name.to_uppercase();
        self.credential.is_match(&key)
            && !["ENABLE_", "NUM_"].iter().any(|p| key.starts_with(p))
            && !["_ENABLED", "_TOKENS", "_LIMIT"]
                .iter()
                .any(|s| key.ends_with(s))
            && !key.contains("MAX_TOKENS")
    }

    fn credentials(&self, content: &str, rel: &str) -> Vec<String> {
        let Some(documents) = Yaml::documents(content, &self.number) else {
            // No detail: the offending line may hold a secret.
            return vec![format!(
                "{rel}: cannot parse Kubernetes YAML for credential checks"
            )];
        };
        let mut findings = Vec::new();
        for document in &documents {
            if document.get("apiVersion").is_none() || document.get("kind").is_none() {
                continue;
            }
            let (mut pending, mut seen) = (vec![document], HashSet::new());
            while let Some(node) = pending.pop() {
                // An alias is the node it names.
                if !seen.insert(Rc::as_ptr(node)) {
                    continue;
                }
                match &**node {
                    Node::List(items) => pending.extend(items),
                    Node::Map(pairs) => {
                        let env = match node.get("env") {
                            Some(Node::List(items)) => items.as_slice(),
                            _ => &[],
                        };
                        for pair in env {
                            // valueFrom has no literal.
                            let (Some(Node::Text(name)), Some(Node::Text(value))) =
                                (pair.get("name"), pair.get("value"))
                            else {
                                continue;
                            };
                            if self.names_credential(name)
                                && value != "DUMMY_PUBLIC_FIXTURE_NOT_A_SECRET"
                                && self.opaque.is_match(value)
                            {
                                findings.push(format!("{rel}: Kubernetes env {name} contains a credential-shaped literal <redacted>"));
                            }
                        }
                        pending.extend(pairs.iter().map(|(_, value)| value));
                    }
                    Node::Text(_) | Node::Other => {}
                }
            }
        }
        findings
    }
}

/// What the credential walk needs of a YAML value: numbers and empty nodes are `Other`.
enum Node {
    Text(String),
    Other,
    List(Vec<Rc<Node>>),
    /// A key that is not text is "".
    Map(Vec<(String, Rc<Node>)>),
}

impl Node {
    fn get(&self, key: &str) -> Option<&Node> {
        let Node::Map(pairs) = self else { return None };
        pairs.iter().find(|(k, _)| k == key).map(|(_, v)| &**v)
    }

    fn key_text(self: &Rc<Node>) -> Option<String> {
        match &**self {
            Node::Text(text) => Some(text.clone()),
            Node::Other => Some(String::new()),
            Node::List(_) | Node::Map(_) => None,
        }
    }
}

/// The last value of a repeated key counts.
fn put(pairs: &mut Vec<(String, Rc<Node>)>, key: String, value: Rc<Node>) {
    match pairs.iter_mut().find(|(k, _)| !k.is_empty() && *k == key) {
        Some(pair) => pair.1 = value,
        None => pairs.push((key, value)),
    }
}

fn blank(c: char) -> bool {
    matches!(c, '\0' | ' ' | '\t' | '\n')
}

/// Reads YAML by indentation as a YAML 1.1 safe loader does. None is "cannot parse", and is also
/// the answer to what manifests do without: tags, directives, merge keys, `?` keys, anchored keys
/// and recursive aliases.
struct Yaml<'a> {
    chars: Vec<char>,
    at: usize,
    anchors: HashMap<String, Rc<Node>>,
    depth: usize,
    number: &'a Regex,
}

/// Collections nested deeper than this cannot be parsed, before they exhaust the stack.
const MAX_DEPTH: usize = 500;

impl Yaml<'_> {
    fn documents(content: &str, number: &Regex) -> Option<Vec<Rc<Node>>> {
        let content = content.strip_prefix('\u{feff}').unwrap_or(content);
        let chars: Vec<char> = content
            .replace(['\u{85}', '\u{2028}', '\u{2029}'], "\n")
            .chars()
            .collect();
        let printable =
            |c: &char| matches!(c, '\t' | '\n' | ' '..='~' | '\u{a0}'..='\u{fffd}' | '\u{10000}'..);
        if !chars.iter().all(printable) {
            return None;
        }
        let mut yaml = Yaml {
            chars,
            at: 0,
            anchors: HashMap::new(),
            depth: 0,
            number,
        };
        let mut documents = Vec::new();
        loop {
            yaml.skip();
            while !documents.is_empty() && yaml.marker() && yaml.peek(0) == '.' {
                yaml.at += 3;
                yaml.skip();
            }
            if yaml.at >= yaml.chars.len() {
                return Some(documents);
            }
            let explicit = yaml.marker() && yaml.peek(0) == '-';
            if explicit {
                yaml.at += 3;
            } else if yaml.marker() || !documents.is_empty() {
                return None;
            }
            yaml.anchors.clear();
            documents.push(yaml.block(-1, explicit, false)?);
            yaml.skip();
            if !yaml.done() {
                return None;
            }
        }
    }

    /// The character `n` ahead, NUL past the end.
    fn peek(&self, n: usize) -> char {
        self.chars.get(self.at + n).copied().unwrap_or('\0')
    }

    fn column(&self) -> isize {
        let before = self.chars[..self.at].iter().rev();
        before.take_while(|c| **c != '\n').count() as isize
    }

    /// Whether `---` or `...` stands alone at the start of this line.
    fn marker(&self) -> bool {
        let first = self.peek(0);
        matches!(first, '-' | '.')
            && (self.peek(1), self.peek(2)) == (first, first)
            && blank(self.peek(3))
            && (self.at == 0 || self.chars[self.at - 1] == '\n')
    }

    fn done(&self) -> bool {
        self.at >= self.chars.len() || self.marker()
    }

    /// Passes blanks, comments and line ends; true when it reached another line.
    fn skip(&mut self) -> bool {
        let from = self.at;
        loop {
            match self.peek(0) {
                ' ' | '\n' => self.at += 1,
                '#' => self.at += self.rest_of_line().count(),
                _ => return self.chars[from..self.at].contains(&'\n'),
            }
        }
    }

    fn rest_of_line(&self) -> impl Iterator<Item = &char> {
        self.chars[self.at..].iter().take_while(|c| **c != '\n')
    }

    /// The node inside a collection indented at `parent`. On the line of its key or `---`
    /// (`inline`) it cannot be a block collection; a list may stay at its key's own indentation.
    fn block(&mut self, parent: isize, inline: bool, value: bool) -> Option<Rc<Node>> {
        let inline = !self.skip() && inline;
        let column = self.column();
        let dash = self.peek(0) == '-' && blank(self.peek(1));
        if self.done() || column < parent || (column == parent && !(dash && value)) {
            return Some(Rc::new(Node::Other));
        }
        if dash {
            return if inline {
                None
            } else {
                self.nested(|yaml| yaml.list(column, column == parent))
            };
        }
        let start = self.at;
        if !inline && self.key().is_some() {
            self.at = start;
            return self.nested(|yaml| yaml.map(column));
        }
        self.at = start;
        match self.peek(0) {
            '&' => {
                let name = self.name()?;
                self.skip_blanks();
                if matches!(self.peek(0), '&' | '*') {
                    return None;
                }
                let node = self.block(parent, true, value)?;
                self.anchor(name, node)
            }
            '|' | '>' => self.literal(parent),
            _ => self.atom(Some(parent + 1)),
        }
    }

    fn nested(&mut self, read: impl FnOnce(&mut Self) -> Option<Rc<Node>>) -> Option<Rc<Node>> {
        if self.depth == MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        let node = read(self);
        self.depth -= 1;
        node
    }

    fn list(&mut self, column: isize, in_map: bool) -> Option<Rc<Node>> {
        let mut items = Vec::new();
        loop {
            self.skip();
            let dash = self.peek(0) == '-' && blank(self.peek(1));
            if self.done() || self.column() < column || (in_map && !dash && self.column() == column)
            {
                return Some(Rc::new(Node::List(items)));
            }
            if !dash || self.column() != column {
                return None;
            }
            self.at += 1;
            items.push(self.block(column, false, false)?);
        }
    }

    fn map(&mut self, column: isize) -> Option<Rc<Node>> {
        let mut pairs = Vec::new();
        loop {
            self.skip();
            if self.done() || self.column() < column {
                return Some(Rc::new(Node::Map(pairs)));
            }
            if self.column() != column {
                return None;
            }
            let key = self.key()?;
            put(&mut pairs, key, self.block(column, true, true)?);
        }
    }

    /// A key and its colon, on one line.
    fn key(&mut self) -> Option<String> {
        let start = self.at;
        if matches!(self.peek(0), '*' | '[' | '{') {
            return None;
        }
        let key = self.atom(Some(0))?.key_text()?;
        self.skip_blanks();
        if self.peek(0) != ':' || !blank(self.peek(1)) || !self.short(start) {
            return None;
        }
        self.at += 1;
        Some(key)
    }

    /// Whether what began at `start` can be a key: one line, at most 1024 characters.
    fn short(&self, start: usize) -> bool {
        self.at - start <= 1024 && !self.chars[start..self.at].contains(&'\n')
    }

    fn skip_blanks(&mut self) {
        while self.peek(0) == ' ' {
            self.at += 1;
        }
    }

    /// An alias, a bracketed collection, or a quoted or plain scalar. `indent` is what a plain
    /// scalar's next lines need, None inside brackets.
    fn atom(&mut self, indent: Option<isize>) -> Option<Rc<Node>> {
        match self.peek(0) {
            '*' => {
                let name = self.name()?;
                self.anchors.get(&name).cloned()
            }
            '[' => self.nested(|yaml| yaml.bracketed(']')),
            '{' => self.nested(|yaml| yaml.bracketed('}')),
            '"' | '\'' => Some(Rc::new(Node::Text(self.quoted()?))),
            _ => {
                let text = self.plain(indent)?;
                Some(Rc::new(match text.as_str() {
                    "<<" | "=" => return None,
                    _ if self.number.is_match(&text) => Node::Other,
                    _ => Node::Text(text),
                }))
            }
        }
    }

    /// The name after `&` or `*`.
    fn name(&mut self) -> Option<String> {
        self.at += 1;
        let rest = self.chars[self.at..].iter();
        let name: String = rest
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        self.at += name.len();
        let ends = blank(self.peek(0)) || "?:,]}%@`".contains(self.peek(0));
        (ends && !name.is_empty()).then_some(name)
    }

    fn anchor(&mut self, name: String, node: Rc<Node>) -> Option<Rc<Node>> {
        match self.anchors.insert(name, node.clone()) {
            None => Some(node),
            Some(_) => None,
        }
    }

    fn flow(&mut self) -> Option<Rc<Node>> {
        self.skip();
        if self.done() {
            return None;
        }
        if self.peek(0) != '&' {
            return self.atom(None);
        }
        let name = self.name()?;
        self.skip();
        let node = match self.peek(0) {
            ',' | ':' | ']' | '}' => Rc::new(Node::Other),
            '&' | '*' => return None,
            _ => self.flow()?,
        };
        self.anchor(name, node)
    }

    fn bracketed(&mut self, close: char) -> Option<Rc<Node>> {
        self.at += 1;
        let (mut items, mut pairs) = (Vec::new(), Vec::new());
        loop {
            self.skip();
            if self.peek(0) == close {
                self.at += 1;
                return Some(Rc::new(if close == '}' {
                    Node::Map(pairs)
                } else {
                    Node::List(items)
                }));
            }
            let start = self.at;
            let node = self.flow()?;
            self.skip();
            let mut value = None;
            if self.peek(0) == ':' {
                if !self.short(start) {
                    return None;
                }
                self.at += 1;
                self.skip();
                value = Some(match self.peek(0) {
                    ',' | ']' | '}' => Rc::new(Node::Other),
                    _ => self.flow()?,
                });
            }
            match (close, value) {
                (']', None) => items.push(node),
                (']', Some(value)) => {
                    items.push(Rc::new(Node::Map(vec![(node.key_text()?, value)])));
                }
                (_, value) => {
                    let value = value.unwrap_or_else(|| Rc::new(Node::Other));
                    put(&mut pairs, node.key_text()?, value);
                }
            }
            self.skip();
            match self.peek(0) {
                ',' => self.at += 1,
                c if c == close => {}
                _ => return None,
            }
        }
    }

    /// Passes blanks and line ends inside a scalar and returns what they fold to; None when a
    /// document marker interrupts them.
    fn fold(&mut self, tabs: bool) -> Option<String> {
        let mut blanks = String::new();
        let mut lines = 0;
        loop {
            match self.peek(0) {
                '\n' => {
                    lines += 1;
                    self.at += 1;
                    if self.marker() {
                        return None;
                    }
                }
                c if c == ' ' || (tabs && c == '\t') => {
                    self.at += 1;
                    blanks.push(c);
                }
                _ => break,
            }
        }
        Some(match lines {
            0 => blanks,
            1 => " ".to_owned(),
            _ => "\n".repeat(lines - 1),
        })
    }

    fn plain(&mut self, indent: Option<isize>) -> Option<String> {
        let (first, next) = (self.peek(0), self.peek(1));
        let allowed = first == '-' || (indent.is_some() && matches!(first, '?' | ':'));
        if blank(first) || ("-?:,[]{}#&*!|>'\"%@`".contains(first) && (blank(next) || !allowed)) {
            return None;
        }
        let bracket = |c: char| indent.is_none() && ",[]{}".contains(c);
        let (mut text, mut gap) = (String::new(), String::new());
        loop {
            let from = self.at;
            loop {
                let (c, next) = (self.peek(0), self.peek(1));
                let colon = c == ':' && (blank(next) || bracket(next));
                if blank(c) || colon || bracket(c) || (indent.is_none() && c == '?') {
                    break;
                }
                self.at += 1;
            }
            if self.at == from {
                return Some(text);
            }
            text.push_str(&gap);
            text.extend(&self.chars[from..self.at]);
            match self.fold(false) {
                Some(blanks) if !blanks.is_empty() => gap = blanks,
                _ => return Some(text),
            }
            if self.peek(0) == '#' || indent.is_some_and(|i| self.column() < i) {
                return Some(text);
            }
        }
    }

    fn quoted(&mut self) -> Option<String> {
        let quote = self.peek(0);
        self.at += 1;
        let mut text = String::new();
        while self.at < self.chars.len() {
            let c = self.peek(0);
            if blank(c) {
                text.push_str(&self.fold(true)?);
                continue;
            }
            self.at += 1;
            if c == quote {
                if quote == '"' || self.peek(0) != quote {
                    return Some(text);
                }
                self.at += 1;
                text.push(quote);
            } else if c == '\\' && quote == '"' {
                self.escape(&mut text)?;
            } else {
                text.push(c);
            }
        }
        None
    }

    fn escape(&mut self, text: &mut String) -> Option<()> {
        let c = self.peek(0);
        if c == '\n' {
            // An escaped line end joins the lines.
            let folded = self.fold(true)?;
            text.push_str(if folded == " " { "" } else { &folded });
            return Some(());
        }
        self.at += 1;
        let digits = match c {
            '"' | '\\' | '/' | ' ' => {
                text.push(c);
                return Some(());
            }
            'n' => {
                text.push('\n');
                return Some(());
            }
            // The other named escapes are control characters or blanks; no credential has either.
            '0' | 'a' | 'b' | 't' | '\t' | 'v' | 'f' | 'r' | 'e' | 'N' | '_' | 'L' | 'P' => {
                text.push(' ');
                return Some(());
            }
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => return None,
        };
        let mut code = 0;
        for _ in 0..digits {
            code = code * 16 + self.peek(0).to_digit(16)?;
            self.at += 1;
        }
        // Half of a surrogate pair is no character here, but it is legal.
        text.push(char::from_u32(code).unwrap_or('\u{fffd}'));
        Some(())
    }

    /// A `|` or `>` scalar. Both keep their line ends: folded or not, more than one line is
    /// never a credential.
    fn literal(&mut self, parent: isize) -> Option<Rc<Node>> {
        self.at += 1;
        let (mut chomp, mut deeper) = (None, None);
        loop {
            match self.peek(0) {
                c @ ('+' | '-') if chomp.is_none() => chomp = Some(c),
                c @ '1'..='9' if deeper.is_none() => deeper = c.to_digit(10),
                c if blank(c) => break,
                _ => return None,
            }
            self.at += 1;
        }
        self.skip_blanks();
        if self.peek(0) == '#' {
            self.at += self.rest_of_line().count();
        }
        if self.at < self.chars.len() && self.peek(0) != '\n' {
            return None;
        }
        self.at = self.chars.len().min(self.at + 1);

        let least = (parent + 1).max(1) as usize;
        let indent = match deeper {
            Some(n) => least + n as usize - 1,
            None => {
                let ahead = self.chars[self.at..].split(|c| *c == '\n');
                let mut widest = least;
                for line in ahead {
                    let blanks = line.iter().take_while(|c| **c == ' ').count();
                    widest = widest.max(blanks);
                    if blanks < line.len() {
                        break;
                    }
                }
                widest
            }
        };
        let mut text = String::new();
        loop {
            let mut blanks = 0;
            while blanks < indent && self.peek(0) == ' ' {
                blanks += 1;
                self.at += 1;
            }
            if self.at >= self.chars.len() || (blanks < indent && self.peek(0) != '\n') {
                break;
            }
            text.extend(self.rest_of_line());
            self.at += self.rest_of_line().count();
            if self.peek(0) == '\n' {
                text.push('\n');
                self.at += 1;
            }
        }
        if chomp == Some('-') {
            text.truncate(text.trim_end_matches('\n').len());
        }
        Some(Rc::new(Node::Text(text)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree of `files`, and what the named check finds in it; a check that could not run says so.
    fn run(name: &str, files: &[(&str, &str)]) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        for (path, content) in files {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        });
        let failed = check.cannot_run.map(|why| format!("cannot run: {why}"));
        check.findings.into_iter().chain(failed).collect()
    }

    #[test]
    fn a_column_the_consumers_project_must_be_in_the_schema() {
        let schema = "CREATE TABLE IF NOT EXISTS account (\n  id bigint,\n  \"name\" text,\n  -- uid int,\n  password_hash text, uid int,\n  gid int,\n  display text,\n  home_dir text,\n  shell text,\n  groups text,\n  is_admin bool\n);\nALTER TABLE account ADD COLUMN IF NOT EXISTS enabled bool;\n";
        let path = "usr/share/mios/postgres/schema-init.sql";
        assert_eq!(
            run("account-column-parity", &[(path, schema)]),
            ["Account schema missing column(s) required by consumer projections: ['uid']"]
        );
        let clean = schema.replace("-- uid", "uid");
        assert!(run("account-column-parity", &[(path, &clean)]).is_empty());
    }

    #[test]
    fn a_routed_intent_needs_a_corpus_row() {
        let corpus = "usr/lib/mios/agent-pipe/tests/router_corpus.json";
        let server = "usr/lib/mios/agent-pipe/server.py";
        let nested = "usr/lib/mios/agent-pipe/mios_pipe/a/route.py";
        let rows = r#"[{"input": {"intent": " Chat "}}, {"input": "text"}]"#;
        let tree = [
            (corpus, rows),
            (server, "if intent == 'chat': pass\n"),
            (nested, "if d.get(\"intent\") == \"Launch\": pass\n"),
        ];
        assert_eq!(
            run("router-intent-coverage", &tree),
            ["unmapped intent: launch in usr/lib/mios/agent-pipe/mios_pipe/a/route.py"]
        );
        assert!(run("router-intent-coverage", &tree[..2]).is_empty());
        assert!(run("router-intent-coverage", &tree[..1])[0].starts_with("cannot run: "));
        let not_rows = [(corpus, r#"["chat"]"#), (server, "x = 1\n")];
        assert!(run("router-intent-coverage", &not_rows)[0].starts_with("cannot run: "));
    }

    #[test]
    fn the_memory_guard_is_on_in_the_ssot_and_in_code() {
        let ssot = "[pgvector]\nmemory_guard_mode = \"log\"\nmemguard_judge_mode = \"model\"\n";
        let knowledge = "usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py";
        let server = "usr/lib/mios/agent-pipe/server.py";
        let name = "memory-poisoning-scan";
        assert_eq!(
            run(name, &[(SSOT, &ssot.replace("log", "off"))]),
            ["Violation: [pgvector].memory_guard_mode in SSOT is 'off'; must be 'log', 'strip', or 'reject'"]
        );
        assert_eq!(
            run(name, &[(SSOT, &ssot.replace("model", "none"))]),
            ["Violation: [pgvector].memguard_judge_mode in SSOT is 'none'; must be 'model'"]
        );
        assert_eq!(
            run(name, &[(SSOT, ssot), (knowledge, "x = 1\nMEMORY_GUARD_MODE = 'off'\n")]),
            ["Violation: knowledge.py hardcodes MEMORY_GUARD_MODE = 'off' while SSOT declares active mode"]
        );
        assert_eq!(
            run(name, &[(SSOT, ssot), (server, "pg.get(\"memory_guard_mode\", \"off\")\n")]),
            ["Violation: server.py falls back to memory_guard_mode = 'off' while SSOT declares active mode"]
        );
        assert!(run(
            name,
            &[(SSOT, ssot), (knowledge, "MEMORY_GUARD_MODE = mode()\n")]
        )
        .is_empty());
        assert_eq!(run(name, &[]), ["cannot run: SSOT mios.toml is missing"]);
    }

    #[test]
    fn the_vendor_endpoint_is_local() {
        let with = |url: &str| {
            let ssot = format!("[ai]\nendpoint = \"{url}\"\n");
            run("ai-endpoint-local", &[(SSOT, &ssot)])
        };
        assert_eq!(
            with("https://ai.example.invalid/v1"),
            ["[ai].endpoint is https://ai.example.invalid/v1: the VENDOR default must stay local (ADR-0016 D5). Point it off-box in /etc/mios, never in the shipped SSOT"]
        );
        assert_eq!(
            with(""),
            ["[ai].endpoint is empty -- every client resolves MIOS_AI_ENDPOINT from it"]
        );
        assert!(with("http://localhost:8080/v1").is_empty());
        assert!(!run("ai-endpoint-local", &[]).is_empty());
    }

    // The shapes are assembled here so that this file holds none.
    #[test]
    fn secret_shapes_are_found_outside_the_exempt_paths() {
        let body = "Ab1+".repeat(16);
        let block = |label: &str| format!("-----BEGIN {label} KEY-----\r\n{body}\r\n");
        let private = block("RSA PRIVATE");
        let public = block("PGP PUBLIC");
        let both = format!("{public}{private}");
        let url = format!("postgres://user:{}@db/x", "pass-word");
        let token = format!("ghp_{}", "a1".repeat(18));
        assert_eq!(
            run(
                "secret-handling",
                &[
                    ("a.pem", &private),
                    ("b.pem", &both),
                    ("c.conf", &url),
                    ("d.txt", &token),
                    ("tests/x.ps1", "$env:TEMP mios-secrets.env"),
                ]
            ),
            [
                "a.pem: contains un-allowlisted Private Key block",
                "b.pem: contains un-allowlisted Private Key block",
                "c.conf: contains hardcoded database password connection string",
                "d.txt: contains hardcoded API secret token",
                "tests/x.ps1: writes/reads secrets in plaintext %TEMP%\\mios-secrets.env",
            ]
        );
        let clean = [
            ("a.pem", public.as_str()),
            ("tests/b.pem", &private),
            ("tasks.jsonl", &url),
            ("root/d.txt", &token),
        ];
        assert!(run("secret-handling", &clean).is_empty());
    }

    /// Findings for a manifest whose only container has this `env` block.
    fn env(block: &str) -> Vec<String> {
        let pod = format!("apiVersion: v1\nkind: Pod\nspec:\n  containers:\n  - name: c # c\n{block}\n---\nother: [1, 'a']\n");
        run("secret-handling", &[("pod.yaml", &pod)])
    }

    #[test]
    fn a_credential_literal_is_found_in_every_way_yaml_can_write_it() {
        let value = "a1".repeat(16);
        let (half, rest) = value.split_at(16);
        for block in [
            format!("    env:\n    - name: API_TOKEN\n      value: {value}"),
            format!("    env:\n      - value: '{value}'\n        name: \"API_TOKEN\"\n"),
            format!("    env: [{{\"name\":\"API_TOKEN\",\"value\":\"{value}\"}}]"),
            format!("    env: [{{name: API_TOKEN,\n value: {value} # c\n }},]"),
            format!("    env:\n    - name: API_TOKEN\n      value: >-\n\n        {value}\n")
                .replace(">-\n\n", ">-\n"),
            format!("    env:\n    - name: API_TOKEN\n      value: \"{half}\\\n         {rest}\""),
            format!(
                "    x: &v {value}\n    env: &e\n    - {{name: API_TOKEN, value: *v}}\n    y: *e"
            ),
        ] {
            assert_eq!(
                env(&block),
                ["pod.yaml: Kubernetes env API_TOKEN contains a credential-shaped literal <redacted>"],
                "{block}"
            );
        }
        for (name, value) in [
            ("ENABLE_TOKEN", value.as_str()),
            ("MAX_TOKENS", &value),
            ("IMAGE_DIGEST", &value),
            ("API_TOKEN", "DUMMY_PUBLIC_FIXTURE_NOT_A_SECRET"),
            ("API_TOKEN", "123456789012345678901234567890"),
            ("API_TOKEN", "two words of twenty four letters"),
        ] {
            let found = env(&format!(
                "    env:\n    - name: {name}\n      value: {value}"
            ));
            assert!(found.is_empty(), "{name} {value}: {found:?}");
        }
    }

    #[test]
    fn a_manifest_that_cannot_be_read_is_a_finding() {
        for block in [
            "    env: [",
            "    env: \"x",
            "    env: *missing",
            "    a: b: c",
            "   env: x",
            "\tenv: x",
            "    env: !!str x",
            "    a: {b: c} d",
            &format!("    a: {}", "[".repeat(50_000)),
            &format!("    a:\n    {}x", "- ".repeat(5_000)),
        ] {
            assert_eq!(
                env(block),
                ["pod.yaml: cannot parse Kubernetes YAML for credential checks"],
                "{block}"
            );
        }
    }
}
