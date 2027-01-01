// AI-hint: Fails when a gate registration was dropped (an uncalled tools/check-*, an undispatched check_ function, a loss against HEAD) or a documented line count is far from the file's real one.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, tests/drift-gate-negatives.sh
use super::support::{at, repr_str, ssot, strings, text_lossy, Check, Ctx, SSOT};
use glob::Pattern;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

pub const CHECKS: &[super::Named] = &[
    ("check-registrations", |ctx| {
        let allow = std::env::var("MIOS_ALLOW_UNREGISTER").unwrap_or_default();
        registrations(ctx, &allow).unwrap_or_else(Check::cannot_run)
    }),
    ("check-doc-metrics", |ctx| {
        doc_metrics(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Every line ending as `\n`, as Python's text mode reads it.
pub(super) fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `str.splitlines()` of text that went through `newlines`.
pub(super) fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_terminator([
        '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

/// What git printed, or its complaint. Path listings are read by line, so a name git quotes
/// stays quoted and matches no glob.
pub(super) fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|e| format!("git could not be run in {}: {e}", root.display()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err(format!("git {} failed: {}", args.join(" "), why.trim()));
    }
    Ok(newlines(&String::from_utf8_lossy(&out.stdout)))
}

/// A tree to read: the worktree (None), the index ("") or a commit.
struct Source<'a> {
    root: &'a Path,
    rev: Option<&'a str>,
}

impl Source<'_> {
    fn files(&self) -> Result<BTreeSet<String>, String> {
        let listing = match self.rev {
            None => git(
                self.root,
                &["ls-files", "--cached", "--others", "--exclude-standard"],
            ),
            Some("") => git(self.root, &["ls-files", "--cached"]),
            Some(rev) => git(self.root, &["ls-tree", "-r", "--name-only", rev]),
        }?;
        Ok(lines(&listing).map(str::to_owned).collect())
    }

    fn read(&self, rel: &str) -> Option<String> {
        match self.rev {
            None => text_lossy(&self.root.join(rel)).ok().map(|t| newlines(&t)),
            Some(rev) => git(self.root, &["show", &format!("{rev}:{rel}")]).ok(),
        }
    }
}

/// `[tests.registration]`.
struct Settings {
    gate: String,
    harness: String,
    tool_globs: Vec<Pattern>,
    consumers: Vec<Pattern>,
    not_consumers: Vec<String>,
    exempt: Vec<String>,
}

impl Settings {
    fn read(root: &Path) -> Result<Settings, String> {
        let doc = ssot(root)?;
        let table = at(&doc, "tests.registration").ok_or("no such table")?;
        let path = |key: &str| {
            let value = table.get(key).and_then(toml::Value::as_str);
            value.map(str::to_owned).ok_or(format!("no {key}"))
        };
        let globs = |key: &str| {
            let globs = strings(table, key);
            if globs.is_empty() {
                return Err(format!("no {key}"));
            }
            globs
                .iter()
                .map(|g| Pattern::new(g).map_err(|e| format!("{key} {g}: {e}")))
                .collect()
        };
        Ok(Settings {
            gate: path("gate")?,
            harness: path("harness")?,
            tool_globs: globs("tool_globs")?,
            consumers: globs("consumers")?,
            not_consumers: strings(table, "not_consumers"),
            exempt: strings(table, "exempt"),
        })
    }
}

fn base(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The first group of every match.
fn names(pattern: &str, text: &str) -> Result<BTreeSet<String>, String> {
    let found = regex(pattern)?;
    let found = found.captures_iter(text).map(|c| c[1].to_owned());
    Ok(found.collect())
}

/// What the harness of negative tests holds.
pub(super) struct Negatives {
    pub defined: BTreeSet<String>,
    pub invoked: BTreeSet<String>,
    /// The checks that a test turns red.
    pub covered: BTreeSet<String>,
}

/// A helper that plants a fault for the check it is given: its name, its brackets, how a test
/// ends the call, and the steps without which it proves nothing, in their order.
type Helper = (
    &'static str,
    [&'static str; 2],
    &'static str,
    &'static [&'static str],
);
const HELPERS: &[Helper] = &[
    (
        "_ssot_plant_case",
        ["{", "}"],
        " ",
        &[
            r#"local check="$1" "#,
            r#"_neg_gate "$check" || die "#,
            r#"sed -i -E "$sedexpr" "$toml""#,
            r#"if _neg_gate "$check"; then"#,
            "die ",
            "fi",
            r#"cp -p "$backup" "$toml" && "#,
            r#"_neg_gate "$check" || die "#,
        ],
    ),
    (
        "_test_names_registry_readonly",
        ["(", ")"],
        " || die ",
        &[
            r#"local gate="$1" "#,
            "_names_fixture_gate() {",
            r#"MIOS_DRIFT_CHECK_ROOT="$fixture" bash "$ROOT/automation/98-drift-checks.sh" "$gate""#,
            "_names_fixture_gate >/dev/null || die ",
            r#"rm "$fixture/consumer.sh""#,
            r#"if output="$(_names_fixture_gate 2>&1)"; then"#,
            "die ",
            "fi",
            "printf ",
            "_names_fixture_gate >/dev/null || die ",
        ],
    ),
];

impl Negatives {
    pub fn read(harness: &str) -> Result<Negatives, String> {
        let mut covered = names(
            r#"(?:_neg_gate|\.sh"|"\$[A-Za-z_]\w*")[\s\\]+"?(check_[a-z0-9_]+)\b"#,
            harness,
        )?;
        covered.extend(by_helper(harness)?);
        Ok(Negatives {
            defined: names(r"(?m)^(test_[a-z0-9_]+)\(\)", harness)?,
            invoked: names(
                r"(?m)^[ \t]*(?:_run_test[ \t]+)?(test_[a-z0-9_]+)[ \t]*$",
                harness,
            )?,
            covered,
        })
    }
}

/// The checks that a test main() runs hands, by name, to a helper that still proves red and green.
fn by_helper(harness: &str) -> Result<BTreeSet<String>, String> {
    let none = Ok(BTreeSet::new());
    // Earlier fixtures embed a main() of their own.
    let Some((_, last)) = harness.rsplit_once("\nmain() {\n") else {
        return none;
    };
    let (main, after) = last.split_once("\n}\n").unwrap_or((last, ""));
    if !after.lines().any(|line| line == r#"main "$@""#) {
        return none;
    }
    let body = |name: &str, [open, close]: [&str; 2]| -> Vec<&str> {
        let start = format!("\n{name}() {open}\n");
        let block = harness.split_once(&start).map_or("", |(_, rest)| rest);
        let block = block.split_once(&format!("\n{close}"));
        block.map_or(vec![], |(block, _)| block.lines().map(str::trim).collect())
    };
    let braces = ["{", "}"];
    if !body("_run_test", braces).contains(&r#"( "$1" ) || rc=$?"#)
        || !body("_neg_gate", braces)
            .contains(&r#"bash "${ROOT}/automation/98-drift-checks.sh" "$1" 2>&1)""#)
    {
        return none;
    }
    let mut helpers = HELPERS.to_vec();
    helpers.retain(|(name, brackets, _, steps)| {
        let body = body(name, *brackets);
        let mut lines = body.iter();
        steps
            .iter()
            .all(|step| lines.any(|line| line.starts_with(step)))
    });
    let mut checks = names(r"(?m)^[ \t]*_run_test test_([a-z0-9_]+)[ \t]*$", main)?;
    checks.retain(|name| {
        let test = body(&format!("test_{name}"), braces);
        let first = test
            .iter()
            .find(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with("log "));
        first.is_some_and(|line| {
            helpers
                .iter()
                .any(|(helper, _, end, _)| line.starts_with(&format!("{helper} check_{name}{end}")))
        })
    });
    Ok(checks.iter().map(|name| format!("check_{name}")).collect())
}

struct Snapshot {
    tools: BTreeSet<String>,
    /// Text of each file that may call a tool, without its comment lines.
    consumers: BTreeMap<String, String>,
    defined: BTreeSet<String>,
    /// None when the gate has no main().
    dispatched: Option<BTreeSet<String>>,
    negatives: Negatives,
}

impl Snapshot {
    fn take(src: &Source, files: &BTreeSet<String>, cfg: &Settings) -> Result<Snapshot, String> {
        let any = |globs: &[Pattern], path: &str| globs.iter().any(|g| g.matches(path));
        let gate = src.read(&cfg.gate).unwrap_or_default();
        let harness = src.read(&cfg.harness).unwrap_or_default();
        let main = regex(r"(?ms)^main\(\) \{(.*?)^\}")?;
        let dispatch = r"(?m)^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)[ \t]*$";
        let consumers = files
            .iter()
            .filter(|rel| {
                !base(rel).starts_with("test_")
                    && !base(rel).starts_with("test-")
                    && !cfg.not_consumers.contains(rel)
                    && any(&cfg.consumers, rel)
            })
            .filter_map(|rel| {
                let text = src.read(rel)?;
                let active: Vec<_> = lines(&text)
                    .filter(|l| !l.trim_start().starts_with('#'))
                    .collect();
                Some((rel.clone(), active.join("\n")))
            })
            .collect();
        Ok(Snapshot {
            tools: files
                .iter()
                .filter(|f| any(&cfg.tool_globs, f))
                .cloned()
                .collect(),
            consumers,
            defined: names(r"(?m)^(check_[a-z0-9_]+)\(\)", &gate)?,
            dispatched: main
                .captures(&gate)
                .map(|body| names(dispatch, &body[1]))
                .transpose()?,
            negatives: Negatives::read(&harness)?,
        })
    }
}

/// `tree` (default): the worktree is self-consistent. `staged`: the index is, and it lost no
/// registration that HEAD had. `allow` lists deliberate removals, separated by commas.
fn registrations(ctx: &Ctx, allow: &str) -> Result<Check, String> {
    let root = &ctx.root;
    let mode = ctx.args.first().map_or("tree", String::as_str);
    let rev = match mode {
        "tree" => None,
        "staged" => Some(""),
        _ => return Err("usage: check-registrations tree|staged".into()),
    };
    let cfg = Settings::read(root)
        .map_err(|e| format!("cannot read [tests.registration] from {SSOT}: {e}"))?;
    let src = Source { root, rev };
    let files = src.files()?;
    if files.is_empty() {
        return Err(format!("git listed no file in {}", root.display()));
    }
    let cur = Snapshot::take(&src, &files, &cfg)?;
    let none = BTreeSet::new();
    let dispatched = cur.dispatched.as_ref().unwrap_or(&none);

    let mut out = Vec::new();
    if cur.dispatched.is_none() {
        out.push(format!(
            "{}: main() not found -- the dispatch list is the subject",
            cfg.gate
        ));
    }
    for tool in &cur.tools {
        let name = base(tool);
        let mut others = cur.consumers.iter().filter(|(rel, _)| *rel != tool);
        if !cfg.exempt.iter().any(|e| e == name) && !others.any(|(_, text)| text.contains(name)) {
            out.push(format!(
                "{tool} is called by nothing (no gate, Justfile target or script names it)"
            ));
        }
    }
    for check in cur.defined.difference(dispatched) {
        out.push(format!(
            "{check} is defined in {} but not dispatched from main()",
            cfg.gate
        ));
    }
    // A repository without a commit has nothing to have lost.
    if rev.is_some() && git(root, &["rev-parse", "-q", "--verify", "HEAD"]).is_ok() {
        let head = Source {
            root,
            rev: Some("HEAD"),
        };
        let had = head.files()?;
        for subject in [&cfg.gate, &cfg.harness] {
            if had.contains(subject) && head.read(subject).is_none() {
                return Err(format!("{subject} cannot be read at HEAD"));
            }
        }
        let prev = Snapshot::take(&head, &had, &cfg)?;
        for check in prev.dispatched.iter().flatten() {
            if !dispatched.contains(check) {
                out.push(format!("{check} was dispatched at HEAD and is no longer"));
            }
        }
        for check in prev.negatives.covered.difference(&cur.negatives.covered) {
            if dispatched.contains(check) {
                out.push(format!("negative test coverage of {check} was dropped"));
            }
        }
        for test in prev.negatives.invoked.difference(&cur.negatives.invoked) {
            out.push(format!("{test} was invoked at HEAD and is no longer"));
        }
        for tool in prev.tools.difference(&cur.tools) {
            out.push(format!("{tool} existed at HEAD and is gone"));
        }
    }

    let allow: Vec<_> = allow.split(',').map(str::trim).collect();
    out.retain(|f| !allow.iter().any(|a| !a.is_empty() && f.contains(a)));
    for finding in &mut out {
        finding.insert_str(0, "registration lost: ");
    }
    if !out.is_empty() {
        out.push(
            "a whole-file rewrite by a concurrent writer drops registrations; restore them, \
             or name a deliberate removal in MIOS_ALLOW_UNREGISTER"
                .into(),
        );
    }
    let summary = format!(
        "{mode}: {} tool(s) called, {} check(s) dispatched, none lost",
        cur.tools.len(),
        dispatched.len()
    );
    Ok(Check::of(out, summary))
}

/// A line count claimed after a path: the value and the words that claim it.
type Claim = (f64, String);

/// Finds count claims written after a path mention.
struct Claims {
    path: Regex,
    count: Regex,
    window: usize,
}

impl Claims {
    fn new(window: usize) -> Result<Claims, String> {
        Ok(Claims {
            path: regex(
                r"[\w./-]+\.(?:py|sh|rs|toml|md|yaml|yml|json|container|service|js|c|h)\b",
            )?,
            // The first group stands before the claim and the last after it: neither is part of it.
            count: regex(
                r#"(?i)(^|[^\w.])~?([0-9][0-9,]*(?:\.[0-9]+)?)\s*(k)?\s*(?:(?:-|\s)?(lines?|ln|loc)\b|($|[)\s,;."']))"#,
            )?,
            window,
        })
    }

    /// The claims of one line, each with the path it is bound to: the nearest one before it.
    fn of<'a>(&self, line: &'a str) -> Result<Vec<(&'a str, Claim)>, String> {
        let mut found = Vec::new();
        for path in self.path.find_iter(line) {
            let tail = &line[path.end()..];
            let cut = tail.char_indices().nth(self.window);
            let tail = &tail[..cut.map_or(tail.len(), |(i, _)| i)];
            let tail = &tail[..self.path.find(tail).map_or(tail.len(), |next| next.start())];
            let mut from = 0;
            while let Some(c) = self.count.captures_at(tail, from) {
                let start = c.get(1).map_or(0, |m| m.end());
                let whole = c.get(0).map_or(tail.len(), |m| m.end());
                from = c.get(5).map_or(whole, |m| m.start());
                let thousands = c.get(3).is_some();
                if thousands || c.get(4).is_some() {
                    let number: f64 = c[2]
                        .replace(',', "")
                        .parse()
                        .map_err(|e| format!("{}: {e}", &c[2]))?;
                    let value = number * if thousands { 1000.0 } else { 1.0 };
                    found.push((path.as_str(), (value, tail[start..from].trim().to_owned())));
                }
            }
        }
        Ok(found)
    }
}

/// Python's repr of a claim, whose only characters it escapes are non-ASCII spaces.
fn quoted(claim: &str) -> String {
    let mut out = String::new();
    for c in repr_str(claim).chars() {
        match u32::from(c) {
            code @ 0x80..=0xff if c.is_whitespace() => out.push_str(&format!("\\x{code:02x}")),
            code @ 0x100.. if c.is_whitespace() => out.push_str(&format!("\\u{code:04x}")),
            _ => out.push(c),
        }
    }
    out
}

/// `sum(1 for _ in open(path, "rb"))`.
fn line_count(path: &Path) -> Result<usize, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let ends = bytes.iter().filter(|b| **b == b'\n').count();
    Ok(ends + usize::from(bytes.last().is_some_and(|b| *b != b'\n')))
}

fn doc_metrics(root: &Path) -> Result<Check, String> {
    let doc = ssot(root)?;
    let cfg = at(&doc, "drift.doc_metrics").ok_or(format!("no [drift.doc_metrics] in {SSOT}"))?;
    let tolerance = match cfg.get("tolerance_pct") {
        None => 25.0,
        Some(v) => v
            .as_float()
            .or_else(|| v.as_integer().map(|i| i as f64))
            .ok_or("[drift.doc_metrics].tolerance_pct is not a number")?,
    } / 100.0;
    let window = match cfg.get("window_chars") {
        None => 90,
        Some(v) => v
            .as_integer()
            .and_then(|i| usize::try_from(i).ok())
            .ok_or("[drift.doc_metrics].window_chars is not a length")?,
    };
    let marker = cfg
        .get("exempt_marker")
        .and_then(toml::Value::as_str)
        .unwrap_or("doc-metric: ignore");
    let globs = match cfg.get("scan_globs") {
        None => vec!["*.md".to_owned()],
        Some(_) => strings(cfg, "scan_globs"),
    };
    let roots = strings(cfg, "scan_roots");

    let listing = git(root, &["ls-files"])?;
    let files: BTreeSet<&str> = lines(&listing).collect();
    let mut by_base: HashMap<&str, Vec<&str>> = HashMap::new();
    for file in &files {
        by_base.entry(base(file)).or_default().push(file);
    }
    let holds = |root: &String, file: &str| {
        let inside = file.strip_prefix(root.trim_end_matches('/'));
        file == root || inside.is_some_and(|rest| rest.starts_with('/'))
    };
    let mut docs: Vec<_> = files.iter().collect();
    docs.retain(|f| globs.iter().any(|g| f.ends_with(g.trim_start_matches('*'))));
    if let Some(empty) = roots.iter().find(|r| !docs.iter().any(|f| holds(r, f))) {
        return Err(format!(
            "[drift.doc_metrics].scan_roots: {empty} holds no tracked document"
        ));
    }
    docs.retain(|f| roots.iter().any(|r| holds(r, f)));
    if docs.is_empty() {
        return Err("[drift.doc_metrics].scan_roots names no tracked document".into());
    }

    let claims = Claims::new(window)?;
    let mut bad = Vec::new();
    for doc in &docs {
        let text = text_lossy(&root.join(doc)).map_err(|e| format!("{doc}: {e}"))?;
        let text = newlines(&text);
        let mut marked = false;
        for (i, line) in lines(&text).enumerate() {
            let marked_above = std::mem::replace(&mut marked, line.contains(marker));
            if marked || marked_above {
                continue;
            }
            for (token, (value, raw)) in claims.of(line)? {
                let target = match by_base.get(base(token)).map(Vec::as_slice) {
                    _ if files.contains(token) => token,
                    Some([only]) => only,
                    _ => continue,
                };
                let real = line_count(&root.join(target))?;
                if real > 0 && (value - real as f64).abs() / real as f64 > tolerance {
                    bad.push(format!(
                        "{doc}:{}: {target} claimed {} (~{:.0}) but has {real} lines",
                        i + 1,
                        quoted(&raw),
                        value.trunc()
                    ));
                }
            }
        }
    }
    let summary = format!(
        "doc metric claims match real line counts ({} docs scanned)",
        docs.len()
    );
    Ok(Check::of(bad, summary))
}

/// Test trees and the table runner of the registry checks.
#[cfg(test)]
pub(super) mod fixture {
    use crate::port::support::Check;
    use std::path::Path;
    use std::process::Command;

    /// One change planted in a test tree.
    pub enum Edit<'a> {
        Put(&'a str, &'a str),
        /// In this file, this text becomes that one; the text must be there.
        Swap(&'a str, &'a str, &'a str),
        Del(&'a str),
        /// Git loses the content this path has at HEAD.
        Lose(&'a str),
    }
    pub use Edit::{Del, Lose, Put, Swap};

    pub fn write(root: &Path, path: &str, body: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    pub fn run_git(root: &Path, args: &[&str]) -> String {
        let git = Command::new("git").arg("-C").arg(root).args(args).output();
        let git = git.unwrap();
        assert!(git.status.success(), "git {args:?}: {git:?}");
        String::from_utf8(git.stdout).unwrap()
    }

    pub fn commit(root: &Path) {
        let who = ["user.name=t", "user.email=t@t", "commit.gpgsign=false"];
        let who = who.iter().flat_map(|v| ["-c", v]);
        run_git(
            root,
            &who.chain(["commit", "-qm", "base"]).collect::<Vec<_>>(),
        );
    }

    pub fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for (path, body) in files {
            write(tmp.path(), path, body);
        }
        tmp
    }

    pub fn plant(root: &Path, edits: &[Edit]) {
        for edit in edits {
            match edit {
                Put(path, body) => write(root, path, body),
                Swap(path, from, to) => {
                    let body = std::fs::read_to_string(root.join(path)).unwrap();
                    assert!(body.contains(from), "{path} has no {from:?}");
                    write(root, path, &body.replace(from, to));
                }
                Del(path) if root.join(path).is_dir() => {
                    std::fs::remove_dir_all(root.join(path)).unwrap();
                }
                Del(path) => std::fs::remove_file(root.join(path)).unwrap(),
                Lose(path) => {
                    let blob = run_git(root, &["rev-parse", &format!("HEAD:{path}")]);
                    let (dir, name) = blob.trim().split_at(2);
                    let object = root.join(".git/objects").join(dir).join(name);
                    std::fs::remove_file(object).unwrap();
                }
            }
        }
    }

    /// Everything a check says, with the tree's own path as ROOT.
    pub fn said(check: Check, root: &Path) -> Vec<String> {
        let mut out = check.findings;
        out.extend(check.notes);
        match check.cannot_run {
            Some(why) => out.push(format!("cannot run: {why}")),
            None if out.is_empty() => out.push(format!("ok: {}", check.summary)),
            None => {}
        }
        let root = root.to_str().unwrap();
        out.iter().map(|line| line.replace(root, "ROOT")).collect()
    }

    /// The rows of a table that did not say what they should.
    #[derive(Default)]
    pub struct Rows(Vec<String>);

    impl Rows {
        /// `want` line by line; one that ends in `*` is a beginning.
        pub fn row(&mut self, name: &str, got: &[String], want: &[&str]) {
            let same = |(got, want): (&String, &&str)| match want.strip_suffix('*') {
                Some(start) => got.starts_with(start),
                None => got == want,
            };
            if got.len() != want.len() || !got.iter().zip(want).all(same) {
                self.0
                    .push(format!("{name}\n  got  {got:#?}\n  want {want:#?}"));
            }
        }

        pub fn done(self) {
            assert!(self.0.is_empty(), "failed rows:\n{}", self.0.join("\n"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    const GATE: &str =
        "check_a() {\n    python3 tools/check-a.py\n}\nmain() {\n    _run_check check_a\n}\n";
    const HARNESS: &str = "test_a() {\n    _neg_gate check_a\n}\n_run_test test_a\n";
    const REGISTRATION: &str = "[tests.registration]\ngate = \"gate.sh\"\nharness = \"neg.sh\"\ntool_globs = [\"tools/check-*.py\"]\nconsumers = [\"*.sh\", \"tools/*.py\"]\n";
    const HINT: &str = "a whole-file rewrite by a concurrent writer drops registrations; restore them, or name a deliberate removal in MIOS_ALLOW_UNREGISTER";
    const ORPHAN: &str = "registration lost: tools/check-b.py is called by nothing (no gate, Justfile target or script names it)";
    const UNCALLED: &str = "registration lost: tools/check-a.py is called by nothing (no gate, Justfile target or script names it)";
    const NOT_IN_MAIN: &str =
        "registration lost: check_a is defined in gate.sh but not dispatched from main()";
    const NOT_DISPATCHED: &str =
        "registration lost: check_a was dispatched at HEAD and is no longer";
    const CLEAN_DOCS: &str = "ok: doc metric claims match real line counts (1 docs scanned)";
    const CLEAN_TREE: &str = "ok: tree: 1 tool(s) called, 1 check(s) dispatched, none lost";
    const CLEAN_INDEX: &str = "ok: staged: 1 tool(s) called, 1 check(s) dispatched, none lost";

    /// Name, the changes made after the first commit, the arguments, MIOS_ALLOW_UNREGISTER and
    /// what the check says.
    type Row = (
        &'static str,
        &'static [Edit<'static>],
        &'static [&'static str],
        &'static str,
        &'static [&'static str],
    );

    const REGISTRATIONS: &[Row] = &[
        ("a clean worktree", &[], &[], "", &[CLEAN_TREE]),
        ("a clean index", &[], &["staged"], "", &[CLEAN_INDEX]),
        ("a repository with no commit", &[Put(".git/HEAD", "ref: refs/heads/none\n"), Put("neg.sh", "")], &["staged"], "", &[CLEAN_INDEX]),
        (
            "a tool named only by itself and a comment, and a check main() does not run",
            &[
                Put("tools/check-b.py", "# check-b.py\nprint('check-b.py')\n"),
                Swap("gate.sh", "check_a() {", "check_b() {\n}\ncheck_a() {"),
            ],
            &["tree"],
            "",
            &[
                ORPHAN,
                "registration lost: check_b is defined in gate.sh but not dispatched from main()",
                HINT,
            ],
        ),
        ("a new tool nothing calls is staged", &[Put("tools/check-b.py", "")], &["staged"], "", &[ORPHAN, HINT]),
        (
            "a tool named only by a test and by a file that is no consumer",
            &[
                Put("tools/check-b.py", ""),
                Put("tools/test_b.py", "check-b.py"),
                Put("list.sh", "check-b.py"),
                Swap(SSOT, "consumers =", "not_consumers = [\"list.sh\"]\nconsumers ="),
            ],
            &[],
            "",
            &[ORPHAN, HINT],
        ),
        (
            "a tool that may stand alone",
            &[
                Put("tools/check-b.py", ""),
                Swap(SSOT, "consumers =", "exempt = [\"check-b.py\"]\nconsumers ="),
            ],
            &[],
            "",
            &["ok: tree: 2 tool(s) called, 1 check(s) dispatched, none lost"],
        ),
        ("a check main() runs without the wrapper", &[Swap("gate.sh", "_run_check check_a", "check_a")], &["staged"], "", &[CLEAN_INDEX]),
        (
            "a dropped dispatch",
            &[Swap("gate.sh", "    _run_check check_a\n", "")],
            &["staged"],
            "",
            &[NOT_IN_MAIN, NOT_DISPATCHED, HINT],
        ),
        (
            "a dropped dispatch that was meant",
            &[Swap("gate.sh", "    _run_check check_a\n", "")],
            &["staged"],
            " , check_a",
            &["ok: staged: 1 tool(s) called, 0 check(s) dispatched, none lost"],
        ),
        (
            "a dropped check, function and all",
            &[Put("gate.sh", "main() {\n}\n")],
            &["staged"],
            "",
            &[UNCALLED, NOT_DISPATCHED, HINT],
        ),
        (
            "a check dropped with its tool",
            &[Put("gate.sh", "main() {\n}\n"), Del("tools/check-a.py")],
            &["staged"],
            "",
            &[NOT_DISPATCHED, "registration lost: tools/check-a.py existed at HEAD and is gone", HINT],
        ),
        (
            "a deleted tool",
            &[Del("tools/check-a.py")],
            &["staged"],
            "",
            &["registration lost: tools/check-a.py existed at HEAD and is gone", HINT],
        ),
        (
            "a dropped negative test",
            &[Put("neg.sh", "")],
            &["staged"],
            "",
            &[
                "registration lost: negative test coverage of check_a was dropped",
                "registration lost: test_a was invoked at HEAD and is no longer",
                HINT,
            ],
        ),
        (
            "a gate without main()",
            &[Swap("gate.sh", "main() {", "start() {")],
            &[],
            "",
            &[
                "registration lost: gate.sh: main() not found -- the dispatch list is the subject",
                NOT_IN_MAIN,
                HINT,
            ],
        ),
        (
            "a file HEAD has and git cannot read",
            &[Put("neg.sh", ""), Lose("neg.sh")],
            &["staged"],
            "",
            &["cannot run: neg.sh cannot be read at HEAD"],
        ),
        ("an unknown mode", &[], &["head"], "", &["cannot run: usage: check-registrations tree|staged"]),
        ("a tree git cannot list", &[Del(".git")], &[], "", &["cannot run: git ls-files --cached --others --exclude-standard failed: *"]),
        (
            "no settings",
            &[Put(SSOT, "")],
            &[],
            "",
            &["cannot run: cannot read [tests.registration] from usr/share/mios/mios.toml: no such table"],
        ),
        (
            "no SSOT",
            &[Del(SSOT)],
            &[],
            "",
            &["cannot run: cannot read [tests.registration] from usr/share/mios/mios.toml: ROOT/usr/share/mios/mios.toml: No such file*"],
        ),
    ];

    const METRICS: &[Row] = &[
        ("a claim far off", &[Put("docs/a.md", "`server.py` is ~26k lines\n")], &[], "", &["docs/a.md:1: src/server.py claimed '~26k lines' (~26000) but has 1000 lines"]),
        (
            "every way to write a claim",
            &[Put("docs/a.md", "# x\n\nsrc/server.py (1,000 lines, 9k-ln, 2.5K)\nserver.py 7k\u{a0}lines, 8k\u{202f}ln\n`src/server.py`: 40 loc\n")],
            &[],
            "",
            &[
                "docs/a.md:3: src/server.py claimed '9k-ln' (~9000) but has 1000 lines",
                "docs/a.md:3: src/server.py claimed '2.5K' (~2500) but has 1000 lines",
                "docs/a.md:4: src/server.py claimed '7k\\xa0lines' (~7000) but has 1000 lines",
                "docs/a.md:4: src/server.py claimed '8k\\u202fln' (~8000) but has 1000 lines",
                "docs/a.md:5: src/server.py claimed '40 loc' (~40) but has 1000 lines",
            ],
        ),
        ("true and near claims", &[Put("docs/a.md", "`src/server.py` is 1,000 lines\nsrc/server.py (~1k), 1.2k\n")], &[], "", &[CLEAN_DOCS]),
        ("numbers that count no lines", &[Put("docs/a.md", "server.py (~1k), 26 users, v2.26k\n")], &[], "", &[CLEAN_DOCS]),
        (
            "exempt on its line and on the line above",
            &[Put("docs/a.md", "server.py ~26k <!-- doc-metric: ignore -->\n\n<!-- doc-metric: ignore -->\nserver.py ~26k\n")],
            &[],
            "",
            &[CLEAN_DOCS],
        ),
        (
            "claims bound to no tracked file",
            &[Put("docs/a.md", "gone.py 26k lines\nthe repo has 26k lines overall\n"), Put("b/two.py", "x\n"), Put("c/two.py", "x\n"), Put("docs/b.md", "two.py 26k lines\n")],
            &[],
            "",
            &["ok: doc metric claims match real line counts (2 docs scanned)"],
        ),
        (
            "a claim belongs to the nearest path before it",
            &[Put("docs/a.md", "server.py and src/one.py: 26k lines\n"), Put("src/one.py", "x\ny")],
            &[],
            "",
            &["docs/a.md:1: src/one.py claimed '26k lines' (~26000) but has 2 lines"],
        ),
        (
            "a claim past the window",
            &[Swap(SSOT, "scan_roots", "window_chars = 5\nscan_roots"), Put("docs/a.md", "server.py is about 26k lines\n")],
            &[],
            "",
            &[CLEAN_DOCS],
        ),
        (
            "the settings are read",
            &[
                Swap(SSOT, "scan_roots = [\"docs\"]", "scan_roots = [\"docs/b.txt\"]\nscan_globs = [\"*.txt\"]\ntolerance_pct = 1\nexempt_marker = \"skip me\""),
                Put("docs/b.txt", "server.py 1.1k\nserver.py 1.1k skip me\n"),
            ],
            &[],
            "",
            &["docs/b.txt:1: src/server.py claimed '1.1k' (~1100) but has 1000 lines"],
        ),
        ("no document under a scan root", &[Swap(SSOT, "[\"docs\"]", "[\"docs\", \"gone\"]")], &[], "", &["cannot run: [drift.doc_metrics].scan_roots: gone holds no tracked document"]),
        ("no scan root", &[Swap(SSOT, "[\"docs\"]", "[]")], &[], "", &["cannot run: [drift.doc_metrics].scan_roots names no tracked document"]),
        ("a tracked document that is gone", &[Del("docs/a.md")], &[], "", &["cannot run: docs/a.md: No such file*"]),
        ("a named file that is gone", &[Put("docs/a.md", "server.py 1k\n"), Del("src/server.py")], &[], "", &["cannot run: ROOT/src/server.py: No such file*"]),
        ("no settings", &[Put(SSOT, "")], &[], "", &["cannot run: no [drift.doc_metrics] in usr/share/mios/mios.toml"]),
        ("a tree git cannot list", &[Del(".git"), Put("docs/a.md", "src/server.py ~26k lines\n")], &[], "", &["cannot run: git ls-files failed: *"]),
    ];

    /// Every row that does not say what it should, on the clean tree with its changes. `stage` is
    /// how `git add` takes them.
    fn run(
        rows: &[Row],
        base: &[(&str, &str)],
        stage: &str,
        check: fn(&Ctx, &str) -> Result<Check, String>,
    ) {
        let mut table = Rows::default();
        for (name, edits, args, allow, want) in rows {
            let tmp = tree(base);
            let root = tmp.path();
            run_git(root, &["init", "-q"]);
            run_git(root, &["add", "-A"]);
            commit(root);
            plant(root, edits);
            if root.join(".git").exists() {
                run_git(root, &["add", stage, "."]);
            }
            let ctx = Ctx {
                root: root.to_owned(),
                args: args.iter().map(|a| (*a).to_owned()).collect(),
            };
            let check = check(&ctx, allow).unwrap_or_else(Check::cannot_run);
            table.row(name, &said(check, root), want);
        }
        table.done();
    }

    #[test]
    fn check_registrations_names_every_lost_registration() {
        let base = [
            (SSOT, REGISTRATION),
            ("gate.sh", GATE),
            ("neg.sh", HARNESS),
            ("tools/check-a.py", "# tools/check-b.py\n"),
        ];
        run(REGISTRATIONS, &base, "-A", registrations);
    }

    /// Two tests that reach their check through a helper, and all that makes the helpers prove it.
    const BY_HELPER: &str = r#"
_test_names_registry_readonly() (
    local gate="$1" fixture
    _names_fixture_gate() {
        MIOS_DRIFT_CHECK_ROOT="$fixture" bash "$ROOT/automation/98-drift-checks.sh" "$gate"
    }
    _names_fixture_gate >/dev/null || die "red"
    rm "$fixture/consumer.sh"
    if output="$(_names_fixture_gate 2>&1)"; then
        die "green"
    fi
    printf 'x' > "$fixture/consumer.sh"
    _names_fixture_gate >/dev/null || die "red"
)
_neg_gate() {
    _NEG_GATE_OUT="$(MIOS_DRIFT_ROOT="$ROOT" \
        bash "${ROOT}/automation/98-drift-checks.sh" "$1" 2>&1)"
}
_run_test() {
    ( "$1" ) || rc=$?
}
_ssot_plant_case() {
    local check="$1" what="$2" sedexpr="$3"
    _neg_gate "$check" || die "red"
    sed -i -E "$sedexpr" "$toml"
    if _neg_gate "$check"; then
        die "green"
    fi
    cp -p "$backup" "$toml" && rm -f "$backup"
    _neg_gate "$check" || die "red"
}
test_one() {
    log "One"
    # a comment
    _ssot_plant_case check_one "a fault" 's/a/b/'
}
test_two() {
    _test_names_registry_readonly check_two || die "two"
}

main() {
    _run_test test_one
    _run_test test_two
}

main "$@"
"#;

    #[test]
    fn a_helper_covers_a_check_only_while_it_proves_red_and_green() -> Result<(), String> {
        let covered = |harness: &str| -> Result<Vec<String>, String> {
            Ok(Negatives::read(harness)?.covered.into_iter().collect())
        };
        assert_eq!(covered(BY_HELPER)?, ["check_one", "check_two"]);
        for (old, new, left) in [
            ("    _run_test test_one\n", "", "check_two"),
            (
                "    _run_test test_one\n",
                "    # _run_test test_one\n",
                "check_two",
            ),
            (" check_one ", " check_other ", "check_two"),
            (
                "    _ssot_plant_case check_one",
                "    # _ssot_plant_case check_one",
                "check_two",
            ),
            (
                "    _ssot_plant_case check_one",
                "    return 0\n    _ssot_plant_case check_one",
                "check_two",
            ),
            ("    sed -i -E \"$sedexpr\" \"$toml\"\n", "", "check_two"),
            (
                "    if _neg_gate \"$check\"; then",
                "    if true; then",
                "check_two",
            ),
            ("    rm \"$fixture/consumer.sh\"\n", "", "check_one"),
            ("check_two || die", "check_two; echo", "check_one"),
            ("    ( \"$1\" ) || rc=$?\n", "", ""),
            ("\nmain \"$@\"\n", "\n", ""),
        ] {
            let harness = BY_HELPER.replace(old, new);
            assert_ne!(harness, BY_HELPER, "{old}");
            assert_eq!(covered(&harness)?.join(" "), left, "{old} -> {new}");
        }
        Ok(())
    }

    #[test]
    fn check_doc_metrics_names_every_false_line_count() {
        let base = [
            (SSOT, "[drift.doc_metrics]\nscan_roots = [\"docs\"]\n"),
            ("src/server.py", &"x = 1\n".repeat(1000)),
            ("docs/a.md", ""),
        ];
        // Not staging removals leaves a deleted file tracked.
        run(METRICS, &base, "--no-all", |ctx, _| doc_metrics(&ctx.root));
    }
}
