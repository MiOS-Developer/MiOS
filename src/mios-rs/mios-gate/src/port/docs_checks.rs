// AI-hint: Documentation-plane checks: ratchet ceilings against their recorded floor, manual links, AI header comment syntax, prose in the generated resolvers, near-copies of shipped documents, and persist-redaction coverage.
// AI-related: usr/share/mios/reference/doc-ratchet-floor.tsv, usr/share/doc/mios/manual.md, usr/share/mios/postgres/schema-init.sql, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{self, Check, Ctx};
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("doc-near-duplicates", |c| {
        or_cannot_run(near_duplicates(&c.root))
    }),
    ("header-syntax", |c| or_cannot_run(header_syntax(c))),
    ("manual-links", |c| or_cannot_run(manual_links(c))),
    ("no-generated-prose", |c| {
        or_cannot_run(no_generated_prose(c))
    }),
    ("ratchet-monotone", |c| or_cannot_run(ratchet_monotone(c))),
    ("redact-coverage", |c| or_cannot_run(redact_coverage(c))),
];
pub const TOOLS: &[super::Tool] = &[];

const FLOOR: &str = "usr/share/mios/reference/doc-ratchet-floor.tsv";
const DOCS: &str = "usr/share/doc/mios";
const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
const PERSIST: &str = "usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py";
const RESOLVERS: [&str; 2] = ["automation/lib/globals.sh", "automation/lib/globals.ps1"];

/// Free-text agent surfaces that must never drop off the redact side.
const MUST_REDACT: [&str; 5] = ["agent_memory", "event", "knowledge", "scratch", "tool_call"];

/// Formats whose comment character is `#`; a C-style header there is a syntax error, not a comment.
const HASH_COMMENT: [&str; 22] = [
    "conf",
    "service",
    "socket",
    "timer",
    "target",
    "mount",
    "path",
    "network",
    "container",
    "pod",
    "volume",
    "toml",
    "ini",
    "cfg",
    "repo",
    "preset",
    "sh",
    "py",
    "yml",
    "yaml",
    "nft",
    "rules",
];

fn or_cannot_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Python's `int()` of a TOML value.
fn int(value: &Value, key: &str) -> Result<i64, String> {
    match value {
        Value::Integer(i) => Some(*i),
        Value::Boolean(b) => Some(i64::from(*b)),
        Value::Float(f) if f.is_finite() => Some(*f as i64),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .ok_or_else(|| format!("{}: {key} is not an integer: {value}", support::SSOT))
}

/// The table at `dotted`, None when absent; any other type there is an error, not an empty table.
fn table<'a>(ssot: &'a Value, dotted: &str) -> Result<Option<&'a toml::Table>, String> {
    support::at(ssot, dotted)
        .map(|v| {
            v.as_table()
                .ok_or_else(|| format!("{}: [{dotted}] is not a table", support::SSOT))
        })
        .transpose()
}

fn read_floors(path: &Path) -> Result<BTreeMap<String, i64>, String> {
    let mut floors = BTreeMap::new();
    for line in support::text(path)?.lines() {
        if line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('\t') else {
            continue;
        };
        if value.contains('\t') {
            continue;
        }
        let value = value.trim();
        let digits = value.trim_start_matches('-');
        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
            let floor = value
                .parse()
                .map_err(|e| format!("{}: {key}: {value}: {e}", path.display()))?;
            floors.insert(key.trim().to_owned(), floor);
        }
    }
    if floors.is_empty() {
        return Err(format!(
            "{} records no floor, so no ceiling was compared",
            path.display()
        ));
    }
    Ok(floors)
}

fn ratchet_monotone(ctx: &Ctx) -> Result<Check, String> {
    let ssot = support::ssot(&ctx.root)?;
    let docs = table(&ssot, "docs")?;
    let ceiling = |key: &str| docs.and_then(|d| d.get(key));
    let hints = "max_overlong_hints";
    let ceilings = [
        "max_unmigrated_narrative",
        "max_stale_refs",
        "max_undocumented_components",
        "max_stub_verb_pages",
    ]
    .map(|key| (key, ceiling(key)))
    .into_iter()
    .chain([(
        hints,
        table(&ssot, "ai_tag")?
            .and_then(|t| t.get(hints))
            .or_else(|| ceiling(hints)),
    )]);

    let floor_path = ctx.root.join(FLOOR);
    let mut notes = Vec::new();
    let floors = if support::present(&ctx.root, &floor_path)? {
        read_floors(&floor_path)?
    } else {
        notes.push(format!(
            "SKIPPED: this tree has no {FLOOR}, so no ceiling was compared"
        ));
        BTreeMap::new()
    };
    let mut findings = Vec::new();
    for (key, value) in ceilings {
        let current = value.map_or(Ok(0), |v| int(v, key))?;
        if let Some(floor) = floors.get(key).filter(|floor| current > **floor) {
            findings.push(format!(
                "ceiling for '{key}' in mios.toml ({current}) exceeds recorded monotone floor in doc-ratchet-floor.tsv ({floor})"
            ));
        }
    }

    let harvest = table(&ssot, "docs.harvest")?;
    let limit = |key: &str| harvest.and_then(|h| h.get(key));
    if let (Some(max_files), Some(max_words)) = (limit("max_files"), limit("max_words")) {
        let dir = match limit("dir") {
            None => "usr/share/doc/mios/manual/_harvest",
            Some(dir) => dir.as_str().ok_or("[docs.harvest].dir is not a string")?,
        };
        let dir = ctx.root.join(dir.trim_start_matches('/'));
        let (mut files, mut words) = (0, 0);
        if dir.is_dir() {
            for path in entries(&dir)?.iter().filter(|p| is_markdown(p)) {
                let body =
                    support::text_lossy(path).map_err(|e| format!("{}: {e}", path.display()))?;
                files += 1;
                words += body
                    .split(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
                    .filter(|w| !w.is_empty())
                    .count() as i64;
            }
        }
        for (count, what, key, max) in [
            (files, "files", "max_files", max_files),
            (words, "words", "max_words", max_words),
        ] {
            let max = int(max, key)?;
            if count > max {
                findings.push(format!(
                    "_harvest holds {count} {what}, ceiling [docs.harvest].{key} is {max}: distill into a chapter, do not raise it"
                ));
            }
        }
    } else {
        findings.push(
            "[docs.harvest] max_files/max_words are absent: the _harvest area has no ceiling"
                .into(),
        );
    }
    Ok(Check {
        notes,
        ..Check::of(findings, "all ceilings <= monotone floor baseline")
    })
}

/// The entries of a directory, sorted.
fn entries(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut paths = std::fs::read_dir(dir)
        .and_then(|entries| {
            entries
                .map(|e| e.map(|e| e.path()))
                .collect::<Result<Vec<_>, _>>()
        })
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    paths.sort();
    Ok(paths)
}

fn is_markdown(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b".md")
}

/// Every Markdown file below `dir`. `support::walk` skips directories by name; this check has none to skip.
fn markdown(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for path in entries(dir)? {
        if path.is_dir() {
            if !path.is_symlink() {
                markdown(&path, out)?;
            }
        } else if is_markdown(&path) && path.exists() {
            out.push(path);
        }
    }
    Ok(())
}

/// `os.path.normpath` of an absolute path: `..` is resolved by name, not through the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        if part == Component::ParentDir {
            out.pop();
        } else {
            out.push(part);
        }
    }
    out
}

fn relative_link_findings(root: &Path) -> Result<Vec<String>, String> {
    // Only ./x and ../x: a bare `usr/share/...` is relative to the repository root by convention.
    let link = regex(r"\[[^\]]*\]\((\.{1,2}/[^)#\s]+)(?:#[^)\s]*)?\)")?;
    let root = std::path::absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let mut sources = Vec::new();
    markdown(&root.join(DOCS), &mut sources)?;
    let mut findings = Vec::new();
    for source in sources {
        let body =
            support::text_lossy(&source).map_err(|e| format!("{}: {e}", source.display()))?;
        for found in link.captures_iter(&body) {
            let target = &found[1];
            if !normalize(&source.with_file_name("").join(target)).exists() {
                findings.push(format!(
                    "{} links to {target}, which does not exist",
                    support::under(&source, &root)
                ));
            }
        }
    }
    Ok(findings)
}

fn manual_links(ctx: &Ctx) -> Result<Check, String> {
    let docs = ctx.root.join(DOCS);
    let manual = docs.join("manual.md");
    if !manual.is_file() {
        return Err(format!("manual entry point missing: {}", manual.display()));
    }
    let text = support::text(&manual)?;
    let anchor = regex(r#"(?i)<a\s+name="([^"]+)""#)?;
    let mut findings = Vec::new();
    let mut referenced = BTreeSet::new();
    let mut links = 0;
    for found in regex(r"\[[^\]]*\]\((manual/ch[^)]+)\)")?.captures_iter(&text) {
        let target = found.get(1).map_or("", |m| m.as_str());
        let (path, fragment) = target.split_once('#').unwrap_or((target, ""));
        links += 1;
        referenced.insert(path);
        let chapter = docs.join(path);
        if !chapter.is_file() {
            findings.push(format!("manual.md -> missing chapter file: {target}"));
        } else if !fragment.is_empty()
            && !anchor
                .captures_iter(&support::text(&chapter)?)
                .any(|a| &a[1] == fragment)
        {
            findings.push(format!("manual.md -> missing anchor: {target}"));
        }
    }

    let chapters: Vec<String> = entries(&docs.join("manual"))?
        .iter()
        .filter(|p| is_markdown(p))
        .map(|p| support::under(p, &docs))
        .filter(|p| p.starts_with("manual/ch"))
        .collect();
    let number = regex(r"^manual/ch([0-9]+)-")?;
    let mut numbered: BTreeMap<u64, Vec<&str>> = BTreeMap::new();
    for chapter in &chapters {
        if let Some(n) = number.captures(chapter).and_then(|c| c[1].parse().ok()) {
            numbered.entry(n).or_default().push(chapter);
        }
    }
    for (n, files) in numbered.iter().filter(|(_, files)| files.len() > 1) {
        findings.push(format!(
            "duplicate chapter number {n:02}: {}",
            files.join(", ")
        ));
    }
    for chapter in &chapters {
        if !referenced.contains(chapter.as_str()) {
            findings.push(format!("chapter unreachable from the ToC: {chapter}"));
        }
    }
    findings.extend(relative_link_findings(&ctx.root)?);
    Ok(Check::of(
        findings,
        format!(
            "manual links resolve ({links} ToC links, {} chapters); every explicitly-relative doc link resolves",
            chapters.len()
        ),
    ))
}

fn header_syntax(ctx: &Ctx) -> Result<Check, String> {
    let header = regex(r"(?:^|[\r\n])/\*[\s\x1c-\x1f]*AI-(?:doc|hint|related):")?;
    let mut paths = support::tracked(&ctx.root, &[])?;
    paths.sort();
    let mut findings = Vec::new();
    for rel in paths {
        let path = ctx.root.join(&rel);
        let extension = path.extension().and_then(|e| e.to_str());
        // Tracked links may point outside the tree, and a deleted file holds no header.
        if !extension.is_some_and(|e| HASH_COMMENT.contains(&e)) || !path.is_file() {
            continue;
        }
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        // Undecodable bytes are dropped, so one before the comment does not hide the header.
        let body: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
        if header.is_match(&body) {
            findings.push(format!(
                "{rel} carries a C-style AI header, but this format comments with #"
            ));
        }
    }
    let shown = 20;
    if findings.len() > shown {
        let more = findings.len() - shown;
        findings.truncate(shown);
        findings.push(format!("... and {more} more"));
    }
    Ok(Check::of(
        findings,
        "every AI header uses its format's comment character",
    ))
}

fn no_generated_prose(ctx: &Ctx) -> Result<Check, String> {
    let comment = regex(r"MIOS_UNITS_[A-Z0-9_]*_COMMENT=")?;
    let mut findings = Vec::new();
    let mut scanned = 0;
    for rel in RESOLVERS {
        let path = ctx.root.join(rel);
        if !support::present(&ctx.root, &path)? {
            continue;
        }
        scanned += 1;
        let body = support::text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        for (i, line) in body.replace("\r\n", "\n").split(['\n', '\r']).enumerate() {
            let n = i + 1;
            if line.contains("AI-hint:") {
                findings.push(format!("{rel}:{n} contains prose header 'AI-hint:'"));
            }
            if comment.is_match(line) {
                findings.push(format!(
                    "{rel}:{n} contains unit comment assignment 'MIOS_UNITS_*_COMMENT='"
                ));
            }
        }
    }
    if scanned == 0 {
        return Err(format!("no resolver to scan: {}", RESOLVERS.join(", ")));
    }
    Ok(Check::of(
        findings,
        "zero AI-hint prose or unit comment values in resolvers",
    ))
}

/// The table names listed under `[security.redact].<key>`.
fn classified<'a>(ssot: &'a Value, key: &str) -> Result<BTreeSet<&'a str>, String> {
    let dotted = format!("security.redact.{key}");
    let Some(list) = support::at(ssot, &dotted) else {
        return Ok(BTreeSet::new());
    };
    list.as_array()
        .and_then(|names| names.iter().map(Value::as_str).collect())
        .ok_or_else(|| format!("{}: {dotted} is not a list of strings", support::SSOT))
}

fn redact_coverage(ctx: &Ctx) -> Result<Check, String> {
    let ssot = support::ssot(&ctx.root)?;
    let tables = classified(&ssot, "tables")?;
    let exempt = classified(&ssot, "exempt")?;
    let sql = support::text(&ctx.root.join(SCHEMA))?;
    let create = regex(r"CREATE TABLE (?:IF NOT EXISTS )?([a-z_]+)")?;
    let schema: BTreeSet<&str> = create
        .captures_iter(&sql)
        .filter_map(|c| c.get(1).map(|m| m.as_str()))
        .collect();
    let either: BTreeSet<&str> = tables.union(&exempt).copied().collect();

    let mut findings = Vec::new();
    for t in schema.difference(&either) {
        findings.push(format!(
            "schema table classified in NEITHER redact nor exempt: {t}"
        ));
    }
    for t in tables.intersection(&exempt) {
        findings.push(format!("table classified in BOTH redact and exempt: {t}"));
    }
    for t in either.difference(&schema) {
        findings.push(format!("classified table absent from the schema: {t}"));
    }
    for t in MUST_REDACT.iter().filter(|t| !tables.contains(*t)) {
        findings.push(format!("free-text agent table must stay redacted: {t}"));
    }
    let persist = ctx.root.join(PERSIST);
    let mut notes = Vec::new();
    if support::present(&ctx.root, &persist)? {
        let source = support::text(&persist)?;
        // Only the redaction loop: another ("knowledge", "agent_memory") tuple is not this defect.
        if regex(r#"for t in \([\s\x1c-\x1f]*"knowledge""#)?.is_match(&source) {
            findings.push("memory/pg.py still hardcodes its redaction table tuple".into());
        }
        if !source.contains("_redact_cfg") {
            findings.push("memory/pg.py does not read [security.redact] from the SSOT".into());
        }
    } else {
        notes.push(format!("SKIPPED: this tree has no {PERSIST}"));
    }
    Ok(Check {
        notes,
        ..Check::of(
            findings,
            format!(
                "persist redaction covers the schema ({} redacted, {} exempt, {} tables)",
                tables.len(),
                exempt.len(),
                schema.len()
            ),
        )
    })
}

type Lines = HashSet<String>;

/// The distinct lines of every file the globs match, without layout and product name.
fn documents(root: &Path, globs: &[String]) -> Result<BTreeMap<String, Lines>, String> {
    let name = regex("(?i)MiOS-(?:Metal|MINI)")?;
    let mut found = BTreeMap::new();
    for pattern in globs {
        let whole = format!(
            "{}/{pattern}",
            glob::Pattern::escape(&root.to_string_lossy())
        );
        for path in glob::glob(&whole).map_err(|e| format!("glob {pattern:?}: {e}"))? {
            let path = path.map_err(|e| e.to_string())?;
            if !path.is_file() {
                continue;
            }
            let text =
                support::text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let lines = text
                .lines()
                .map(|line| name.replace_all(line, "MiOS-X"))
                .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
                .filter(|line| line.chars().count() > 3);
            found.insert(support::under(&path, root), lines.collect());
        }
    }
    Ok(found)
}

/// One canonical document per subject: no `sources` file repeats most lines of a `canonical` one.
fn near_duplicates(root: &Path) -> Result<Check, String> {
    const KEY: &str = "docs.near_duplicates";
    let ssot = support::ssot(root)?;
    let bad = |key: &str, want: &str| format!("[{KEY}].{key} must be {want}");
    let number = |key: &str, max: usize| {
        support::at(&ssot, &format!("{KEY}.{key}"))
            .and_then(Value::as_integer)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| bad(key, "a whole number in range"))
    };
    let list = |key: &str| {
        support::at(&ssot, &format!("{KEY}.{key}"))
            .and_then(Value::as_array)
            .and_then(|a| a.iter().map(|v| v.as_str().map(str::to_owned)).collect())
            .ok_or_else(|| bad(key, "a list of strings"))
    };
    let (limit, min_lines) = (
        number("threshold_percent", 100)?,
        number("min_lines", usize::MAX)?,
    );
    let mut allowed: Vec<String> = list("allow")?;
    let side = |key: &str| match documents(root, &list(key)?)? {
        files if files.is_empty() => Err(bad(key, "globs that match a file")),
        files => Ok(files),
    };
    let (sources, canonical) = (side("sources")?, side("canonical")?);

    let mut findings = Vec::new();
    for (source, a) in &sources {
        for (shipped, b) in &canonical {
            let smaller = a.len().min(b.len());
            if source == shipped || smaller < min_lines {
                continue;
            }
            let shared = a.intersection(b).count() * 100;
            if shared < limit * smaller {
                continue;
            }
            let pair = format!("{source}|{shipped}");
            if let Some(at) = allowed.iter().position(|entry| *entry == pair) {
                allowed.remove(at);
                continue;
            }
            findings.push(format!(
                "near-duplicate docs ({}% of the smaller file's lines are shared, limit {limit}%): {source} and {shipped} -- keep one canonical copy and reduce the other to a pointer",
                shared / smaller
            ));
        }
    }
    findings.extend(allowed.iter().map(|entry| {
        format!("[{KEY}].allow entry {entry} is no longer a near-duplicate; remove it")
    }));
    let summary = format!(
        "{} source and {} canonical documents are distinct",
        sources.len(),
        canonical.len()
    );
    Ok(Check::of(findings, summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(name: &str, files: &[(&str, &str)]) -> Check {
        let tmp = tempfile::tempdir().unwrap();
        for (rel, body) in files {
            let path = tmp.path().join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, body).unwrap();
        }
        if name == "header-syntax" {
            for args in [&["init", "-q"][..], &["add", "-A"]] {
                let git = std::process::Command::new("git")
                    .arg("-C")
                    .arg(tmp.path())
                    .args(args)
                    .status();
                assert!(git.unwrap().success());
            }
        }
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1;
        check(&Ctx {
            root: tmp.path().to_owned(),
            args: Vec::new(),
        })
    }

    #[track_caller]
    fn finds(check: Check, want: &[&str]) {
        assert_eq!(check.cannot_run, None);
        assert_eq!(check.findings, want);
    }

    const RATCHET: &str = "[docs]\nmax_stale_refs = 1\n[docs.harvest]\nmax_files = 1\nmax_words = 3\n[ai_tag]\nmax_overlong_hints = 0\n";

    #[test]
    fn ceilings_stay_at_or_below_their_floor() {
        let page = "usr/share/doc/mios/manual/_harvest/a.md";
        let clean = [
            (support::SSOT, RATCHET),
            (
                FLOOR,
                "# key\tfloor\nmax_stale_refs\t1\nmax_overlong_hints\t0\n",
            ),
            (page, "one two three"),
        ];
        finds(run("ratchet-monotone", &clean), &[]);
        let broken = [
            (support::SSOT, RATCHET),
            (FLOOR, "max_stale_refs\t0\nmax_overlong_hints\t-1\n"),
            (page, "one two"),
            ("usr/share/doc/mios/manual/_harvest/b.md", "three four"),
        ];
        finds(
            run("ratchet-monotone", &broken),
            &[
                "ceiling for 'max_stale_refs' in mios.toml (1) exceeds recorded monotone floor in doc-ratchet-floor.tsv (0)",
                "ceiling for 'max_overlong_hints' in mios.toml (0) exceeds recorded monotone floor in doc-ratchet-floor.tsv (-1)",
                "_harvest holds 2 files, ceiling [docs.harvest].max_files is 1: distill into a chapter, do not raise it",
                "_harvest holds 4 words, ceiling [docs.harvest].max_words is 3: distill into a chapter, do not raise it",
            ],
        );
        finds(
            run("ratchet-monotone", &[(support::SSOT, "")]),
            &["[docs.harvest] max_files/max_words are absent: the _harvest area has no ceiling"],
        );
    }

    #[test]
    fn a_ratchet_that_compared_nothing_is_not_clean() {
        let no_floor = [(support::SSOT, RATCHET), (FLOOR, "# key\tfloor\n")];
        assert!(run("ratchet-monotone", &no_floor).cannot_run.is_some());
        let not_a_table = [(support::SSOT, "docs = \"x\"\n")];
        assert!(run("ratchet-monotone", &not_a_table).cannot_run.is_some());
    }

    #[test]
    fn manual_links_resolve() {
        let one = (
            "usr/share/doc/mios/manual/ch01-a.md",
            "<A name=\"x\"></a> [up](../no-such-dir/../manual.md#y)",
        );
        let clean = [
            ("usr/share/doc/mios/manual.md", "[1](manual/ch01-a.md#x)"),
            one,
        ];
        finds(run("manual-links", &clean), &[]);
        let broken = [
            (
                "usr/share/doc/mios/manual.md",
                "[1](manual/ch01-a.md#z) [2](manual/ch02-gone.md)",
            ),
            one,
            ("usr/share/doc/mios/manual/ch1-b.md", ""),
            (
                "usr/share/doc/mios/target/n.md",
                "[g](./gone.md) [bare](usr/share/gone)",
            ),
        ];
        finds(
            run("manual-links", &broken),
            &[
                "manual.md -> missing anchor: manual/ch01-a.md#z",
                "manual.md -> missing chapter file: manual/ch02-gone.md",
                "duplicate chapter number 01: manual/ch01-a.md, manual/ch1-b.md",
                "chapter unreachable from the ToC: manual/ch1-b.md",
                "usr/share/doc/mios/target/n.md links to ./gone.md, which does not exist",
            ],
        );
        assert!(run("manual-links", &[]).cannot_run.is_some());
    }

    #[test]
    fn ai_headers_use_the_comment_character_of_their_format() {
        let clean = [
            ("a.rs", "/* AI-hint: x */\n"),
            ("a.conf", "x /* AI-hint: trailing */\n"),
        ];
        finds(run("header-syntax", &clean), &[]);
        finds(
            run(
                "header-syntax",
                &[("a.service", "[Unit]\n/* AI-doc: x */\n")],
            ),
            &["a.service carries a C-style AI header, but this format comments with #"],
        );
        let many: Vec<_> = (10..32).map(|n| format!("{n}.sh")).collect();
        let many: Vec<_> = many
            .iter()
            .map(|n| (n.as_str(), "/* AI-hint: x */"))
            .collect();
        let capped = run("header-syntax", &many).findings;
        assert_eq!((capped.len(), capped[20].as_str()), (21, "... and 2 more"));
        assert!(run("header-syntax", &[]).cannot_run.is_some());
    }

    #[test]
    fn resolvers_carry_no_prose() {
        finds(run("no-generated-prose", &[(RESOLVERS[0], "X=1\n")]), &[]);
        finds(
            run(
                "no-generated-prose",
                &[
                    (RESOLVERS[0], "X=1\n# AI-hint: prose\n"),
                    (RESOLVERS[1], "$MIOS_UNITS_FOO_COMMENT='body'\r\n"),
                ],
            ),
            &[
                "automation/lib/globals.sh:2 contains prose header 'AI-hint:'",
                "automation/lib/globals.ps1:1 contains unit comment assignment 'MIOS_UNITS_*_COMMENT='",
            ],
        );
        assert!(run("no-generated-prose", &[]).cannot_run.is_some());
    }

    #[test]
    fn every_schema_table_is_classified_once() {
        let sql = "CREATE TABLE IF NOT EXISTS knowledge (id int);\nCREATE TABLE agent_memory (id int);\nCREATE TABLE event (id int);\nCREATE TABLE tool_call (id int);\nCREATE TABLE scratch (id int);\nCREATE TABLE keypair (id int);\n";
        let clean = [
            (
                support::SSOT,
                "[security.redact]\ntables = [\"knowledge\", \"agent_memory\", \"event\", \"tool_call\", \"scratch\"]\nexempt = [\"keypair\"]\n",
            ),
            (SCHEMA, sql),
            (
                PERSIST,
                "def _redact_cfg(): ...\nif t in (\"knowledge\", \"agent_memory\"): ...\n",
            ),
        ];
        finds(run("redact-coverage", &clean), &[]);
        let broken = [
            (
                support::SSOT,
                "[security.redact]\ntables = [\"knowledge\", \"agent_memory\", \"event\", \"tool_call\"]\nexempt = [\"event\", \"ghost\", \"scratch\"]\n",
            ),
            (SCHEMA, sql),
            (PERSIST, "for t in (\n    \"knowledge\", \"event\"): ...\n"),
        ];
        finds(
            run("redact-coverage", &broken),
            &[
                "schema table classified in NEITHER redact nor exempt: keypair",
                "table classified in BOTH redact and exempt: event",
                "classified table absent from the schema: ghost",
                "free-text agent table must stay redacted: scratch",
                "memory/pg.py still hardcodes its redaction table tuple",
                "memory/pg.py does not read [security.redact] from the SSOT",
            ],
        );
        assert!(run("redact-coverage", &clean[..1]).cannot_run.is_some());
    }

    #[test]
    fn a_near_copy_of_a_shipped_document_is_named() {
        let name = "doc-near-duplicates";
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        assert_eq!(near_duplicates(&repo).unwrap().findings, [""; 0]);

        const POLICY: &str = "[docs.near_duplicates]\nthreshold_percent = 60\nmin_lines = 8\nsources = [\"docs/design/*.md\"]\ncanonical = [\"usr/share/doc/mios/**/*.md\"]\nallow = []\n";
        let (copy, shipped, deep) = (
            "docs/design/a.md",
            "usr/share/doc/mios/a.md",
            "usr/share/doc/mios/x/y/b.md",
        );
        // `same` lines of ten are shared; the rest differ.
        let lines = |same: usize, other: &str| -> String {
            let line = |n| {
                format!(
                    "{} {n} of MiOS-Metal\n",
                    if n < same { "line" } else { other }
                )
            };
            (0..10).map(line).collect()
        };
        let judge = |policy: &str, source: &str, twin: &str| {
            let files = [
                (support::SSOT, policy),
                (copy, source),
                (shipped, twin),
                (deep, &lines(0, "unrelated")),
            ];
            run(name, &files)
        };
        let (own, six, five) = (lines(10, ""), lines(6, "other"), lines(5, "other"));
        let found = |percent: u8| {
            format!("near-duplicate docs ({percent}% of the smaller file's lines are shared, limit 60%): {copy} and {shipped} -- keep one canonical copy and reduce the other to a pointer")
        };
        finds(judge(POLICY, &own, &five), &[]);
        finds(judge(POLICY, &own, &six), &[&found(60)]);
        // The product's old name, indentation and blank lines make no document its own.
        let restyled = own
            .replace("MiOS-Metal", "mios-mini")
            .replace('\n', "\n\n  ");
        finds(judge(POLICY, &own, &restyled), &[&found(100)]);
        // Copies below the shipped folder count too, and a pointer is too short to compare.
        let nested = [(support::SSOT, POLICY), (copy, &own), (deep, &own)];
        finds(run(name, &nested), &[&found(100).replace(shipped, deep)]);
        let pointer: String = own.split_inclusive('\n').take(7).collect();
        finds(judge(POLICY, &pointer, &own), &[]);

        // A known pair is allowed until it is fixed.
        let allow = format!("allow = [\"{copy}|{shipped}\"]");
        let allow = POLICY.replace("allow = []", &allow);
        finds(judge(&allow, &own, &own), &[]);
        let stale = format!("[docs.near_duplicates].allow entry {copy}|{shipped} is no longer a near-duplicate; remove it");
        finds(judge(&allow, &own, &five), &[&stale]);

        // One line is enough where the SSOT says so, and an empty file still matches nothing.
        let one = POLICY.replace("= 8", "= 1").replace("= 60", "= 1");
        assert_eq!(judge(&one, "shared line", "shared line").findings.len(), 1);
        finds(judge(&one, "", "shared line"), &[]);

        for (from, to, key) in [
            ("min_lines = 8", "min_lines = 0", "min_lines"),
            ("min_lines = 8", "min_lines = -1", "min_lines"),
            ("min_lines = 8", "min_lines = true", "min_lines"),
            ("min_lines = 8", "", "min_lines"),
            ("percent = 60", "percent = 0", "threshold_percent"),
            ("percent = 60", "percent = 101", "threshold_percent"),
            ("percent = 60", "percent = false", "threshold_percent"),
            ("allow = []", "", "allow"),
            ("[\"docs/design/*.md\"]", "[]", "sources"),
            ("docs/design/*.md", "docs/gone/*.md", "sources"),
            ("usr/share/doc", "usr/share/gone", "canonical"),
        ] {
            let broken = POLICY.replace(from, to);
            assert_ne!(broken, POLICY, "{from}");
            let why = judge(&broken, &own, &five).cannot_run.unwrap_or_default();
            assert!(why.contains(&format!("].{key} must be")), "{to}: {why}");
        }
        assert!(run(name, &[(support::SSOT, "")]).cannot_run.is_some());
    }
}
