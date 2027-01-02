// AI-hint: Documentation-plane checks: ratchet ceilings against their recorded floor, manual links, AI header comment syntax, prose in the generated resolvers, near-copies of shipped documents, persist-redaction coverage, and the two comment lexers against each other.
// AI-related: tools/native/mios-resolver/src/comments.rs, tools/native/mios-comment-lex/src/main.rs, usr/share/mios/reference/doc-ratchet-floor.tsv, usr/share/doc/mios/manual.md, usr/share/mios/postgres/schema-init.sql, src/mios-rs/mios-gate/src/port/support.rs
use super::support::{self, Check, Ctx};
use mios_resolver::comments::{iter_source_files, lex_plain, Block};
use regex::Regex;
use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("comment-lex-equivalence", |c| {
        let env = |name: &str| std::env::var_os(name);
        let (program, own) = ("mios-comment-lex", "MIOS_COMMENT_LEX_BIN");
        let lexer = support::native_bin(&c.root, program, own, env, Path::new("/"));
        let required = env("MIOS_DRIFT_REQUIRE_TOOLS").is_some_and(|v| v == "1");
        match lexer {
            Some(lexer) => or_cannot_run(comment_lexers(&c.root, |file| printed(&lexer, file))),
            None => no_comment_lexer(required),
        }
    }),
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

fn no_comment_lexer(required: bool) -> Check {
    if required {
        return Check::of(
            vec!["mios-comment-lex is not built, so the lexers were never compared (MIOS_DRIFT_REQUIRE_TOOLS=1)".into()],
            "",
        );
    }
    Check::pass("SKIPPED: mios-comment-lex binary not present (optional native tier)")
}

fn printed(lexer: &Path, file: &str) -> Result<String, String> {
    let out = Command::new(lexer).arg(file).output();
    let out = out.map_err(|e| format!("{}: {e}", lexer.display()))?;
    if !out.status.success() {
        return Err(out.status.to_string());
    }
    String::from_utf8(out.stdout).map_err(|e| e.to_string())
}

/// Every field a reader of a comment block uses, as mios-comment-lex names it.
fn block_fields(block: &Block) -> [(&'static str, Json); 12] {
    [
        ("start_line", json!(block.start_line)),
        ("end_line", json!(block.end_line)),
        ("kind", json!(block.kind)),
        ("style", json!(block.style)),
        ("text", json!(block.text)),
        ("norm", json!(block.norm)),
        ("sha12", json!(block.sha12)),
        ("lines", json!(block.lines)),
        ("words", json!(block.words)),
        ("attach", json!(block.attach)),
        ("anchor_code", json!(block.anchor_code)),
        ("in_header_block", json!(block.in_header_block)),
    ]
}

/// The census and mios-comment-lex, whose answer for a file is `native`, split every source into
/// the same blocks. Python files are left out: only the census reads docstrings.
fn comment_lexers(
    root: &Path,
    native: impl Fn(&str) -> Result<String, String>,
) -> Result<Check, String> {
    let sources = iter_source_files(&root.to_string_lossy()).map_err(|e| e.to_string())?;
    let (mut compared, mut differing) = (0, Vec::new());
    for (rel, full) in sources.iter().filter(|(rel, _)| !rel.ends_with(".py")) {
        compared += 1;
        let source = std::fs::read(full).map_err(|e| format!("{rel}: {e}"))?;
        let census: Vec<Json> = lex_plain(full, &source)
            .iter()
            .map(|block| block_fields(block).into_iter().collect())
            .collect();
        let answer = native(full).and_then(|text| {
            let blocks: Vec<Json> = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            Ok(blocks)
        });
        let mut blocks = match answer {
            Ok(blocks) => blocks,
            Err(why) => {
                differing.push(format!("{rel}: native lexer execution failed: {why}"));
                continue;
            }
        };
        let known = block_fields(&Block::default()).map(|(field, _)| field);
        for block in blocks.iter_mut().filter_map(Json::as_object_mut) {
            block.retain(|field, _| known.contains(&field.as_str()));
        }
        if census == blocks {
            continue;
        }
        let ours = census.iter().find(|b| !blocks.contains(b));
        let theirs = blocks.iter().find(|b| !census.contains(b));
        let why = format!(
            "{rel}: {} census vs {} native blocks; first differing: census-only {} native-only {}",
            census.len(),
            blocks.len(),
            ours.unwrap_or(&Json::Null),
            theirs.unwrap_or(&Json::Null)
        );
        differing.push(why.chars().take(600).collect());
    }
    if compared == 0 {
        differing.push("no source file was compared, so equivalence is unproven".into());
    } else if !differing.is_empty() {
        let count = format!("{} files lex differently:", differing.len());
        differing.truncate(10);
        differing.insert(0, count);
    }
    let summary = format!("both comment lexers agree on {compared} non-Python source files");
    Ok(Check::of(differing, summary))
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

    let floors = read_floors(&ctx.root.join(FLOOR))?;
    let mut findings = Vec::new();
    for (key, value) in ceilings {
        let current = value.map_or(Ok(0), |v| int(v, key))?;
        match floors.get(key) {
            None => findings.push(format!(
                "doc-ratchet-floor.tsv records no floor for '{key}', so nothing bounds its ceiling"
            )),
            Some(floor) if current > *floor => findings.push(format!(
                "ceiling for '{key}' in mios.toml ({current}) exceeds recorded monotone floor in doc-ratchet-floor.tsv ({floor})"
            )),
            Some(_) => {}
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
    Ok(Check::of(
        findings,
        "all ceilings <= monotone floor baseline",
    ))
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
    if chapters.is_empty() {
        return Err(format!(
            "{DOCS}/manual holds no chapter, so no link to one was checked"
        ));
    }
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
    let (mut findings, mut inspected) = (Vec::new(), 0);
    for rel in paths {
        let path = ctx.root.join(&rel);
        let extension = path.extension().and_then(|e| e.to_str());
        // Tracked links may point outside the tree, and a deleted file holds no header.
        if !extension.is_some_and(|e| HASH_COMMENT.contains(&e)) || !path.is_file() {
            continue;
        }
        inspected += 1;
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        // Undecodable bytes are dropped, so one before the comment does not hide the header.
        let body: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
        if header.is_match(&body) {
            findings.push(format!(
                "{rel} carries a C-style AI header, but this format comments with #"
            ));
        }
    }
    if inspected == 0 {
        return Err("no tracked file of a format that comments with # is in the worktree, so no header was inspected".into());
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
    for rel in RESOLVERS {
        let path = ctx.root.join(rel);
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
    let source = support::text(&ctx.root.join(PERSIST))?;
    // Only the redaction loop: another ("knowledge", "agent_memory") tuple is not this defect.
    if regex(r#"for t in \([\s\x1c-\x1f]*"knowledge""#)?.is_match(&source) {
        findings.push("memory/pg.py still hardcodes its redaction table tuple".into());
    }
    if !source.contains("_redact_cfg") {
        findings.push("memory/pg.py does not read [security.redact] from the SSOT".into());
    }
    Ok(Check::of(
        findings,
        format!(
            "persist redaction covers the schema ({} redacted, {} exempt, {} tables)",
            tables.len(),
            exempt.len(),
            schema.len()
        ),
    ))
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
    use crate::doc_refs::fixture::{every, row, Pairs};

    const PAGES: &str = "usr/share/doc/mios/manual/_harvest";
    const TOC: &str = "usr/share/doc/mios/manual.md";
    const CHAPTER: &str = "usr/share/doc/mios/manual/ch01-intro.md";
    const NOTE: &str = "usr/share/doc/mios/target/a.md";

    /// The clean tree of each check.
    const BASES: &[(&str, Pairs)] = &[
        (
            "ratchet-monotone",
            &[
                (support::SSOT, "[docs]\nmax_stale_refs = 1\n[docs.harvest]\nmax_files = 2\nmax_words = 6\n[ai_tag]\nmax_overlong_hints = 0\n"),
                (FLOOR, "# key\tfloor\nmax_unmigrated_narrative\t0\nmax_stale_refs\t1\nmax_overlong_hints\t0\nmax_undocumented_components\t16\nmax_stub_verb_pages\t1\n"),
                ("usr/share/doc/mios/manual/_harvest/a.md", "one two\u{1c}three"),
                ("usr/share/doc/mios/manual/_harvest/b.md", "four"),
                ("usr/share/doc/mios/manual/_harvest/c.txt", "not a page"),
            ],
        ),
        (
            "manual-links",
            &[
                (TOC, "[Ch01](manual/ch01-intro.md#01_intro)\n"),
                (CHAPTER, "<a name=\"01_intro\"></a>\n# Chapter 01\n"),
            ],
        ),
        ("header-syntax", &[("a.conf", "# AI-doc: x\n")]),
        (
            "no-generated-prose",
            &[(RESOLVERS[0], "export MIOS_PORT_X=1\n"), (RESOLVERS[1], "# clean\n")],
        ),
        (
            "redact-coverage",
            &[
                (support::SSOT, "[security.redact]\ntables = [\"knowledge\", \"agent_memory\", \"event\", \"tool_call\", \"scratch\"]\nexempt = [\"agent_keypair\"]\n"),
                (SCHEMA, "CREATE TABLE IF NOT EXISTS knowledge (id int);\nCREATE TABLE agent_memory (id int);\nCREATE TABLE event (id int);\nCREATE TABLE tool_call (id int);\nCREATE TABLE scratch (id int);\nCREATE TABLE agent_keypair (id int);\n"),
                (PERSIST, "def _redact_cfg(): ...\n"),
            ],
        ),
    ];

    fn run(name: &str, root: &Path) -> crate::Report {
        let check = CHECKS.iter().find(|c| c.0 == name).unwrap().1;
        let ctx = Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        };
        check(&ctx).report(name)
    }

    #[test]
    fn ratchets_and_links() {
        let ratchet = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "ratchet-monotone", edit, files, want)
        };
        let raised = |key: &str, at: i64, floor: i64| {
            format!("ceiling for '{key}' in mios.toml ({at}) exceeds recorded monotone floor in doc-ratchet-floor.tsv ({floor})")
        };
        let links = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "manual-links", edit, files, want)
        };
        let held = "clean: all ceilings <= monotone floor baseline";
        let resolve = "clean: manual links resolve (1 ToC links, 1 chapters); every explicitly-relative doc link resolves";
        let harvested = |count: usize, what: &str, max: i64| {
            format!("_harvest holds {count} {what}, ceiling [docs.harvest].max_{what} is {max}: distill into a chapter, do not raise it")
        };
        let extra = format!("{PAGES}/z.md");
        let several = [
            raised("max_unmigrated_narrative", 1, 0),
            raised("max_undocumented_components", 17, 16),
            raised("max_stub_verb_pages", 2, 1),
        ];
        every(
            BASES,
            &[
                ratchet("within every ceiling", &[], &[], held),
                ratchet("a raised ceiling", &[("refs = 1", "refs = 2")], &[], &raised("max_stale_refs", 2, 1)),
                ratchet("three raised ceilings", &[("[docs]\n", "[docs]\nmax_unmigrated_narrative = 1\nmax_undocumented_components = 17\nmax_stub_verb_pages = 2\n")], &[], &several.join("\n")),
                ratchet("a lowered floor", &[("max_overlong_hints\t0", "max_overlong_hints\t-1")], &[], &raised("max_overlong_hints", 0, -1)),
                ratchet("hints limited under [docs]", &[("[ai_tag]\nmax_overlong_hints = 0\n", ""), ("[docs]\n", "[docs]\nmax_overlong_hints = 3\n")], &[], &raised("max_overlong_hints", 3, 0)),
                ratchet("a key without a floor", &[("max_stub_verb_pages\t1", "max_stub_verb_pages\tone")], &[], "doc-ratchet-floor.tsv records no floor for 'max_stub_verb_pages', so nothing bounds its ceiling"),
                ratchet("no floor at all", &[], &[(FLOOR, "# key\tfloor\n")], "cannot run: ROOT/usr/share/mios/reference/doc-ratchet-floor.tsv records no floor, so no ceiling was compared"),
                ratchet("no floor file", &[], &[(FLOOR, "gone:")], "cannot run: ROOT/usr/share/mios/reference/doc-ratchet-floor.tsv: No such file..."),
                ratchet("too many files", &[], &[(&extra, "x")], &harvested(3, "files", 2)),
                ratchet("too many words", &[], &[(&extra, "gone:"), (&format!("{PAGES}/b.md"), "a b c d")], &harvested(7, "words", 6)),
                ratchet("too many of both", &[("max_words = 6", "max_words = 3")], &[(&extra, "x")], &[harvested(3, "files", 2), harvested(5, "words", 3)].join("\n")),
                ratchet("another area", &[("[docs.harvest]\n", "[docs.harvest]\ndir = \"/kept\"\n")], &[("kept/a.md", "a b c d e f g")], &harvested(7, "words", 6)),
                ratchet("an area that was emptied", &[("[docs.harvest]\n", "[docs.harvest]\ndir = \"none\"\n")], &[], held),
                ratchet("an area without a ceiling", &[("max_words = 6\n", "")], &[], "[docs.harvest] max_files/max_words are absent: the _harvest area has no ceiling"),
                ratchet("[docs] is not a table", &[], &[(support::SSOT, "docs = \"x\"\n")], "cannot run: usr/share/mios/mios.toml: [docs] is not a table"),
                ratchet("a ceiling that is no number", &[("refs = 1", "refs = \"many\"")], &[], "cannot run: usr/share/mios/mios.toml: max_stale_refs is not an integer: \"many\""),
                ratchet("no SSOT", &[], &[(support::SSOT, "gone:")], "cannot run: ROOT/usr/share/mios/mios.toml: No such file..."),
                links("the contents name a chapter and its anchor", &[], &[], resolve),
                links("a link without an anchor", &[("#01_intro)", ")")], &[], resolve),
                links("an anchor in capitals", &[("<a name", "<A NAME")], &[], resolve),
                links("a chapter that is not there", &[("(manual/ch01-intro.md", "(manual/ch01-missing.md")], &[], "manual.md -> missing chapter file: manual/ch01-missing.md#01_intro\nchapter unreachable from the ToC: manual/ch01-intro.md"),
                links("an anchor that is not there", &[("#01_intro", "#not_there")], &[], "manual.md -> missing anchor: manual/ch01-intro.md#not_there"),
                links("a chapter outside the contents", &[], &[("usr/share/doc/mios/manual/ch02-orphan.md", "# Chapter 02\n")], "chapter unreachable from the ToC: manual/ch02-orphan.md"),
                links("two chapters of one number", &[(")\n", ") [b](manual/ch1-b.md)\n")], &[("usr/share/doc/mios/manual/ch1-b.md", "")], "duplicate chapter number 01: manual/ch01-intro.md, manual/ch1-b.md"),
                links("a sibling that is not there", &[], &[(NOTE, "see [b](./b.md#x)\n")], "usr/share/doc/mios/target/a.md links to ./b.md, which does not exist"),
                links("a sibling that is there", &[], &[(NOTE, "see [b](./b.md)\n"), ("usr/share/doc/mios/target/b.md", "# B\n")], resolve),
                links("a parent that is not there", &[], &[(NOTE, "see [x](../concepts/x.md)\n")], "usr/share/doc/mios/target/a.md links to ../concepts/x.md, which does not exist"),
                links("a parent reached by name alone", &[], &[(NOTE, "[up](../no-such-dir/../manual.md#y)")], resolve),
                links("a path from the root of the tree", &[], &[(NOTE, "see [x](usr/share/mios/gone.toml)\n")], resolve),
                links("no manual", &[], &[(TOC, "gone:")], "cannot run: manual entry point missing: ROOT/usr/share/doc/mios/manual.md"),
                links("no chapter", &[], &[(TOC, "Nothing.\n"), (CHAPTER, "gone:"), ("usr/share/doc/mios/manual/a.md", "")], "cannot run: usr/share/doc/mios/manual holds no chapter, so no link to one was checked"),
                links("no chapter directory", &[], &[(TOC, "Nothing.\n"), (CHAPTER, "gone:")], "cannot run: ROOT/usr/share/doc/mios/manual: No such file..."),
            ],
            run,
        );
    }

    #[test]
    fn headers_resolvers_and_redaction() {
        let syntax =
            |name: &str, files: Pairs, want: &str| row(name, "header-syntax", &[], files, want);
        let prose = |name: &str, files: Pairs, want: &str| {
            row(name, "no-generated-prose", &[], files, want)
        };
        let redact = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "redact-coverage", edit, files, want)
        };
        let wrong = |files: &[&str]| {
            let lines = files.iter().map(|f| {
                format!("{f} carries a C-style AI header, but this format comments with #")
            });
            lines.collect::<Vec<_>>().join("\n")
        };
        let own = "clean: every AI header uses its format's comment character";
        let bare = "clean: zero AI-hint prose or unit comment values in resolvers";
        let covered = "clean: persist redaction covers the schema (5 redacted, 1 exempt, 6 tables)";
        let bad = "/* AI-hint: x */\n";
        let many: Vec<_> = (10..32).map(|n| format!("{n}.sh")).collect();
        let many: Vec<_> = many.iter().map(String::as_str).collect();
        let planted: Vec<_> = many.iter().map(|n| (*n, bad)).collect();
        let formats = HASH_COMMENT.map(|e| format!("x.{e}"));
        let (first, rest) = formats.split_at(11);
        let of = |names: &[String]| {
            let mut names: Vec<_> = names.iter().map(String::as_str).collect();
            names.sort_unstable();
            row(
                names[0],
                "header-syntax",
                &[],
                &names.iter().map(|n| (*n, bad)).collect::<Vec<_>>(),
                &wrong(&names),
            )
        };
        every(
            BASES,
            &[
                syntax("a header in its own format", &[], own),
                syntax("formats with C-style comments", &[("a.rs", bad), ("a.css", bad)], own),
                syntax("a comment after code", &[("a.sh", "code(); /* AI-doc: trailing */\n")], own),
                of(first),
                of(rest),
                syntax("every header word, on a later line", &[("a.service", "[Unit]\n/* AI-doc: x */\n"), ("b.toml", "x = 1\r/*AI-related: x */"), ("c.py", "\r\n/*\n AI-hint: x */")], &wrong(&["a.service", "b.toml", "c.py"])),
                syntax("units that are no service", &[("a.target", bad), ("b.timer", bad)], &wrong(&["a.target", "b.timer"])),
                syntax("a byte that is no text", &[("a.sh", "raw:\u{ff}/* AI-hint: x */\n")], &wrong(&["a.sh"])),
                syntax("22 findings", &planted, &(wrong(&many[..20]) + "\n... and 2 more")),
                syntax("a deleted file", &[("b.sh", "gone:/* AI-hint: x */\n")], own),
                syntax("every file deleted", &[("a.conf", "gone:")], "cannot run: no tracked file of a format that comments with # is in the worktree, so no header was inspected"),
                syntax("nothing tracked", &[(".git/index", "gone:")], "cannot run: git ls-files listed no tracked file in ROOT..."),
                syntax("not a checkout", &[(".git", "gone:")], "cannot run: git ls-files failed in ROOT (exit 128)..."),
                prose("generated values", &[], bare),
                prose("a header line", &[(RESOLVERS[0], "X=1\n# AI-hint: prose\nexport Y=1\n")], "automation/lib/globals.sh:2 contains prose header 'AI-hint:'"),
                prose("a unit comment in each", &[(RESOLVERS[0], "MIOS_UNITS_FOO_COMMENT=\"body\"\n"), (RESOLVERS[1], "\r\n$MIOS_UNITS_FOO_COMMENT='body'\r\n")], "automation/lib/globals.sh:1 contains unit comment assignment 'MIOS_UNITS_*_COMMENT='\nautomation/lib/globals.ps1:2 contains unit comment assignment 'MIOS_UNITS_*_COMMENT='"),
                prose("one resolver gone", &[(RESOLVERS[1], "gone:")], "cannot run: ROOT/automation/lib/globals.ps1: No such file..."),
                redact("every table classified", &[], &[], covered),
                redact("a new table", &[("CREATE TABLE event", "CREATE TABLE new_sink (id int);\nCREATE TABLE event")], &[], "schema table classified in NEITHER redact nor exempt: new_sink"),
                redact("a table in both lists", &[("[\"agent_keypair\"", "[\"agent_keypair\", \"scratch\"")], &[], "table classified in BOTH redact and exempt: scratch"),
                redact("a table the schema lacks", &[("[\"agent_keypair\"", "[\"agent_keypair\", \"ghost\"")], &[], "classified table absent from the schema: ghost"),
                redact("free text made exempt", &[(", \"scratch\"", ""), ("[\"agent_keypair\"", "[\"agent_keypair\", \"scratch\"")], &[], "free-text agent table must stay redacted: scratch"),
                redact("a hardcoded loop", &[("def", "any(t in sql for t in (\n    \"knowledge\", \"agent_memory\"))\ndef")], &[], "memory/pg.py still hardcodes its redaction table tuple"),
                redact("a writer that ignores the SSOT", &[("_redact_cfg", "other")], &[], "memory/pg.py does not read [security.redact] from the SSOT"),
                redact("both writer defects", &[], &[(PERSIST, "for t in (\"knowledge\", \"event\"): ...\n")], "memory/pg.py still hardcodes its redaction table tuple\nmemory/pg.py does not read [security.redact] from the SSOT"),
                redact("another tuple of the same tables", &[("...\n", "...\nif v and table in (\"knowledge\", \"agent_memory\"): ...\n")], &[], covered),
                redact("a list that is no list", &[("[\"agent_keypair\"]", "\"agent_keypair\"")], &[], "cannot run: usr/share/mios/mios.toml: security.redact.exempt is not a list of strings"),
                redact("no schema", &[], &[(SCHEMA, "gone:")], "cannot run: ROOT/usr/share/mios/postgres/schema-init.sql: No such file..."),
                redact("no writer", &[], &[(PERSIST, "gone:")], "cannot run: ROOT/usr/lib/mios/agent-pipe/mios_pipe/memory/pg.py: No such file..."),
            ],
            run,
        );
    }

    #[test]
    fn a_near_copy_of_a_shipped_document_is_named() {
        let run = |files: &[(&str, &str)]| {
            let tmp = tempfile::tempdir().unwrap();
            for (path, text) in files {
                let path = tmp.path().join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
            }
            or_cannot_run(near_duplicates(tmp.path()))
        };
        let finds = |check: Check, want: &[&str]| {
            assert_eq!(check.cannot_run, None);
            assert_eq!(check.findings, want);
        };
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
            run(&files)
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
        finds(run(&nested), &[&found(100).replace(shipped, deep)]);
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
        assert!(run(&[(support::SSOT, "")]).cannot_run.is_some());
    }

    #[test]
    fn the_two_comment_lexers() {
        let built = |file: &str| {
            let blocks = mios_comment_lex::lex_file(file);
            serde_json::to_string(&blocks).map_err(|e| e.to_string())
        };
        type Lexer<'a> = &'a dyn Fn(&str) -> Result<String, String>;
        let agree = "both comment lexers agree on 2 non-Python source files";
        let tree: Pairs = &[
            (
                "tools/a.sh",
                "#!/bin/sh\n# One comment.\ncat <<E\n# x\nE\ntrue # two\n",
            ),
            // Read line by line although it is Python: its docstring is not compared.
            (
                "usr/libexec/mios/verb",
                "#!/usr/bin/python3\n'''doc'''\n# a\n",
            ),
            ("b.py", "# not compared\n"),
            ("notes.txt", "# not a source\n"),
        ];
        const TWO: &str = "2 files lex differently:";
        const ONE: &str = "1 files lex differently:";
        const FAILED: &str = "tools/a.sh: native lexer execution failed: ";
        let rows: &[(&str, Pairs, Lexer, &[&str])] = &[
            ("the built lexer", tree, &built, &[agree]),
            (
                "a lexer that finds nothing",
                tree,
                &|_| Ok("[]".into()),
                &[
                    TWO,
                    "tools/a.sh: 2 census vs 0 native blocks; first differing: census-only {",
                    "usr/libexec/mios/verb: 2 census vs 0 native blocks",
                ],
            ),
            (
                "a lexer that reads one field differently",
                &tree[..1],
                &|file| Ok(built(file)?.replace("\"attach\":\"inline\"", "\"attach\":\"orphan\"")),
                &[ONE, "tools/a.sh: 2 census vs 2 native blocks"],
            ),
            (
                "a lexer that fails",
                &tree[..1],
                &|_| Err("exit status: 3".into()),
                &[ONE, &(FAILED.to_owned() + "exit status: 3")],
            ),
            (
                "a lexer that prints no list",
                &tree[..1],
                &|_| Ok("{}".into()),
                &[ONE, &(FAILED.to_owned() + "invalid type")],
            ),
            (
                "a tree without sources",
                &tree[2..],
                &built,
                &["no source file was compared, so equivalence is unproven"],
            ),
        ];
        for (name, files, lexer, want) in rows {
            let dir = tempfile::tempdir().unwrap();
            crate::doc_refs::fixture::plant(dir.path(), files.iter().copied());
            let check = comment_lexers(dir.path(), lexer).unwrap();
            let clean = check.findings.is_empty();
            let said = if clean {
                vec![check.summary]
            } else {
                check.findings
            };
            assert_eq!(clean, *want == [agree], "{name}: {said:?}");
            assert_eq!(said.len(), want.len(), "{name}: {said:?}");
            for (said, want) in said.iter().zip(*want) {
                assert!(said.starts_with(want), "{name}: {said}");
            }
        }
        assert!(no_comment_lexer(false).summary.starts_with("SKIPPED: "));
        let missing = no_comment_lexer(true).findings.concat();
        assert!(missing.ends_with("were never compared (MIOS_DRIFT_REQUIRE_TOOLS=1)"));
    }
}
