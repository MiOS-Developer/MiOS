// AI-hint: Checks that secrets stay out of the tree, the vendor AI endpoint stays local, memory is scanned for poisoning, and the account schema and router corpus cover their consumers.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/postgres/schema-init.sql, usr/lib/mios/agent-pipe/tests/router_corpus.json
use super::support::{at, present, repr, repr_list, repr_str, ssot, text, under, walk};
use super::support::{Check, Ctx, Walk, SSOT};
use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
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

const PIPE: &str = "src/mios-rs/mios-agent-pipe/src";

fn intents(ctx: &Ctx) -> Result<Check, String> {
    let root = &ctx.root;
    let corpus = root.join("usr/lib/mios/agent-pipe/tests/router_corpus.json");
    if !present(root, &corpus)? {
        return Ok(Check::pass("skipped: this tree has no router corpus"));
    }
    let rows: Vec<serde_json::Map<String, serde_json::Value>> =
        serde_json::from_str(&text(&corpus)?).map_err(|e| format!("{}: {e}", corpus.display()))?;
    let known: BTreeSet<String> = rows
        .iter()
        .filter_map(|row| row.get("input")?.get("intent")?.as_str())
        .map(|intent| intent.trim().to_lowercase())
        .collect();

    if !present(root, &root.join(PIPE).join("routing/router.rs"))? {
        return Err(format!("no router under {PIPE}"));
    }
    let pattern = glob::Pattern::escape(&root.join(PIPE).to_string_lossy());
    let sources = glob::glob(&format!("{pattern}/**/*.rs")).map_err(|e| e.to_string())?;
    let mut unmapped = BTreeSet::new();
    for path in sources {
        let path = path.map_err(|e| e.to_string())?;
        let rel = under(&path, root);
        let code = crate::version_literals::rust_code(root, &rel, &text(&path)?)?;
        let named = named_intents(&code)?;
        let named = named.into_iter().filter(|one| !known.contains(one));
        unmapped.extend(named.map(|intent| format!("unmapped intent: {intent} in {rel}")));
    }
    let findings = unmapped.into_iter().collect();
    Ok(Check::of(findings, "every routed intent has a corpus row"))
}

/// The intents that formatted Rust code tells apart: by `==` and `!=`, in a `match` or `matches!`, or as members of a list.
fn named_intents(code: &str) -> Result<BTreeSet<String>, String> {
    // `intent.as_str()`, `plan["intent"]`, `plan.get("intent").and_then(Value::as_str)`
    let compared = regex(
        r#"\bintent\b["\])]*(?:\s*\.\w+\([\w:]*\))*\s*[!=]=\s*(?:&|json!\(|Some\()?("\w+")"#,
    )?;
    let one_of = regex(r"\[([^\[\]]*)\]\s*\.contains\([^;{}]*?\bintent\b")?;
    let matches = regex(r"matches!\([^,;{}]*\bintent\b[^,;{}]*,((?:[^()]|\([^()]*\))*)\)")?;
    let block = regex(r"(?m)^( *)(?:[^ \n].*)?\bmatch [^{}]*\bintent\b[^{}]*\{$")?;
    let mut places: Vec<&str> = Vec::new();
    for form in [&compared, &one_of, &matches] {
        places.extend(
            form.captures_iter(code)
                .filter_map(|found| found.get(1))
                .map(|at| at.as_str()),
        );
    }
    for found in block.captures_iter(code) {
        let (indent, from) = (&found[1], found.get(0).map_or(0, |all| all.end()));
        let body = code[from..].split(&format!("\n{indent}}}")).next();
        // An arm begins one step further in; its pattern ends before a guard or the arrow.
        let arms = body.unwrap_or_default().lines().filter_map(|line| {
            let arm = line.strip_prefix(indent)?.strip_prefix("    ")?;
            (!arm.starts_with(' ')).then_some(arm)
        });
        places.extend(arms.filter_map(|arm| arm.split("=>").next()?.split(" if ").next()));
    }
    let word = regex(r#""(\w+)""#)?;
    let words = places.iter().flat_map(|place| word.captures_iter(place));
    Ok(words.map(|found| found[1].to_lowercase()).collect())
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
    let connection =
        regex(r#"(?:postgres|mysql|mongodb|redis)://[a-zA-Z0-9_-]+:([^@\s"'`]{4,})@"#)?;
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
        // What a log filter writes in a password's place is not one.
        let mut passwords = connection.captures_iter(&content);
        if passwords.any(|c| &c[1] != "[REDACTED]") {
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

/// Tables of planted trees and of all that a check says of each; the checks next to this module
/// use it too.
#[cfg(test)]
pub mod planted {
    use super::super::Named;
    use super::Ctx;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    /// One change to the base tree. All but the last four are made before git's index is built.
    pub enum Do<'a> {
        Write(&'a str, &'a str),
        Append(&'a str, &'a str),
        /// Every `.1` in the file becomes `.2`; it must be there.
        Swap(&'a str, &'a str, &'a str),
        /// The tree never had this path.
        Without(&'a str),
        /// Written, but not tracked.
        Untracked(&'a str, &'a str),
        /// Tracked, but gone from the worktree; "" is the whole tree.
        Gone(&'a str),
        /// The index as built, committed.
        Committed,
        /// The check's operands, `<root>` being the tree.
        Args(&'a [&'a str]),
    }
    use Do::*;

    /// The case, its check, the changes, and the outcome wanted: notes and findings, then
    /// `cannot run: WHY` or `clean: SUMMARY`. A line ending in `*` is a prefix.
    pub type Row<'a> = (&'a str, &'a str, &'a [Do<'a>], &'a [&'a str]);

    fn write(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn remove(path: &Path) {
        if fs::remove_file(path).is_err() {
            fs::remove_dir_all(path).unwrap();
        }
    }

    fn outcome(checks: &[Named], base: &[(&str, &str)], name: &str, changes: &[Do]) -> Vec<String> {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, body) in base {
            write(&root.join(rel), body);
        }
        for change in changes {
            match change {
                Write(rel, body) => write(&root.join(rel), body),
                Without(rel) => remove(&root.join(rel)),
                Append(rel, _) | Swap(rel, ..) => {
                    let body = fs::read_to_string(root.join(rel)).unwrap();
                    let body = match change {
                        Swap(_, old, _) if !body.contains(old) => {
                            return vec![format!("not planted: {rel} has no {old:?}")]
                        }
                        Swap(_, old, new) => body.replace(old, new),
                        Append(_, more) => body + more,
                        _ => body,
                    };
                    write(&root.join(rel), &body);
                }
                Untracked(..) | Gone(_) | Committed | Args(_) => {}
            }
        }
        let git = |args: &[&str]| {
            let git = Command::new("git").args(args).current_dir(root).output();
            assert!(git.unwrap().status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["add", "-A"]);
        let shown = root.to_string_lossy();
        let mut args = Vec::new();
        for change in changes {
            match change {
                Untracked(rel, body) => write(&root.join(rel), body),
                Gone(rel) => remove(&root.join(rel)),
                Committed => {
                    let who = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
                    git(&[&who[..], &["commit", "-q", "--no-gpg-sign", "-m", "t"]].concat());
                }
                Args(given) => args.extend(given.iter().map(|a| a.replace("<root>", &shown))),
                Write(..) | Append(..) | Swap(..) | Without(_) => {}
            }
        }
        let ctx = Ctx {
            root: root.to_owned(),
            args,
        };
        let check = checks.iter().find(|c| c.0 == name).unwrap().1(&ctx);
        let last = match check.cannot_run {
            Some(why) => Some(format!("cannot run: {why}")),
            None if check.findings.is_empty() => Some(format!("clean: {}", check.summary)),
            None => None,
        };
        let told = check.notes.into_iter().chain(check.findings).chain(last);
        told.map(|line| line.replace(&*shown, "<root>")).collect()
    }

    /// Runs every row on its own copy of `base`, then fails naming each that went wrong.
    pub fn verify(checks: &[Named], base: &[(&str, &str)], rows: &[Row]) {
        let mut failed = Vec::new();
        for (case, check, changes, want) in rows {
            let got = outcome(checks, base, check, changes);
            let same = |(got, want): (&String, &&str)| match want.strip_suffix('*') {
                Some(prefix) => got.starts_with(prefix),
                None => got == want,
            };
            if got.len() != want.len() || !got.iter().zip(*want).all(same) {
                failed.push(format!("[{check}: {case}]\n got {got:#?}\n want {want:#?}"));
            }
        }
        let count = failed.len();
        assert!(count == 0, "{count} row(s) failed:\n{}", failed.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::planted::{verify, Do::*, Row};
    use super::*;
    use serde_json::json;

    const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
    const CORPUS: &str = "usr/lib/mios/agent-pipe/tests/router_corpus.json";
    const SERVER: &str = "usr/lib/mios/agent-pipe/server.py";
    const ROUTER: &str = "src/mios-rs/mios-agent-pipe/src/routing/router.rs";
    const CHAT: &str = "src/mios-rs/mios-agent-pipe/src/routing/chat.rs";
    const KNOWLEDGE: &str = "usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py";
    const TREE: [(&str, &str); 7] = [
        (
            SSOT,
            "[pgvector]\nmemory_guard_mode = \"log\"\nmemguard_judge_mode = \"model\"\n[ai]\nendpoint = \"http://localhost:8080/v1\"\n",
        ),
        (
            SCHEMA,
            "CREATE TABLE IF NOT EXISTS account (\n  id bigint,\n  \"name\" text,\n  uid int,\n  -- a note\n  password_hash text,\n  gid int,\n  display text,\n  home_dir text,\n  shell text,\n  groups text,\n  is_admin bool\n);\nALTER TABLE account ADD COLUMN IF NOT EXISTS enabled bool;\n",
        ),
        (
            CORPUS,
            r#"[{"input": {"intent": " Chat "}}, {"input": "text"}]"#,
        ),
        (
            SERVER,
            "if intent == 'python': pass\npg.get(\"memory_guard_mode\", \"log\")\n",
        ),
        (
            ROUTER,
            "fn route() {\n    let to = match intent.as_str() {\n        \"chat\" if off => \"agent\",\n        \"Chat\" => to(\n            \"talk\",\n        ),\n        other => \"none\",\n    };\n}\n",
        ),
        (CHAT, "// intent == \"gone\"\nmod plan;\n#[cfg(test)]\nmod cases;\nfn a() { plan[\"intent\"] == \"chat\" }\n#[cfg(test)]\nmod tests {\n    fn b() { plan[\"intent\"] == \"launch\" }\n}\n"),
        (KNOWLEDGE, "MEMORY_GUARD_MODE = mode()\n"),
    ];
    const NOT_TOML: &str = "cannot run: failed to parse <root>/usr/share/mios/mios.toml: *";

    #[test]
    fn each_planted_fault_is_named_exactly() {
        const COLUMNS: &str = "account-column-parity";
        const INTENTS: &str = "router-intent-coverage";
        const MEMORY: &str = "memory-poisoning-scan";
        const ENDPOINT: &str = "ai-endpoint-local";
        const SECRETS: &str = "secret-handling";
        const COLUMNS_OK: &[&str] = &["clean: the account schema has every projected column"];
        const INTENTS_OK: &[&str] = &["clean: every routed intent has a corpus row"];
        const ENDPOINT_OK: &[&str] = &["clean: the vendor [ai].endpoint is local"];
        const SECRETS_OK: &[&str] = &["clean: no secret shape or plaintext temp secret found"];
        const LAUNCH: &[&str] =
            &["unmapped intent: launch in src/mios-rs/mios-agent-pipe/src/routing/router.rs"];

        // The shapes are assembled here so that this file holds none.
        let body = "Ab1+".repeat(16);
        let block = |label: &str| format!("-----BEGIN {label} KEY-----\r\n{body}\r\n");
        let private = block("RSA PRIVATE");
        let public = block("PGP PUBLIC");
        let both = format!("{public}{private}");
        let header = "-----BEGIN RSA PRIVATE KEY-----\nshort\n".to_owned();
        let url = format!("postgres://user:{}@db/x", "pass-word");
        let taken_out = "postgres://user:[REDACTED]@db/x\n";
        let github = format!("ghp_{}", "a1".repeat(18));
        let gitlab = format!("glpat-{}", "a1".repeat(10));
        let aws = format!("AKIA{}", "A1".repeat(8));
        let temp = "$env:TEMP mios-secrets.env";
        let key_found = &["a.pem: contains un-allowlisted Private Key block"][..];
        let token_found = &["a.txt: contains hardcoded API secret token"][..];

        let rows: &[Row] = &[
            ("every column", COLUMNS, &[], COLUMNS_OK),
            (
                "a column that is only a comment",
                COLUMNS,
                &[Swap(SCHEMA, "  uid", "  -- uid")],
                &["Account schema missing column(s) required by consumer projections: ['uid']"],
            ),
            (
                "a quoted name and an added column, both gone",
                COLUMNS,
                &[Swap(SCHEMA, "\"name\"", "-- name"), Swap(SCHEMA, "enabled", "on_")],
                &["Account schema missing column(s) required by consumer projections: ['enabled', 'name']"],
            ),
            (
                "no account table",
                COLUMNS,
                &[Write(SCHEMA, "CREATE TABLE other (\n  uid int\n);\n")],
                &["Account schema missing column(s) required by consumer projections: ['display', 'enabled', 'gid', 'groups', 'home_dir', 'is_admin', 'name', 'password_hash', 'shell', 'uid']"],
            ),
            (
                "a tree that never had the schema",
                COLUMNS,
                &[Without(SCHEMA)],
                &["clean: skipped: this tree has no account schema"],
            ),
            (
                "the schema deleted",
                COLUMNS,
                &[Gone(SCHEMA)],
                &["cannot run: usr/share/mios/postgres/schema-init.sql is tracked but missing*"],
            ),
            (
                "a schema that cannot be read",
                COLUMNS,
                &[Without(SCHEMA), Write("usr/share/mios/postgres/schema-init.sql/x", "")],
                &["cannot run: <root>/usr/share/mios/postgres/schema-init.sql: Is a directory*"],
            ),
            ("every intent", INTENTS, &[], INTENTS_OK),
            ("an arm without a row", INTENTS, &[Swap(ROUTER, "Chat", "Launch")], LAUNCH),
            ("one of several in an arm", INTENTS, &[Swap(ROUTER, "\"Chat\" =>", "\"chat\"\n        | \"launch\" =>")], LAUNCH),
            (
                "a comparison and a new file",
                INTENTS,
                &[
                    Swap(CHAT, "== \"chat\"", "!= \"bogus\""),
                    Untracked("src/mios-rs/mios-agent-pipe/src/chat/new.rs", "fn c() -> bool {\n    plan.get(\"intent\").and_then(Value::as_str) == Some(\"extra\")\n}\n"),
                ],
                &[
                    "unmapped intent: bogus in src/mios-rs/mios-agent-pipe/src/routing/chat.rs",
                    "unmapped intent: extra in src/mios-rs/mios-agent-pipe/src/chat/new.rs",
                ],
            ),
            (
                "a member of a list",
                INTENTS,
                &[Write(ROUTER, "fn r() {\n    [\"chat\", \"launch\"].contains(&intent.as_str())\n}\n")],
                LAUNCH,
            ),
            (
                "a pattern of matches!",
                INTENTS,
                &[Write(ROUTER, "fn r() {\n    matches!(plan.intent.as_deref(), Some(\"chat\") | Some(\"launch\"))\n}\n")],
                LAUNCH,
            ),
            (
                "a test file routes nothing",
                INTENTS,
                &[Write("src/mios-rs/mios-agent-pipe/src/routing/chat/cases.rs", "fn t() { intent == \"launch\" }\n")],
                INTENTS_OK,
            ),
            (
                "a corpus of something else",
                INTENTS,
                &[Write(CORPUS, r#"["chat"]"#)],
                &["cannot run: <root>/usr/lib/mios/agent-pipe/tests/router_corpus.json: invalid type*"],
            ),
            (
                "no router",
                INTENTS,
                &[Without(ROUTER)],
                &["cannot run: no router under src/mios-rs/mios-agent-pipe/src"],
            ),
            (
                "the router deleted",
                INTENTS,
                &[Gone(ROUTER)],
                &["cannot run: src/mios-rs/mios-agent-pipe/src/routing/router.rs is tracked but missing*"],
            ),
            (
                "a tree that never had the corpus",
                INTENTS,
                &[Without(CORPUS)],
                &["clean: skipped: this tree has no router corpus"],
            ),
            (
                "the corpus deleted",
                INTENTS,
                &[Gone(CORPUS)],
                &["cannot run: usr/lib/mios/agent-pipe/tests/router_corpus.json is tracked but missing*"],
            ),
            (
                "guard on",
                MEMORY,
                &[],
                &["clean: memory-poisoning scan enabled (mode=log, judge=model) matching SSOT"],
            ),
            (
                "guard that strips",
                MEMORY,
                &[Swap(SSOT, "\"log\"", "\" Strip \"")],
                &["clean: memory-poisoning scan enabled (mode=strip, judge=model) matching SSOT"],
            ),
            (
                "guard that rejects",
                MEMORY,
                &[Swap(SSOT, "\"log\"", "\"reject\"")],
                &["clean: memory-poisoning scan enabled (mode=reject, judge=model) matching SSOT"],
            ),
            (
                "guard off",
                MEMORY,
                &[Swap(SSOT, "\"log\"", "\"off\"")],
                &["Violation: [pgvector].memory_guard_mode in SSOT is 'off'; must be 'log', 'strip', or 'reject'"],
            ),
            (
                "guard not declared",
                MEMORY,
                &[Swap(SSOT, "memory_guard_mode", "other")],
                &["Violation: [pgvector].memory_guard_mode in SSOT is ''; must be 'log', 'strip', or 'reject'"],
            ),
            (
                "no judge",
                MEMORY,
                &[Swap(SSOT, "\"model\"", "\"none\"")],
                &["Violation: [pgvector].memguard_judge_mode in SSOT is 'none'; must be 'model'"],
            ),
            (
                "guard off in the memory module",
                MEMORY,
                &[Write(KNOWLEDGE, "x = 1\nMEMORY_GUARD_MODE = 'off'\n")],
                &["Violation: knowledge.py hardcodes MEMORY_GUARD_MODE = 'off' while SSOT declares active mode"],
            ),
            (
                "guard off as the server's fallback",
                MEMORY,
                &[Swap(SERVER, "\"log\"", "\"off\"")],
                &["Violation: server.py falls back to memory_guard_mode = 'off' while SSOT declares active mode"],
            ),
            (
                "the memory module deleted",
                MEMORY,
                &[Gone(KNOWLEDGE)],
                &["cannot run: usr/lib/mios/agent-pipe/mios_pipe/memory/knowledge.py is tracked but missing*"],
            ),
            (
                "no SSOT",
                MEMORY,
                &[Without(SSOT)],
                &["cannot run: SSOT mios.toml is missing"],
            ),
            ("an SSOT that is not TOML", MEMORY, &[Write(SSOT, "[pgvector\n")], &[NOT_TOML]),
            ("a local endpoint", ENDPOINT, &[], ENDPOINT_OK),
            (
                "a local address",
                ENDPOINT,
                &[Swap(SSOT, "localhost:8080", "127.0.0.1")],
                ENDPOINT_OK,
            ),
            (
                "an endpoint elsewhere",
                ENDPOINT,
                &[Swap(SSOT, "http://localhost:8080", "https://ai.example.invalid")],
                &["[ai].endpoint is https://ai.example.invalid/v1: the VENDOR default must stay local (ADR-0016 D5). Point it off-box in /etc/mios, never in the shipped SSOT"],
            ),
            (
                "an empty endpoint",
                ENDPOINT,
                &[Swap(SSOT, "http://localhost:8080/v1", "")],
                &["[ai].endpoint is empty -- every client resolves MIOS_AI_ENDPOINT from it"],
            ),
            (
                "no SSOT",
                ENDPOINT,
                &[Without(SSOT)],
                &["cannot run: <root>/usr/share/mios/mios.toml: No such file*"],
            ),
            ("no secret", SECRETS, &[], SECRETS_OK),
            ("a private key", SECRETS, &[Write("a.pem", &private)], key_found),
            ("a private key after a public one", SECRETS, &[Write("a.pem", &both)], key_found),
            ("a public key", SECRETS, &[Write("a.pem", &public)], SECRETS_OK),
            ("a key header alone", SECRETS, &[Write("a.pem", &header)], SECRETS_OK),
            (
                "a password in a connection string",
                SECRETS,
                &[Write("c.conf", &url)],
                &["c.conf: contains hardcoded database password connection string"],
            ),
            (
                "a password beside one that a log filter took out",
                SECRETS,
                &[Write("c.conf", &format!("{taken_out}{url}"))],
                &["c.conf: contains hardcoded database password connection string"],
            ),
            ("a password that a log filter took out", SECRETS, &[Write("c.conf", taken_out)], SECRETS_OK),
            ("one vendor's token", SECRETS, &[Write("a.txt", &github)], token_found),
            ("another vendor's token", SECRETS, &[Write("a.txt", &gitlab)], token_found),
            ("an access key id", SECRETS, &[Untracked("a.txt", &aws)], token_found),
            (
                "secrets in the temporary folder, in an exempt path too",
                SECRETS,
                &[Write("tests/x.ps1", temp), Write("a.ps1", temp)],
                &[
                    "a.ps1: writes/reads secrets in plaintext %TEMP%\\mios-secrets.env",
                    "tests/x.ps1: writes/reads secrets in plaintext %TEMP%\\mios-secrets.env",
                ],
            ),
            (
                "secret shapes where they are allowed",
                SECRETS,
                &[
                    Write("tests/b.pem", &private),
                    Write("scratch/b.pem", &private),
                    Write(".agents/b.pem", &private),
                    Write("tasks.jsonl", &url),
                    Write("usr/share/doc/mios/reference/audit-security.md", &url),
                    Write("usr/share/doc/mios/reference/audit-deploy-plane.md", &url),
                    Write("root/d.txt", &github),
                    Write("d.png", &github),
                ],
                SECRETS_OK,
            ),
            (
                "no tree",
                SECRETS,
                &[Gone("")],
                &["cannot run: <root>: No such file*"],
            ),
        ];
        verify(CHECKS, &TREE, rows);
    }

    #[test]
    fn a_credential_literal_is_found_in_every_way_yaml_can_write_it() {
        const FOUND: &[&str] = &[
            "pod.yaml: Kubernetes env API_TOKEN contains a credential-shaped literal <redacted>",
        ];
        const CLEAN: &[&str] = &["clean: no secret shape or plaintext temp secret found"];
        const UNREAD: &[&str] = &["pod.yaml: cannot parse Kubernetes YAML for credential checks"];

        let value = "a1".repeat(16);
        let (half, rest) = value.split_at(16);
        let pod = |block: &str| {
            format!("apiVersion: v1\nkind: Pod\nspec:\n  containers:\n  - name: c # c\n{block}\n---\nother: [1, 'a']\n")
        };
        let env = |name: &str, value: &str| {
            pod(&format!(
                "    env:\n    - name: {name}\n      value: {value}"
            ))
        };
        let object = |list: &str, entry: serde_json::Value| json!({"apiVersion": "v1", "kind": "Pod", "spec": {list: [{"name": "c", "env": [entry]}]}});
        let literal = json!({"name": "API_TOKEN", "value": value});
        let from = |source: &str| json!({"name": "API_TOKEN", "valueFrom": {source: {"name": "c", "key": "token"}}});
        let mut digests = object("containers", json!({"name": "A", "value": "b"}));
        digests["metadata"] = json!({"annotations": {"example.invalid/SandboxID": value}});
        digests["spec"]["containers"][0]["image"] =
            json!(format!("example.invalid/image@sha256:{value}"));

        let cases: [(&str, String, &[&str]); 45] = [
            ("a plain value", env("API_TOKEN", &value), FOUND),
            (
                "quoted, value first",
                pod(&format!("    env:\n      - value: '{value}'\n        name: \"API_TOKEN\"\n")),
                FOUND,
            ),
            (
                "JSON in a line",
                pod(&format!("    env: [{{\"name\":\"API_TOKEN\",\"value\":\"{value}\"}}]")),
                FOUND,
            ),
            (
                "brackets over lines",
                pod(&format!("    env: [{{name: API_TOKEN,\n value: {value} # c\n }},]")),
                FOUND,
            ),
            (
                "a folded block",
                pod(&format!("    env:\n    - name: API_TOKEN\n      value: >-\n        {value}\n")),
                FOUND,
            ),
            (
                "an escaped line end",
                pod(&format!("    env:\n    - name: API_TOKEN\n      value: \"{half}\\\n         {rest}\"")),
                FOUND,
            ),
            (
                "aliases",
                pod(&format!("    x: &v {value}\n    env: &e\n    - {{name: API_TOKEN, value: *v}}\n    y: *e")),
                FOUND,
            ),
            ("a JSON document", object("containers", literal.clone()).to_string(), FOUND),
            ("an init container", object("initContainers", literal.clone()).to_string(), FOUND),
            (
                "an ephemeral container",
                object("ephemeralContainers", literal.clone()).to_string(),
                FOUND,
            ),
            (
                "a pod in a list",
                json!({"apiVersion": "v1", "kind": "List", "items": [object("containers", literal.clone())]}).to_string(),
                FOUND,
            ),
            (
                "a second document",
                format!("apiVersion: v1\nkind: Pod\nspec: {{}}\n---\n{}", object("containers", literal.clone())),
                FOUND,
            ),
            ("a value of other characters", env("API_TOKEN", &"Ab1_".repeat(10)), FOUND),
            (
                "a password",
                env("DB_PASSWORD", &value),
                &["pod.yaml: Kubernetes env DB_PASSWORD contains a credential-shaped literal <redacted>"],
            ),
            (
                "env outside a Kubernetes object",
                json!({"unrelated": {"env": [literal]}}).to_string(),
                CLEAN,
            ),
            (
                "an object without a kind",
                env("API_TOKEN", &value).replace("kind: Pod\n", ""),
                CLEAN,
            ),
            ("a reference to a secret", object("containers", from("secretKeyRef")).to_string(), CLEAN),
            (
                "a reference to a setting",
                object("containers", from("configMapKeyRef")).to_string(),
                CLEAN,
            ),
            ("digests outside env", digests.to_string(), CLEAN),
            ("a switch", env("ENABLE_TOKEN", &value), CLEAN),
            ("a switch that is on", env("ENABLE_API_KEYS", "true"), CLEAN),
            ("a limit", env("MAX_TOKENS", &value), CLEAN),
            ("a limit in a longer name", env("MAX_TOKENS_PER_API_KEY", &value), CLEAN),
            ("a count", env("MODEL_TOKENS", &value), CLEAN),
            ("a digest", env("IMAGE_DIGEST", &value), CLEAN),
            ("a count of secrets", env("SECRET_TOKENS", &value), CLEAN),
            ("a number of tokens", env("NUM_TOKEN", &value), CLEAN),
            ("a limit by its ending", env("TOKEN_LIMIT", &value), CLEAN),
            ("a switch by its ending", env("TOKEN_ENABLED", &value), CLEAN),
            (
                "a path",
                env("TOKENIZER_MODEL", "/usr/share/mios/models/long-tokenizer-fixture.json"),
                CLEAN,
            ),
            (
                "a fixture's marker",
                env("API_TOKEN", "DUMMY_PUBLIC_FIXTURE_NOT_A_SECRET"),
                CLEAN,
            ),
            ("a number", env("API_TOKEN", "123456789012345678901234567890"), CLEAN),
            ("words", env("API_TOKEN", "two words of twenty four letters"), CLEAN),
            ("an open bracket", pod("    env: ["), UNREAD),
            ("an open quote", pod("    env: \"x"), UNREAD),
            ("an alias of nothing", pod("    env: *missing"), UNREAD),
            ("two values", pod("    a: b: c"), UNREAD),
            ("a wrong indentation", pod("   env: x"), UNREAD),
            ("a tab", pod("\tenv: x"), UNREAD),
            ("a tag", pod("    env: !!str x"), UNREAD),
            ("text after a bracket", pod("    a: {b: c} d"), UNREAD),
            ("brackets without end", pod(&format!("    a: {}", "[".repeat(50_000))), UNREAD),
            ("lists too deep", pod(&format!("    a:\n    {}x", "- ".repeat(5_000))), UNREAD),
            (
                "a credential in what cannot be parsed",
                format!("apiVersion: v1\nkind: Pod\nspec: [\n# {value}"),
                UNREAD,
            ),
            ("not a manifest", "env: [".to_owned(), CLEAN),
        ];
        let plants: Vec<_> = cases
            .iter()
            .map(|(_, body, _)| [Write("pod.yaml", body)])
            .collect();
        let rows = cases.iter().zip(&plants);
        let rows: Vec<Row> = rows
            .map(|((case, _, want), plant)| (*case, "secret-handling", &plant[..], *want))
            .collect();
        verify(CHECKS, &[], &rows);
    }
}
