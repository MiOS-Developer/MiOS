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
        registrations(ctx).unwrap_or_else(Check::cannot_run)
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
fn newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// `str.splitlines()` of text that went through `newlines`.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split_terminator([
        '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

/// What git printed, or its complaint. Path listings are read by line, so a name git quotes
/// stays quoted and matches no glob.
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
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

struct Snapshot {
    tools: BTreeSet<String>,
    /// Text of each file that may call a tool, without its comment lines.
    consumers: BTreeMap<String, String>,
    defined: BTreeSet<String>,
    /// None when the gate has no main().
    dispatched: Option<BTreeSet<String>>,
    neg_invoked: BTreeSet<String>,
    neg_covered: BTreeSet<String>,
}

impl Snapshot {
    fn take(src: &Source, files: &BTreeSet<String>, cfg: &Settings) -> Result<Snapshot, String> {
        let names = |pattern: &str, text: &str| -> Result<BTreeSet<String>, String> {
            let found = regex(pattern)?;
            let found = found.captures_iter(text).map(|c| c[1].to_owned());
            Ok(found.collect())
        };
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
            neg_invoked: names(r"(?m)^\s*(?:_run_test\s+)?(test_[a-z0-9_]+)\s*$", &harness)?,
            neg_covered: names(
                r#"(?:_neg_gate|\.sh"|"\$[A-Za-z_]\w*")[\s\\]+"?(check_[a-z0-9_]+)\b"#,
                &harness,
            )?,
        })
    }
}

/// `tree` (default): the worktree is self-consistent. `staged`: the index is, and it lost no
/// registration that HEAD had. MIOS_ALLOW_UNREGISTER names deliberate removals.
fn registrations(ctx: &Ctx) -> Result<Check, String> {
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
        for check in prev.neg_covered.difference(&cur.neg_covered) {
            if dispatched.contains(check) {
                out.push(format!("negative test coverage of {check} was dropped"));
            }
        }
        for test in prev.neg_invoked.difference(&cur.neg_invoked) {
            out.push(format!("{test} was invoked at HEAD and is no longer"));
        }
        for tool in prev.tools.difference(&cur.tools) {
            out.push(format!("{tool} existed at HEAD and is gone"));
        }
    }

    let allow = std::env::var("MIOS_ALLOW_UNREGISTER").unwrap_or_default();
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
    let docs: Vec<_> = files
        .iter()
        .filter(|f| globs.iter().any(|g| f.ends_with(g.trim_start_matches('*'))))
        .filter(|f| {
            roots.iter().any(|r| {
                let inside = f.strip_prefix(r.trim_end_matches('/'));
                *f == r || inside.is_some_and(|rest| rest.starts_with('/'))
            })
        })
        .collect();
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

#[cfg(test)]
mod tests {
    use super::*;

    const GATE: &str =
        "check_a() {\n    python3 tools/check-a.py\n}\nmain() {\n    _run_check check_a\n}\n";
    const HARNESS: &str = "test_a() {\n    _neg_gate check_a\n}\n_run_test test_a\n";
    const HINT: &str = "a whole-file rewrite by a concurrent writer drops registrations; restore them, or name a deliberate removal in MIOS_ALLOW_UNREGISTER";

    fn write(root: &Path, rel: &str, text: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        git(root, &["add", "-A"]).unwrap();
    }

    fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q"]).unwrap();
        for (rel, text) in files {
            write(tmp.path(), rel, text);
        }
        tmp
    }

    fn gate_tree() -> tempfile::TempDir {
        tree(&[
            (
                SSOT,
                "[tests.registration]\ngate = \"gate.sh\"\nharness = \"neg.sh\"\ntool_globs = [\"tools/check-*.py\"]\nconsumers = [\"*.sh\", \"tools/*.py\"]\n",
            ),
            ("gate.sh", GATE),
            ("neg.sh", HARNESS),
            ("tools/check-a.py", "# tools/check-b.py\n"),
        ])
    }

    fn run(name: &str, root: &Path, args: &[&str]) -> Check {
        let ctx = Ctx {
            root: root.to_owned(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
        };
        CHECKS.iter().find(|c| c.0 == name).unwrap().1(&ctx)
    }

    #[test]
    fn a_tool_nothing_calls_and_an_undispatched_check_are_named() {
        let tmp = gate_tree();
        let clean = run("check-registrations", tmp.path(), &[]);
        assert!(clean.findings.is_empty() && clean.cannot_run.is_none());
        assert_eq!(
            clean.summary,
            "tree: 1 tool(s) called, 1 check(s) dispatched, none lost"
        );
        // Named only by itself and by a comment.
        write(
            tmp.path(),
            "tools/check-b.py",
            "# check-b.py\nprint('check-b.py')\n",
        );
        write(tmp.path(), "gate.sh", &format!("check_b() {{\n}}\n{GATE}"));
        assert_eq!(
            run("check-registrations", tmp.path(), &["tree"]).findings,
            [
                "registration lost: tools/check-b.py is called by nothing (no gate, Justfile target or script names it)",
                "registration lost: check_b is defined in gate.sh but not dispatched from main()",
                HINT,
            ]
        );
    }

    #[test]
    fn staged_compares_the_index_with_head() {
        let tmp = gate_tree();
        let root = tmp.path();
        let staged = || run("check-registrations", root, &["staged"]).findings;
        assert!(staged().is_empty(), "no commit yet");
        let who = [
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ];
        git(root, &[&who[..], &["commit", "-qm", "base"]].concat()).unwrap();
        assert!(staged().is_empty());
        write(root, "neg.sh", "");
        assert_eq!(
            staged(),
            [
                "registration lost: negative test coverage of check_a was dropped",
                "registration lost: test_a was invoked at HEAD and is no longer",
                HINT,
            ]
        );
        let blob = git(root, &["rev-parse", "HEAD:neg.sh"]).unwrap();
        let (dir, name) = blob.trim().split_at(2);
        let object = root.join(".git/objects").join(dir).join(name);
        std::fs::rename(&object, root.join("kept")).unwrap();
        let unread = run("check-registrations", root, &["staged"]);
        assert_eq!(
            unread.cannot_run.as_deref(),
            Some("neg.sh cannot be read at HEAD")
        );
        std::fs::rename(root.join("kept"), &object).unwrap();
        write(root, "neg.sh", HARNESS);
        write(root, "gate.sh", "main() {\n}\n");
        std::fs::remove_file(root.join("tools/check-a.py")).unwrap();
        git(root, &["add", "-A"]).unwrap();
        assert_eq!(
            staged(),
            [
                "registration lost: check_a was dispatched at HEAD and is no longer",
                "registration lost: tools/check-a.py existed at HEAD and is gone",
                HINT,
            ]
        );
    }

    fn metric_tree(doc: &str) -> tempfile::TempDir {
        tree(&[
            (SSOT, "[drift.doc_metrics]\nscan_roots = [\"docs\"]\n"),
            ("src/server.py", &"x = 1\n".repeat(1000)),
            ("docs/a.md", doc),
        ])
    }

    #[test]
    fn a_line_count_far_from_the_real_one_is_reported() {
        let tmp =
            metric_tree("`server.py` is ~26k lines\n\nsrc/server.py (1,000 lines, 9k-ln, 2.5K)\nserver.py 7k\u{a0}lines, 8k\u{202f}ln\n");
        assert_eq!(
            run("check-doc-metrics", tmp.path(), &[]).findings,
            [
                "docs/a.md:1: src/server.py claimed '~26k lines' (~26000) but has 1000 lines",
                "docs/a.md:3: src/server.py claimed '9k-ln' (~9000) but has 1000 lines",
                "docs/a.md:3: src/server.py claimed '2.5K' (~2500) but has 1000 lines",
                "docs/a.md:4: src/server.py claimed '7k\\xa0lines' (~7000) but has 1000 lines",
                "docs/a.md:4: src/server.py claimed '8k\\u202fln' (~8000) but has 1000 lines",
            ]
        );
    }

    #[test]
    fn near_exempt_and_unbound_counts_are_clean() {
        let tmp = metric_tree(
            "server.py (~1k), 26 users, v2.26k\n<!-- doc-metric: ignore -->\nserver.py ~26k\ngone.py 26k lines\n26k lines overall\n",
        );
        let check = run("check-doc-metrics", tmp.path(), &[]);
        assert_eq!(check.findings, [""; 0]);
        assert_eq!(check.cannot_run, None);
        assert_eq!(
            check.summary,
            "doc metric claims match real line counts (1 docs scanned)"
        );
    }

    #[test]
    fn a_tree_that_cannot_be_listed_is_not_clean() {
        for (name, tmp) in [
            ("check-registrations", gate_tree()),
            ("check-doc-metrics", metric_tree("")),
        ] {
            std::fs::remove_dir_all(tmp.path().join(".git")).unwrap();
            assert!(run(name, tmp.path(), &[]).cannot_run.is_some(), "{name}");
        }
    }
}
