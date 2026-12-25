// AI-hint: Two hygiene checks: every Rust crate has a test that asserts something or is registered as untested, and every SQL table in schema-init.sql has a declared consumer or is registered as unconsumed.
// AI-related: src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/share/mios/postgres/schema-init.sql
use super::support::{at, is_tracked, ported_source, ssot, text_lossy, Check};
use regex::{escape, Regex};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

pub const CHECKS: &[super::Named] = &[
    ("rust-test-coverage", |ctx| {
        rust_test_coverage(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
    ("schema-consumers", |ctx| {
        schema_consumers(&ctx.root).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const WORKSPACES: [&str; 2] = ["src/mios-rs", "tools/native"];
const TEST_MARKERS: [&str; 3] = ["#[test]", "#[tokio::test]", "#[rstest]"];
const PRIMITIVE_WORDS: [&str; 8] = ["true", "false", "Ok", "Err", "Some", "None", "self", "Self"];

const SCHEMA: &str = "usr/share/mios/postgres/schema-init.sql";
// These surfaces mention a table without reading or writing it. A .toml counts among them so that
// the register cannot satisfy itself.
const NON_CONSUMER_SUFFIXES: [&str; 8] = [
    ".md", ".txt", ".tsv", ".json", ".snap", ".toml", ".negbak", ".bak",
];
const NON_CONSUMER_DIRS: [&str; 4] = [
    "/docs/",
    "usr/share/doc/",
    "usr/share/mios/reference/",
    "tasks.jsonl",
];
const GENERATED_MARKER: &str = "GENERATED IN FULL from usr/share/mios/mios.toml";

fn re(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// A file as Python's text mode gives it: every line ending is `\n`.
fn read(path: &Path) -> Result<String, String> {
    text_lossy(path)
        .map(|t| t.replace("\r\n", "\n").replace('\r', "\n"))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// Every .rs file below `dir`, whatever its directories are called; none when `dir` is absent.
fn rust_files(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let mut files = Vec::new();
    if !dir.is_dir() {
        return Ok(files);
    }
    let unreadable = |e| format!("{}: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        if path.is_dir() {
            if !path.is_symlink() {
                files.extend(rust_files(&path)?);
            }
        } else if path.to_string_lossy().ends_with(".rs") {
            files.push(path);
        }
    }
    Ok(files)
}

/// The text up to the parenthesis closing the one just before `body`; None when it never closes.
fn arguments(body: &str) -> Option<&str> {
    let (mut depth, mut quote, mut escaped) = (1, None, false);
    for (i, c) in body.char_indices() {
        match (quote, c) {
            _ if escaped => escaped = false,
            (Some(_), '\\') => escaped = true,
            (Some(q), _) if q == c => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '(') => depth += 1,
            (None, ')') => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return Some(&body[..i]);
        }
    }
    None
}

fn rust_test_coverage(root: &Path) -> Result<Check, String> {
    let assertion = re(r"\bassert(?:_eq|_ne|_matches)?\s*!\s*\(")?;
    let string = re(r#""([^"\\]|\\.)*""#)?;
    let character = re(r"'([^'\\]|\\.)*'")?;
    let comment = re("//.*")?;
    let word = re(r"\b[A-Za-z_][A-Za-z0-9_]*\b")?;
    // An assertion over literals alone proves nothing.
    let is_meaningful = |args: &str| {
        let args = string.replace_all(args, "\"\"");
        let args = character.replace_all(&args, "''");
        let args = comment.replace_all(&args, "");
        let mut words = word.find_iter(&args);
        words.any(|w| !PRIMITIVE_WORDS.contains(&w.as_str()))
    };
    let is_tested = |dir: &Path| -> Result<bool, String> {
        let (mut marked, mut asserts) = (false, false);
        for sub in ["src", "tests", "benches"] {
            for file in rust_files(&dir.join(sub))? {
                let body = read(&file)?;
                marked = marked || TEST_MARKERS.iter().any(|m| body.contains(m));
                asserts = asserts
                    || assertion
                        .find_iter(&body)
                        .filter_map(|m| arguments(&body[m.end()..]))
                        .any(is_meaningful);
                if marked && asserts {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    };

    let config = ssot(root)?;
    let none = toml::Table::new();
    let registered = match at(&config, "rust.untested_crates") {
        Some(table) => table
            .as_table()
            .ok_or("[rust].untested_crates is not a table")?,
        None => &none,
    };

    let (mut findings, mut untested, mut seen) = (Vec::new(), Vec::new(), 0);
    for workspace in WORKSPACES {
        let dir = root.join(workspace);
        if !dir.is_dir() {
            findings.push(format!(
                "workspace {workspace} is missing -- the gate has nothing to inspect"
            ));
            continue;
        }
        let unreadable = |e| format!("{}: {e}", dir.display());
        let mut crates = Vec::new();
        for entry in std::fs::read_dir(&dir).map_err(unreadable)? {
            let entry = entry.map_err(unreadable)?;
            if entry.path().join("Cargo.toml").is_file() {
                crates.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
        crates.sort();
        seen += crates.len();
        for name in crates {
            if !is_tested(&dir.join(&name))? {
                untested.push(format!("{workspace}/{name}"));
            }
        }
    }
    if seen == 0 {
        let why = "no crate was inspected -- an empty scan reports the same green as a clean one";
        return Ok(Check::of(vec![why.into()], ""));
    }

    for name in &untested {
        match registered.get(name) {
            None => {
                let mut lines = 0;
                for file in rust_files(&root.join(name).join("src"))? {
                    lines += read(&file)?.lines().count();
                }
                findings.push(format!(
                    "{name} ships {lines} source line(s) and not one test; cargo test reports ok for it regardless"
                ));
            }
            Some(reason) if reason.as_str().is_some_and(|r| r.trim().is_empty()) => {
                findings.push(format!("{name} is registered as untested with no reason"));
            }
            Some(_) => {}
        }
    }
    for name in registered.keys().filter(|name| !untested.contains(name)) {
        findings.push(format!(
            "{name} is registered as untested but now has tests -- remove the entry and lower the ceiling"
        ));
    }

    let count = untested.len();
    let Some(ceiling) = at(&config, "rust.max_untested_crates") else {
        findings.push("[rust] has no max_untested_crates -- an absent ceiling is a broken ratchet, not an open one".into());
        return Ok(Check::of(findings, ""));
    };
    let ceiling = ceiling
        .as_integer()
        .ok_or("[rust].max_untested_crates is not an integer")?;
    if i64::try_from(count).map_or(true, |n| n > ceiling) {
        findings.push(format!("untested crates {count} > ceiling {ceiling}"));
    }
    Ok(Check::of(
        findings,
        format!("{seen} crate(s); {count} untested and registered (ceiling {ceiling})"),
    ))
}

/// None when `rel` is a tracked code file addressing `table` in SQL position (under any schema
/// qualifier) or as a quoted name; else the reason it does not count.
fn not_a_consumer(root: &Path, rel: &str, table: &str) -> Result<Option<&'static str>, String> {
    if rel == SCHEMA
        || NON_CONSUMER_SUFFIXES.iter().any(|s| rel.ends_with(s))
        || NON_CONSUMER_DIRS.iter().any(|d| rel.contains(d))
    {
        return Ok(Some(
            "is a doc/config/schema surface, which mentions a table without consuming it",
        ));
    }
    if !is_tracked(root, rel)? {
        return Ok(Some("is not tracked"));
    }
    let path = root.join(rel);
    let Some(text) = ported_source(root, &path).or_else(|| read(&path).ok()) else {
        return Ok(Some("cannot be read"));
    };
    let head = text.char_indices().nth(4096).map_or(text.len(), |(i, _)| i);
    if text[..head].contains(GENERATED_MARKER) {
        return Ok(Some(
            "is generated from mios.toml, so it only echoes the SSOT",
        ));
    }
    let short = escape(table.rsplit('.').next().unwrap_or(table));
    let addressed = re(&format!(
        r#"(?i:\b(?:FROM|JOIN|INTO|UPDATE|TABLE)\s+(?:\w+\.)?{short}\b)|["']{short}["']"#
    ))?;
    Ok((!addressed.is_match(&text))
        .then_some("does not address the table in a SQL keyword position or as a quoted name"))
}

/// The tables named in `[schema].unconsumed`; a row without a name counts for nothing.
fn unconsumed(config: &toml::Value) -> Result<BTreeSet<&str>, String> {
    if config
        .get("schema")
        .is_some_and(|schema| !schema.is_table())
    {
        return Err("[schema] is not a table".into());
    }
    let Some(rows) = at(config, "schema.unconsumed") else {
        return Ok(BTreeSet::new());
    };
    let rows = rows
        .as_array()
        .ok_or("[schema].unconsumed is not an array")?;
    let mut names = BTreeSet::new();
    for table in rows.iter().filter_map(|row| row.get("table")) {
        let name = table
            .as_str()
            .ok_or("[schema].unconsumed has a table name that is not a string")?;
        if !name.is_empty() {
            names.insert(name);
        }
    }
    Ok(names)
}

fn schema_consumers(root: &Path) -> Result<Check, String> {
    let config = ssot(root)?;
    let registered = unconsumed(&config)?;

    let path = root.join(SCHEMA);
    let sql = if path.is_file() {
        read(&path)?
    } else {
        String::new()
    };
    let create = re(r#"(?i)CREATE TABLE(?:\s+IF NOT EXISTS)?\s+([A-Za-z0-9_."]+)\s*\("#)?;
    let mut tables: Vec<&str> = Vec::new();
    for (_, [name]) in create.captures_iter(&sql).map(|c| c.extract()) {
        let name = name.trim_matches('"');
        if !tables.contains(&name) {
            tables.push(name);
        }
    }
    if tables.is_empty() {
        let tracked = is_tracked(root, SCHEMA)
            .map_err(|e| format!("cannot tell whether {SCHEMA} is tracked: {e}"))?;
        return Ok(if tracked {
            let why = format!("{SCHEMA} is tracked but declares no CREATE TABLE -- the gate's whole subject is missing, which is not a pass");
            Check::of(vec![why], "")
        } else {
            Check::pass("schema-init.sql declares no tables (partial checkout)")
        });
    }

    let consumer_line = re(r"(?m)^--\s*consumer:\s*(\S+)\s+(\S+)\s*$")?;
    let (mut findings, mut consumed, mut refused) = (Vec::new(), BTreeSet::new(), BTreeSet::new());
    for (_, [table, file]) in consumer_line.captures_iter(&sql).map(|c| c.extract()) {
        if !tables.contains(&table) {
            findings.push(format!(
                "consumer manifest names {table}, which schema-init.sql does not declare"
            ));
            continue;
        }
        let why = not_a_consumer(root, file, table)
            .map_err(|e| format!("cannot verify consumer manifest: {e}"))?;
        if let Some(why) = why {
            refused.insert(table);
            findings.push(format!("consumer manifest: {file} for {table} {why}"));
        } else {
            consumed.insert(table);
        }
    }
    for table in &tables {
        if registered.contains(table) {
            if consumed.contains(table) {
                findings.push(format!("{table} is in [schema].unconsumed but now HAS a consumer -- remove its entry; the register only shrinks"));
            }
        } else if !consumed.contains(table) && !refused.contains(table) {
            findings.push(format!("{table} has no reader and no writer declared -- add a `-- consumer: {table} <file>` line to schema-init.sql, drop it, or record it in [schema].unconsumed with a reason"));
        }
    }
    for table in registered.iter().filter(|table| !tables.contains(table)) {
        findings.push(format!("[schema].unconsumed names {table}, which schema-init.sql no longer declares -- drop the entry"));
    }
    // On a clean run every registered table is declared and has no consumer.
    let summary = format!(
        "every schema table has a consumer (tables={} registered-unconsumed={})",
        tables.len(),
        registered.len()
    );
    Ok(Check::of(findings, summary))
}

#[cfg(test)]
mod tests {
    use super::super::support::{
        fixture::{verify, Do, Do::*, Row},
        SSOT,
    };
    use super::{CHECKS, SCHEMA};

    #[test]
    fn untested_crates_and_dead_tables_are_named() {
        const TESTED: &str = "#[test]\nfn t() { assert_eq!(f(\")\"), 1); }\n";
        const CRATES: &str = "rust-test-coverage";
        const TABLES: &str = "schema-consumers";
        const ONE_CRATE: &[Do] = &[
            Write("src/mios-rs/a/Cargo.toml", ""),
            Write("src/mios-rs/a/src/lib.rs", "pub fn dummy() {}\n"),
            Write("tools/native/x", ""),
        ];
        const PLANNED: Do = Write(
            SSOT,
            "[schema]\nunconsumed = [{ table = \"ghost\", reason = \"planned\" }]\n",
        );
        const GHOST: Do = Write(SCHEMA, "CREATE TABLE IF NOT EXISTS ghost (id bigint);\n");
        const GHOST_IS_DEAD: &str = "ghost has no reader and no writer declared -- add a `-- consumer: ghost <file>` line to schema-init.sql, drop it, or record it in [schema].unconsumed with a reason";
        const LIVE: &[Do] = &[
            Write(SSOT, "[schema]\nunconsumed = [{ table = \"planned\" }]\n"),
            Write(SCHEMA, "CREATE TABLE live (id int);\nCREATE TABLE \"planned\" (id int);\n-- consumer: live a.py\n"),
            Write("a.py", "t = \"live\"\n"),
        ];
        // Both dead tables collide with text elsewhere: a common word in prose and in the SQL of an
        // undeclared file, and a nonsense name in a comment.
        const COLLIDING: &str = "CREATE SCHEMA IF NOT EXISTS x;\nCREATE TABLE IF NOT EXISTS x.live_t (id int);\nCREATE TABLE IF NOT EXISTS items (id int);\nCREATE TABLE IF NOT EXISTS zqxvk9 (id int);\n-- consumer: x.live_t usr/libexec/reader.py\n";
        const READER: Do = Write("usr/libexec/reader.py", "# list items from the queue; zqxvk9 is only in a comment\nq = \"SELECT c.id FROM x.users u JOIN x.live_t c ON c.id = u.id\"\nother = \"SELECT * FROM items_view; UPDATE items SET id = 1\"\n");
        const BOTH: Do = Write(SSOT, "[schema]\nunconsumed = [{ table = \"items\", reason = \"t\" }, { table = \"zqxvk9\", reason = \"t\" }]\n");
        const REFUSED: Do = Write(".git", "broken");
        let with_ghost = format!("{COLLIDING}-- consumer: ghost usr/libexec/reader.py\n");
        let rows: &[Row] = &[
            (
                "literals alone, a marker alone and an assertion alone prove nothing",
                CRATES,
                &[&[
                    Write(SSOT, "[rust]\nmax_untested_crates = 0\n[rust.untested_crates]\n\"tools/native/b\" = \"tiny\"\n"),
                    Write("src/mios-rs/a/Cargo.toml", ""),
                    Write("src/mios-rs/a/src/lib.rs", "#[test]\nfn t() { assert!(true, 'x', \"f(x)\" // why\n); }\n"),
                    Write("src/mios-rs/c/Cargo.toml", ""),
                    Write("src/mios-rs/c/src/lib.rs", "#[test]\nfn t() {}\n"),
                    Write("src/mios-rs/d/Cargo.toml", ""),
                    Write("src/mios-rs/d/src/lib.rs", "fn t() { assert!(x); }\n"),
                    Write("tools/native/b/Cargo.toml", ""),
                    Write("tools/native/b/src/target/lib.rs", TESTED),
                ]],
                &[],
                &[
                    "src/mios-rs/a ships 3 source line(s) and not one test; cargo test reports ok for it regardless",
                    "src/mios-rs/c ships 2 source line(s) and not one test; cargo test reports ok for it regardless",
                    "src/mios-rs/d ships 1 source line(s) and not one test; cargo test reports ok for it regardless",
                    "tools/native/b is registered as untested but now has tests -- remove the entry and lower the ceiling",
                    "untested crates 3 > ceiling 0",
                ],
            ),
            (
                "every kind of test, and a registered crate",
                CRATES,
                &[&[
                    Write(SSOT, "[rust]\nmax_untested_crates = 1\n[rust.untested_crates]\n\"tools/native/b\" = \"tiny\"\n"),
                    Write("src/mios-rs/a/Cargo.toml", ""),
                    Write("src/mios-rs/a/tests/t.rs", TESTED),
                    Write("src/mios-rs/c/Cargo.toml", ""),
                    Write("src/mios-rs/c/src/lib.rs", "#[tokio::test]\nasync fn t() { assert_ne!(f(), 1); }\n"),
                    Write("src/mios-rs/d/Cargo.toml", ""),
                    Write("src/mios-rs/d/benches/b.rs", "#[rstest]\nfn t() { assert_matches!(f(), 1); }\n"),
                    Write("src/mios-rs/notes.md", ""),
                    Write("tools/native/b/Cargo.toml", ""),
                ]],
                &[],
                &["clean: 4 crate(s); 1 untested and registered (ceiling 1)"],
            ),
            (
                "a registered crate above the ceiling",
                CRATES,
                &[ONE_CRATE, &[Write(SSOT, "[rust]\nmax_untested_crates = 0\nuntested_crates = { \"src/mios-rs/a\" = \"tiny\" }\n")]],
                &[],
                &["untested crates 1 > ceiling 0"],
            ),
            (
                "no reason, no ceiling, no second workspace",
                CRATES,
                &[&[
                    Write(SSOT, "[rust.untested_crates]\n\"src/mios-rs/a\" = \" \"\n"),
                    Write("src/mios-rs/a/Cargo.toml", ""),
                ]],
                &[],
                &[
                    "workspace tools/native is missing -- the gate has nothing to inspect",
                    "src/mios-rs/a is registered as untested with no reason",
                    "[rust] has no max_untested_crates -- an absent ceiling is a broken ratchet, not an open one",
                ],
            ),
            (
                "no crate at all",
                CRATES,
                &[&[Write(SSOT, ""), Write("src/mios-rs/a/src/lib.rs", TESTED)]],
                &[],
                &["no crate was inspected -- an empty scan reports the same green as a clean one"],
            ),
            (
                "a source that cannot be read",
                CRATES,
                &[ONE_CRATE, &[Write(SSOT, "[rust]\nmax_untested_crates = 9\n"), Link("src/mios-rs/a/src/lib.rs", "gone")]],
                &[],
                &["cannot run: <root>/src/mios-rs/a/src/lib.rs: No such file or directory (os error 2)"],
            ),
            (
                "a register that is not a table",
                CRATES,
                &[ONE_CRATE, &[Write(SSOT, "[rust]\nuntested_crates = 1\n")]],
                &[],
                &["cannot run: [rust].untested_crates is not a table"],
            ),
            (
                "a ceiling that is not a number",
                CRATES,
                &[ONE_CRATE, &[Write(SSOT, "[rust]\nmax_untested_crates = \"9\"\n")]],
                &[],
                &["cannot run: [rust].max_untested_crates is not an integer"],
            ),
            (
                "no mios.toml for the crates",
                CRATES,
                &[ONE_CRATE],
                &[],
                &["cannot run: <root>/usr/share/mios/mios.toml: No such file or directory (os error 2)"],
            ),
            (
                "dead, misdeclared and stale tables",
                TABLES,
                &[&[
                    Write(SSOT, "[schema]\nunconsumed = [{ table = \"live\" }, { table = \"gone\" }]\n"),
                    Write(
                        SCHEMA,
                        "CREATE TABLE IF NOT EXISTS live (id int);\ncreate table s.word (id int);\nCREATE TABLE dead (id int);\nCREATE TABLE echo (id int);\n\
                         -- consumer: live lib/a.py\n-- consumer: s.word lib/a.py\n-- consumer: echo lib/gen.sh\n-- consumer: other lib/a.py\n\
                         -- consumer: echo lib/none.py\n-- consumer: echo lib/a.md\n-- consumer: echo lib/unread.py\n\
                         -- consumer: echo usr/share/doc/a.py\n-- consumer: echo usr/share/mios/postgres/schema-init.sql\n",
                    ),
                    Write("lib/a.py", "word = 1\nq = 'select * from public.live'\n"),
                    Write("lib/a.md", "'echo'\n"),
                    Write("lib/gen.sh", "# GENERATED IN FULL from usr/share/mios/mios.toml\nT='echo'\n"),
                    Write("lib/unread.py", "'echo'\n"),
                    Write("usr/share/doc/a.py", "'echo'\n"),
                ]],
                &[Remove("lib/unread.py")],
                &[
                    "consumer manifest: lib/a.py for s.word does not address the table in a SQL keyword position or as a quoted name",
                    "consumer manifest: lib/gen.sh for echo is generated from mios.toml, so it only echoes the SSOT",
                    "consumer manifest names other, which schema-init.sql does not declare",
                    "consumer manifest: lib/none.py for echo is not tracked",
                    "consumer manifest: lib/a.md for echo is a doc/config/schema surface, which mentions a table without consuming it",
                    "consumer manifest: lib/unread.py for echo cannot be read",
                    "consumer manifest: usr/share/doc/a.py for echo is a doc/config/schema surface, which mentions a table without consuming it",
                    "consumer manifest: usr/share/mios/postgres/schema-init.sql for echo is a doc/config/schema surface, which mentions a table without consuming it",
                    "live is in [schema].unconsumed but now HAS a consumer -- remove its entry; the register only shrinks",
                    "dead has no reader and no writer declared -- add a `-- consumer: dead <file>` line to schema-init.sql, drop it, or record it in [schema].unconsumed with a reason",
                    "[schema].unconsumed names gone, which schema-init.sql no longer declares -- drop the entry",
                ],
            ),
            (
                "a consumed and a registered table",
                TABLES,
                &[LIVE],
                &[],
                &["clean: every schema table has a consumer (tables=2 registered-unconsumed=1)"],
            ),
            (
                "a consumer compiled into miosd is read in the module that names it",
                TABLES,
                &[LIVE, &[
                    Link("a.py", "../usr/bin/miosd"),
                    Write("src/mios-rs/mios-runtime/src/port/a.rs", "// a.py reads \"live\"\n"),
                    Write("src/mios-rs/mios-runtime/src/port/b.rs", "&[(\n\"a.py\", main)];\nconst Q: &str = \"SELECT 1 FROM live\";\n"),
                ]],
                &[],
                &["clean: every schema table has a consumer (tables=2 registered-unconsumed=1)"],
            ),
            (
                "that module does not address the table",
                TABLES,
                &[LIVE, &[
                    Link("a.py", "../usr/bin/miosd"),
                    Write("src/mios-rs/mios-runtime/src/port/b.rs", "&[(\"a.py\", main)];\n"),
                ]],
                &[],
                &["consumer manifest: a.py for live does not address the table in a SQL keyword position or as a quoted name"],
            ),
            (
                "no module names it",
                TABLES,
                &[LIVE, &[
                    Link("a.py", "../usr/bin/miosd"),
                    Write("src/mios-rs/mios-runtime/src/port/b.rs", "&[(\"b.py\", main)]; \"live\"\n"),
                ]],
                &[],
                &["consumer manifest: a.py for live cannot be read"],
            ),
            (
                "names used elsewhere do not make a table live",
                TABLES,
                &[&[Write(SSOT, "[schema]\nunconsumed = []\n"), Write(SCHEMA, COLLIDING), READER]],
                &[],
                &["items has no reader and no writer declared*", "zqxvk9 has no reader and no writer declared*"],
            ),
            (
                "those tables once registered",
                TABLES,
                &[&[BOTH, Write(SCHEMA, COLLIDING), READER]],
                &[],
                &["clean: every schema table has a consumer (tables=3 registered-unconsumed=2)"],
            ),
            (
                "a declared consumer that never names its table",
                TABLES,
                &[&[BOTH, Write(SCHEMA, COLLIDING), Write("usr/libexec/reader.py", "print('nothing here')\n")]],
                &[],
                &["consumer manifest: usr/libexec/reader.py for x.live_t does not address the table in a SQL keyword position or as a quoted name"],
            ),
            (
                "a consumer of a table that is not declared",
                TABLES,
                &[&[BOTH, Write(SCHEMA, &with_ghost), READER]],
                &[],
                &["consumer manifest names ghost, which schema-init.sql does not declare"],
            ),
            (
                "a mention in a document or in mios.toml is no consumer",
                TABLES,
                &[&[
                    Write(SSOT, "# policy mentions ghost\n[schema]\nunconsumed = [{ table = \"\" }, { reason = \"ghost\" }]\n"),
                    GHOST,
                    Write("usr/share/doc/mios/notes.md", "the ghost table is planned\n"),
                ]],
                &[],
                &[GHOST_IS_DEAD],
            ),
            (
                "a projection that echoes the register leaves the table registered",
                TABLES,
                &[&[
                    PLANNED,
                    GHOST,
                    Write("automation/lib/globals.sh", "# AI-hint: GENERATED IN FULL from usr/share/mios/mios.toml\nMIOS_SCHEMA_UNCONSUMED_0_TABLE='ghost'\n"),
                ]],
                &[],
                &["clean: every schema table has a consumer (tables=1 registered-unconsumed=1)"],
            ),
            (
                "the tracked schema is gone",
                TABLES,
                &[LIVE],
                &[Remove(SCHEMA)],
                &["usr/share/mios/postgres/schema-init.sql is tracked but declares no CREATE TABLE -- the gate's whole subject is missing, which is not a pass"],
            ),
            (
                "a checkout that never had the schema",
                TABLES,
                &[LIVE],
                &[Remove(SCHEMA), Git(&["rm", "-q", "--cached", SCHEMA])],
                &["clean: schema-init.sql declares no tables (partial checkout)"],
            ),
            (
                "git refuses to say whether a consumer is tracked",
                TABLES,
                &[LIVE],
                &[REFUSED],
                &["cannot run: cannot verify consumer manifest: git ls-files failed in <root> (exit 128): fatal: invalid gitfile format: <root>/.git"],
            ),
            (
                "git refuses to say whether the schema is tracked",
                TABLES,
                &[LIVE],
                &[Remove(SCHEMA), REFUSED],
                &["cannot run: cannot tell whether usr/share/mios/postgres/schema-init.sql is tracked: git ls-files failed in <root> (exit 128): fatal: invalid gitfile format: <root>/.git"],
            ),
            (
                "[schema] is not a table",
                TABLES,
                &[LIVE, &[Write(SSOT, "schema = 1\n")]],
                &[],
                &["cannot run: [schema] is not a table"],
            ),
            (
                "a register that is not a list",
                TABLES,
                &[LIVE, &[Write(SSOT, "[schema]\nunconsumed = 1\n")]],
                &[],
                &["cannot run: [schema].unconsumed is not an array"],
            ),
            (
                "a registered name that is not a string",
                TABLES,
                &[LIVE, &[Write(SSOT, "[schema]\nunconsumed = [{ table = 1 }]\n")]],
                &[],
                &["cannot run: [schema].unconsumed has a table name that is not a string"],
            ),
        ];
        verify(CHECKS, rows);
    }
}
