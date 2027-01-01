// AI-hint: Documentation ratchets: comment, header, reference and component counts held under the [docs] ceilings, and no retired port number left in documentation or code.
// AI-related: tools/native/mios-resolver/src/comments.rs, usr/share/mios/mios.toml, usr/share/mios/reference/manual-corpus.tsv, automation/98-drift-checks.sh
use super::support::{self, Check, WALK_SKIP_DIRS};
use mios_resolver::comments::{self, Policy, RefIndex};
use regex::{Captures, Regex};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use toml::Value;

pub const CHECKS: &[super::Named] = &[
    ("docs-ratchet", |ctx| {
        outcome(docs_ratchet(&ctx.root), "every count is within its ceiling")
    }),
    ("doc-port-scheme", |ctx| {
        outcome(doc_port_scheme(&ctx.root), "no retired port in use")
    }),
];
pub const TOOLS: &[super::Tool] = &[];

fn outcome(run: Result<Vec<String>, String>, summary: &str) -> Check {
    match run {
        Ok(findings) => Check::of(findings, summary),
        Err(why) => Check::cannot_run(why),
    }
}

const LEDGER: &str = "usr/share/mios/reference/manual-corpus.tsv";
const CEILINGS: [&str; 4] = [
    "max_unmigrated_narrative",
    "max_overlong_hints",
    "max_stale_refs",
    "max_undocumented_components",
];

fn docs_ratchet(root: &Path) -> Result<Vec<String>, String> {
    let ssot = support::ssot(root)?;
    let policy = Policy::from_toml(&ssot).map_err(|e| e.to_string())?;
    let mut ceilings = [0; 4];
    let mut absent = Vec::new();
    for (ceiling, key) in ceilings.iter_mut().zip(CEILINGS) {
        match support::at(&ssot, &format!("docs.{key}")) {
            Some(v) => {
                *ceiling = v
                    .as_integer()
                    .ok_or_else(|| format!("[docs].{key} must be an integer"))?;
            }
            None => absent.push(format!(
                "[docs].{key} is absent -- no ceiling is configured"
            )),
        }
    }
    if !absent.is_empty() {
        return Ok(absent);
    }
    let headers = crate::doc_refs::headers(root);
    if let Some(why) = headers.could_not_run {
        return Err(format!(
            "stale references were not measured, so that ceiling proves nothing: doc-refs-headers could not run: {why}"
        ));
    }
    let refs = RefIndex::from_findings(headers.findings.iter().map(String::as_str));
    let ledger = ledger(root)?;
    let shown = root.to_string_lossy();
    let sources = comments::iter_source_files(&shown).map_err(|e| e.to_string())?;
    if sources.is_empty() {
        return Err("no tracked source file, so no comment block was classified".into());
    }

    let (mut narrative, mut hints, mut stale) = (0, 0, 0);
    for (rel, full) in sources {
        // Read here: `lex` takes a file it cannot read as one without comments.
        let source = std::fs::read(&full).map_err(|e| format!("{full}: {e}"))?;
        for mut block in comments::lex(&full, Some(&source)).0 {
            block.path.clone_from(&rel);
            let verdict = comments::classify(&block, &policy, Some(&refs));
            let counted = matches!(verdict.cls, "MIGRATE" | "MIGRATE_HEADER");
            if !counted && !verdict.stale {
                continue;
            }
            let row = ledger.get(&block.sha12);
            if row.is_some_and(|row| landed(root, &block.sha12, row, policy.landing_min_word_ratio))
            {
                continue;
            }
            narrative += i64::from(verdict.cls == "MIGRATE");
            hints += i64::from(verdict.cls == "MIGRATE_HEADER");
            stale += i64::from(verdict.stale);
        }
    }
    let undocumented = undocumented_components(root)?;

    // The negative tests read these counts on a failing run too, where a summary is not shown.
    let [c_narrative, c_hints, c_stale, c_undocumented] = ceilings;
    eprintln!(
        "[docs-ratchet] narrative={narrative}/{c_narrative} overlong-hints={hints}/{c_hints} \
         stale-refs={stale}/{c_stale} undoc-comp={undocumented}/{c_undocumented}"
    );
    let measured = [
        (
            narrative,
            "unmigrated narrative comment blocks",
            "harvest them into docs",
        ),
        (hints, "over-cap AI-hint headers", "shorten them"),
        (stale, "stale references", "fix or remove stale references"),
        (
            undocumented,
            "undocumented components",
            "add AI-doc or AI-hint headers",
        ),
    ];
    let measured = measured.into_iter().zip(ceilings).zip(CEILINGS);
    Ok(measured
        .filter(|(((count, ..), ceiling), _)| count > ceiling)
        .map(|(((count, what, fix), ceiling), key)| {
            format!("{what} {count} > ceiling {ceiling} -- {fix}, do NOT raise [docs].{key}")
        })
        .collect())
}

/// Where a harvested comment block went, from its row of the ledger.
struct Landing {
    words: String,
    doc: String,
    landed_words: String,
}

/// The ledger's rows by comment hash; a tree without a ledger has none.
fn ledger(root: &Path) -> Result<HashMap<String, Landing>, String> {
    let path = root.join(LEDGER);
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let text = support::text(&path)?;
    let rows = text.lines().filter(|l| !l.starts_with('#'));
    let rows = rows.filter_map(|line| {
        let fields: Vec<_> = line.split('\t').collect();
        (fields.len() == 14).then(|| {
            let field = |i: usize| fields[i].to_owned();
            let row = Landing {
                words: field(4),
                doc: field(10),
                landed_words: field(12),
            };
            (field(5), row)
        })
    });
    Ok(rows.collect())
}

/// Whether the document carries the block's marker and kept enough of its words.
fn landed(root: &Path, sha12: &str, row: &Landing, min_ratio: f64) -> bool {
    let count = |words: &str| match words {
        "" => Some(0),
        words => words.trim().parse::<i32>().ok(),
    };
    let (Some(want), Some(got)) = (count(&row.words), count(&row.landed_words)) else {
        return false;
    };
    !row.doc.is_empty()
        && f64::from(got) >= min_ratio * f64::from(want)
        && support::text_lossy(&root.join(&row.doc))
            .is_ok_and(|text| text.contains(&format!("mios-src:{sha12}")))
}

/// Verbs, build steps and tools that name neither their purpose nor their document.
fn undocumented_components(root: &Path) -> Result<i64, String> {
    let mut count = 0;
    for (dir, suffix) in [
        ("usr/libexec/mios", ""),
        ("automation", ".sh"),
        ("tools", ".py"),
    ] {
        let entries = match fs::read_dir(root.join(dir)) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("{dir}: {e}")),
        };
        for entry in entries {
            let entry = entry.map_err(|e| format!("{dir}: {e}"))?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let path = entry.path();
            if name.starts_with('.') || !name.ends_with(suffix) || !path.is_file() {
                continue;
            }
            let text = support::text_lossy(&path).map_err(|e| format!("{dir}/{name}: {e}"))?;
            count += i64::from(!text.contains("AI-doc:") && !text.contains("AI-hint:"));
        }
    }
    Ok(count)
}

const CODE_DIRS: [&str; 3] = [
    "usr/libexec/mios",
    "usr/lib/mios",
    "src/mios-rs/mios-runtime/src",
];
/// How shipped binaries start: ELF, PE, PNG, the font formats and ZIP.
const MAGIC: [&[u8]; 9] = [
    b"\x7fELF",
    b"MZ",
    b"\x89PNG\r\n\x1a\n",
    b"\x00\x01\x00\x00",
    b"OTTO",
    b"ttcf",
    b"wOFF",
    b"wOF2",
    ZIP,
];
const ZIP: &[u8] = b"PK\x03\x04";

fn doc_port_scheme(root: &Path) -> Result<Vec<String>, String> {
    let ssot = support::ssot(root)
        .map_err(|e| format!("check_doc_port_scheme: cannot read required SSOT: {e}"))?;
    let docs = ssot
        .get("docs")
        .and_then(Value::as_table)
        .ok_or("check_doc_port_scheme: [docs] is missing or malformed")?;
    let retired: Vec<i64> = docs
        .get("retired_ports")
        .and_then(Value::as_array)
        .and_then(|ports| ports.iter().map(Value::as_integer).collect())
        .filter(|ports: &Vec<i64>| {
            !ports.is_empty() && ports.iter().all(|p| (1..=65535).contains(p))
        })
        .ok_or("check_doc_port_scheme: [docs].retired_ports must be a nonempty port list")?;
    let paths = |key: &str| {
        let list = docs.get(key).and_then(Value::as_array)?;
        let paths = list.iter().map(|p| p.as_str().map(str::to_owned));
        paths
            .map(|p| p.filter(|p| !p.trim().is_empty()))
            .collect::<Option<Vec<_>>>()
    };
    let malformed = |key: &str| {
        format!("check_doc_port_scheme: [docs].{key} must name readable files in a path list")
    };
    let port_clean = paths("port_clean")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| malformed("port_clean"))?;
    let exempt: BTreeSet<String> = if docs.contains_key("retired_code_exemptions") {
        let exempt = paths("retired_code_exemptions");
        let exempt = exempt.ok_or_else(|| malformed("retired_code_exemptions"))?;
        exempt.into_iter().collect()
    } else {
        BTreeSet::new()
    };

    let mut found = Vec::new();
    let successor = |port: &str| docs.get("retired_port_successors")?.get(port)?.as_str();
    for port in &retired {
        let key = successor(&port.to_string());
        if key.and_then(|k| ssot.get("ports")?.get(k)).is_none() {
            found.push(format!(
                "[docs].retired_port_successors has no live [ports] key for retired port {port}"
            ));
        }
    }
    let named = docs
        .get("retired_port_successors")
        .and_then(Value::as_table);
    for port in named.into_iter().flat_map(toml::Table::keys) {
        if !retired.iter().any(|p| p.to_string() == *port) {
            found.push(format!(
                "[docs].retired_port_successors names {port}, which [docs].retired_ports does not"
            ));
        }
    }
    let advice = |port: &str| {
        let key = successor(port).unwrap_or("?");
        format!("{port} is retired; use [ports].{key}")
    };
    let numbers: Vec<_> = retired.iter().map(i64::to_string).collect();
    let port_in = regex(&format!("(?:^|[^0-9])({})(?:[^0-9]|$)", numbers.join("|")))?;
    // Only the renderer's own comment is provenance: whatever follows it on the line still counts.
    let provenance =
        regex(r"<!-- mios-src:[0-9a-f]{12} from [^<>\r\n]+:[1-9][0-9]*-[1-9][0-9]* -->")?;
    let block_start = regex(r"^<!-- MIOS-GEN:ports:([a-z0-9_-]+) -->$")?;
    let uuid = regex(r"(?i)\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b")?;

    for doc in &port_clean {
        let path = root.join(doc);
        if !path.is_file() {
            found.push(format!("[docs].port_clean names a missing file: {doc}"));
            continue;
        }
        let text = text_input(&path, root, false).unwrap_or_else(|why| {
            found.push(why);
            String::new()
        });
        let mut category = None;
        for (number, raw) in lines(&text) {
            let line = provenance.replace_all(raw, "");
            let line = line.trim();
            if let Some(start) = block_start.captures(line) {
                category = Some(start[1].to_owned());
            } else if line.starts_with("<!-- /MIOS-GEN:ports:") {
                category = None;
            }
            let Some(hit) = port_in.captures(line) else {
                continue;
            };
            if !category.as_ref().is_some_and(|c| is_pinned(&ssot, c, line)) {
                found.push(format!(
                    "retired port literal in {doc}:{number} ({}): {}",
                    advice(&hit[1]),
                    raw.trim()
                ));
            }
        }
    }

    let ceiling = docs
        .get("max_retired_code_exemptions")
        .and_then(Value::as_integer);
    let count = exempt.len();
    match ceiling.and_then(|c| usize::try_from(c).ok()) {
        None => found.push("[docs].max_retired_code_exemptions is absent or not a nonnegative integer -- no ceiling is configured".into()),
        Some(max) if count > max => found.push(format!(
            "[docs].retired_code_exemptions count {count} EXCEEDS ceiling {max}"
        )),
        Some(max) if count < max => found.push(format!(
            "[docs].retired_code_exemptions count {count} is BELOW ceiling {max} -- lower max_retired_code_exemptions to lock in progress"
        )),
        Some(_) => {}
    }
    for file in exempt.iter().filter(|f| !root.join(f).is_file()) {
        found.push(format!(
            "[docs].retired_code_exemptions names a missing file: {file}"
        ));
    }

    // A file rendered from the SSOT may carry the table itself: `"key":number`, as [ports] has it now.
    let rendered = support::at(&ssot, "dotfiles.registry").and_then(Value::as_table);
    let rendered: BTreeSet<&str> = rendered
        .into_iter()
        .flat_map(toml::Table::values)
        .filter_map(|file| file.get("target")?.as_str())
        .collect();
    let pair = regex(r#""[a-z0-9_]+":[0-9]+"#)?;
    let mut live = BTreeSet::new();
    if let Some(ports) = ssot.get("ports") {
        numbers_below(ports, &mut live);
    }
    let other = |found: &Captures| match live.contains(&found[0]) {
        true => String::new(),
        false => found[0].to_owned(),
    };

    let mut used = BTreeSet::new();
    for dir in CODE_DIRS {
        let start = root.join(dir);
        let files = match support::present(root, &start) {
            Ok(true) => code_files(&start, true),
            Ok(false) => continue,
            Err(why) => vec![Err(why)],
        };
        for file in files {
            let text = file
                .map_err(|e| format!("check_doc_port_scheme: cannot scan {dir}: {e}"))
                .and_then(|path| Ok((support::under(&path, root), text_input(&path, root, true)?)));
            let (rel, text) = match text {
                Ok(read) => read,
                Err(why) => {
                    found.push(why);
                    continue;
                }
            };
            for (number, line) in lines(&text) {
                // A module's tests end its file; the ports there are test data.
                if rel.ends_with(".rs") && line.starts_with("#[cfg(test)]") {
                    break;
                }
                let mut scanned = uuid.replace_all(line, "").into_owned();
                if rendered.contains(&*rel) {
                    scanned = pair.replace_all(&scanned, other).into_owned();
                }
                let Some(hit) = port_in.captures(&scanned) else {
                    continue;
                };
                if exempt.contains(&rel) {
                    used.insert(rel);
                    break;
                }
                found.push(format!(
                    "retired port {} in code file {rel}:{number} ({}): {}",
                    &hit[1],
                    advice(&hit[1]),
                    line.trim()
                ));
            }
        }
    }
    for file in exempt.difference(&used) {
        found.push(format!(
            "[docs].retired_code_exemptions contains clean file {file} -- remove it to shrink the register"
        ));
    }
    Ok(found)
}

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

/// Every number in the table and the tables below it, as JSON writes it: `"key":number`.
fn numbers_below(table: &Value, out: &mut BTreeSet<String>) {
    for (key, value) in table.as_table().into_iter().flatten() {
        if let Some(number) = value.as_integer() {
            out.insert(format!("\"{key}\":{number}"));
        }
        numbers_below(value, out);
    }
}

/// Whether `row` is the generated table row of a port the category still pins to that number.
fn is_pinned(ssot: &Value, category: &str, row: &str) -> bool {
    let pinned = support::at(ssot, &format!("ports.categories.{category}.pinned"));
    let pinned = pinned.and_then(Value::as_table).into_iter().flatten();
    pinned
        .filter(|(key, port)| port.is_integer() && ssot["ports"].get(key.as_str()) == Some(*port))
        .any(|(key, port)| row == format!("| {category} | {key} (pinned) | {port} |"))
}

/// Every non-link file below `dir` in sorted top-down order, or why a directory could not be
/// listed. Nested repositories and tool directories are not entered.
fn code_files(dir: &Path, top: bool) -> Vec<Result<PathBuf, String>> {
    let entries = fs::read_dir(dir).and_then(Iterator::collect::<Result<Vec<_>, _>>);
    let mut entries = match entries {
        Ok(entries) => entries,
        Err(e) => return vec![Err(format!("{}: {e}", dir.display()))],
    };
    if !top && entries.iter().any(|e| e.file_name() == ".git") {
        return Vec::new();
    }
    entries.sort_by_key(fs::DirEntry::file_name);
    let (mut files, mut below) = (Vec::new(), Vec::new());
    for entry in entries {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_symlink() => {}
            Ok(kind) if kind.is_dir() => {
                if !WALK_SKIP_DIRS.contains(&&*entry.file_name().to_string_lossy()) {
                    below.extend(code_files(&path, false));
                }
            }
            Ok(_) => files.push(Ok(path)),
            Err(e) => files.push(Err(format!("{}: {e}", path.display()))),
        }
    }
    files.append(&mut below);
    files
}

/// A text file's content. With `binary_ok`, a shipped binary reads as empty: it is told by its
/// bytes, never by its name, so a renamed or damaged source file is still an error.
fn text_input(path: &Path, root: &Path, binary_ok: bool) -> Result<String, String> {
    let failed = |why: String| {
        let rel = support::under(path, root);
        format!("check_doc_port_scheme: cannot read text input {rel}: {why}")
    };
    let raw = fs::read(path).map_err(|e| failed(e.to_string()))?;
    if binary_ok {
        let head = &raw[..raw.len().min(8192)];
        let after_shebang = head
            .starts_with(b"#!")
            .then(|| head.iter().position(|b| *b == b'\n'))
            .flatten()
            .map_or(head, |end| &head[end + 1..]);
        if head.contains(&0)
            && (MAGIC.iter().any(|m| head.starts_with(m)) || after_shebang.starts_with(ZIP))
        {
            return Ok(String::new());
        }
    }
    let text = String::from_utf8(raw).map_err(|e| failed(e.to_string()))?;
    if text.contains('\0') {
        return Err(failed("NUL byte in a text input".into()));
    }
    Ok(text.replace("\r\n", "\n"))
}

/// Numbered lines, ended by everything Python's `str.splitlines` ends one at.
fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let ends = [
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    (1..).zip(text.split_terminator(ends))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc_refs::fixture::{every, row, Pairs};
    use crate::port::support::Ctx;

    const BASES: &[(&str, Pairs)] = &[
        (
            "docs-ratchet",
            &[
                (support::SSOT, "[docs]\nmax_unmigrated_narrative = 0\nmax_overlong_hints = 0\nmax_stale_refs = 0\nmax_undocumented_components = 0\n[ai_tag]\nhint_max_chars = 40\n"),
                ("automation/a.sh", "# AI-hint: Says one.\necho one\n"),
                ("README.md", "# Fixture\n"),
            ],
        ),
        (
            "doc-port-scheme",
            &[
                (support::SSOT, "[ports]\nlane = 11450\nweb = 8888\n[ports.categories.ai.pinned]\nlane = 11450\n[ports.categories.tools.pinned]\nweb = 8888\n\
                  [docs]\nretired_ports = [11450, 8888, 8640]\nretired_port_successors = { 11450 = \"lane\", 8888 = \"web\", 8640 = \"web\" }\n\
                  port_clean = [\"README.md\"]\nretired_code_exemptions = []\nmax_retired_code_exemptions = 0\n"),
                ("README.md", "Use the SSOT port keys.\n"),
            ],
        ),
    ];

    fn run(name: &str, root: &Path) -> crate::Report {
        let (_, check) = CHECKS.iter().find(|c| c.0 == name).unwrap();
        let ctx = Ctx {
            root: root.to_path_buf(),
            args: Vec::new(),
        };
        check(&ctx).report(name)
    }

    const NARRATIVE: &str = "echo one\necho two\n\n# one line of the story\n# two lines of the story\n# three lines of it\n# four lines of it\n# five lines of it\n# six lines of it\necho three\n";

    #[test]
    fn comment_counts() {
        let row = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "docs-ratchet", edit, files, want)
        };
        let clean = "clean: every count is within its ceiling";
        let narrative = "unmigrated narrative comment blocks 1 > ceiling 0 -- harvest them into docs, do NOT raise [docs].max_unmigrated_narrative";
        let undocumented = |n: i64| {
            format!("undocumented components {n} > ceiling 0 -- add AI-doc or AI-hint headers, do NOT raise [docs].max_undocumented_components")
        };
        let told = NARRATIVE.replace("echo one", "echo 'AI-hint:'");
        let sha = &comments::lex("b.sh", Some(told.as_bytes())).0[0].sha12;
        let kept =
            |words: &str| format!("#\nb.sh\t4\t9\t6\t27\t{sha}\tc\tr\t\t\tdoc.md\tx\t{words}\t0\n");
        let (whole, short, garbled) = (kept("27"), kept("20"), kept("many"));
        let marked = format!("<!-- mios-src:{sha} -->\n");
        let b = ("automation/b.sh", &*told);
        let mut rows = vec![
            row("documented and short", &[], &[], clean),
            row(
                "each count over its ceiling",
                &[],
                &[
                    ("automation/b.sh", NARRATIVE),
                    ("automation/c.sh", "# AI-hint: A purpose told at far greater length than allowed.\n# AI-related: tools/gone.py\necho\n"),
                ],
                &[
                    narrative,
                    "over-cap AI-hint headers 1 > ceiling 0 -- shorten them, do NOT raise [docs].max_overlong_hints",
                    "stale references 1 > ceiling 0 -- fix or remove stale references, do NOT raise [docs].max_stale_refs",
                    &undocumented(1),
                ]
                .join("\n"),
            ),
            row("counts at their ceilings", &[("narrative = 0", "narrative = 1")], &[b], clean),
            row(
                "a verb, a step and a tool",
                &[],
                &[("usr/libexec/mios/verb", "x\n"), ("usr/libexec/mios/.hidden", ""), ("usr/libexec/mios/sub/x", ""), ("automation/s.sh", "true\n"), ("automation/s.txt", ""), ("tools/t.py", "x = 1\n"), ("tools/t.txt", "")],
                &undocumented(3),
            ),
            row("a block its document kept", &[], &[b, (LEDGER, &whole), ("doc.md", &marked)], clean),
            row("a block its document shortened", &[], &[b, (LEDGER, &short), ("doc.md", &marked)], narrative),
            row("a ledger count that is no number", &[], &[b, (LEDGER, &garbled), ("doc.md", &marked)], narrative),
            row("a document without the marker", &[], &[b, (LEDGER, &whole), ("doc.md", "Something else.\n")], narrative),
            row("a document that is not there", &[], &[b, (LEDGER, &whole)], narrative),
            row("a ceiling that is no number", &[("refs = 0", "refs = \"0\"")], &[], "cannot run: [docs].max_stale_refs must be an integer"),
            row("a source gone from the worktree", &[], &[("automation/b.sh", "gone:")], "cannot run: stale references were not measured, so that ceiling proves nothing: doc-refs-headers could not run: automation/b.sh is unreadable: No such file or directory (os error 2)"),
            row("not a checkout", &[], &[(".git", "gone:")], "cannot run: stale references were not measured, so that ceiling proves nothing: doc-refs-headers could not run: git ls-files failed in ROOT (exit 128)..."),
            row("no SSOT", &[], &[(support::SSOT, "gone:")], "cannot run: ROOT/usr/share/mios/mios.toml: No such file..."),
        ];
        let absent = |key: &str| format!("[docs].{key} is absent -- no ceiling is configured");
        rows.extend(CEILINGS.map(|key| {
            let line = format!("{key} = 0\n");
            row(&format!("without {key}"), &[(&line, "")], &[], &absent(key))
        }));
        let none = CEILINGS.map(absent).join("\n");
        rows.push(row(
            "without any ceiling",
            &[],
            &[(support::SSOT, "[docs]\n")],
            &none,
        ));
        every(BASES, &rows, run);
    }

    const RENDERED: (&str, &str) = (
        "[docs]\n",
        "[dotfiles.registry.page]\ntarget = \"usr/lib/mios/page.js\"\n[docs]\n",
    );

    #[test]
    fn retired_ports() {
        let row = |name: &str, edit: Pairs, files: Pairs, want: &str| {
            row(name, "doc-port-scheme", edit, files, want)
        };
        let clean = "clean: no retired port in use";
        let doc = |line: usize, port: i64, text: &str| {
            let key = if port == 11450 { "lane" } else { "web" };
            format!("retired port literal in README.md:{line} ({port} is retired; use [ports].{key}): {text}\n")
        };
        let code = |file: &str, line: usize, port: i64, text: &str| {
            let key = if port == 11450 { "lane" } else { "web" };
            format!("retired port {port} in code file {file}:{line} ({port} is retired; use [ports].{key}): {text}\n")
        };
        let ports_must =
            "cannot run: check_doc_port_scheme: [docs].retired_ports must be a nonempty port list";
        let clean_must = "cannot run: check_doc_port_scheme: [docs].port_clean must name readable files in a path list";
        let exempt_must = "cannot run: check_doc_port_scheme: [docs].retired_code_exemptions must name readable files in a path list";
        let unread = |file: &str, why: &str| {
            format!("check_doc_port_scheme: cannot read text input {file}: {why}")
        };
        let live = "http://localhost:11450/v1\nLEGACY_PORT = 8640\n";
        let shipped = |head: &str| format!("raw:{head}\0\u{ff}\n11450\n8888\n");
        let binaries = [
            "\u{7f}ELF",
            "MZ",
            "\u{89}PNG\r\n\u{1a}\n",
            "\0\u{1}\0\0",
            "OTTO",
            "ttcf",
            "wOFF",
            "wOF2",
            "PK\u{3}\u{4}",
            "#!/usr/bin/env python3\nPK\u{3}\u{4}",
        ]
        .map(shipped);
        let names: Vec<_> = (0..binaries.len())
            .map(|i| format!("usr/lib/mios/artifacts/{i}"))
            .collect();
        let binaries: Vec<_> = names
            .iter()
            .zip(&binaries)
            .map(|(n, b)| (&**n, &**b))
            .collect();
        let used = [
            ("exemptions = []", "exemptions = [\"usr/lib/mios/old\"]"),
            ("exemptions = 0", "exemptions = 1"),
        ];
        let old = ("usr/lib/mios/old", "PORT = 8640\n");
        let row_ai = "| ai | lane (pinned) | 11450 |";
        let trimmed = |lines: &[String]| lines.concat().trim_end().to_owned();
        every(
            BASES,
            &[
                row("port keys in code", &[], &[("usr/libexec/mios/serve", "#!/bin/sh\nexec service \"$MIOS_PORT_LLM_LIGHT\"\n")], clean),
                row("shipped binaries, told by their bytes", &[], &binaries, clean),
                row("a longer number, a tool directory, a nested repository and a link", &[], &[("usr/lib/mios/port", "186400\n"), ("usr/lib/mios/target/x", "8640\n"), ("usr/lib/mios/nested/x", "8640\n"), ("usr/lib/mios/nested/.git", "then:"), ("usr/libexec/mios/alias", "link:/nonexistent/8640")], clean),
                row("where a harvested passage came from", &[], &[("README.md", "<!-- mios-src:f9c9aeeb4bbd from usr/share/mios/mios.toml:8432-8432 -->\n<!-- mios-src:f9c9aeeb4bbd from a.toml:8640-8672 -->\n<!-- mios-src:f9c9aeeb4bbd from a.toml:11450-11450 -->\n")], clean),
                row(
                    "a port beside or in a comment that is no provenance",
                    &[],
                    &[("README.md", "<!-- mios-src:f9c9aeeb4bbd from a.py:8640-8641 --> http://localhost:11450/v1\n<!-- mios-src:not-a-hash from a.py:8640-8641 -->\n<!-- unrelated comment: 11450 -->\n")],
                    &trimmed(&[
                        doc(1, 11450, "<!-- mios-src:f9c9aeeb4bbd from a.py:8640-8641 --> http://localhost:11450/v1"),
                        doc(2, 8640, "<!-- mios-src:not-a-hash from a.py:8640-8641 -->"),
                        doc(3, 11450, "<!-- unrelated comment: 11450 -->"),
                    ]),
                ),
                row("pinned rows in their own blocks", &[], &[("README.md", "<!-- MIOS-GEN:ports:ai -->\n| ai | lane (pinned) | 11450 |\n<!-- /MIOS-GEN:ports:ai -->\n<!-- MIOS-GEN:ports:tools -->\n| tools | web (pinned) | 8888 |\n<!-- /MIOS-GEN:ports:tools -->\n")], clean),
                row(
                    "pinned numbers anywhere else",
                    &[],
                    &[("README.md", &format!("{row_ai}\n<!-- MIOS-GEN:ports:tools -->\n{row_ai}\n<!-- MIOS-GEN:ports:ai -->\n| ai | lane (pinned) | 8888 |\n| ai | lane | 11450 |\nhttp://localhost:11450/v1\n<!-- /MIOS-GEN:ports:ai -->\n{row_ai}\n"))],
                    &trimmed(&[
                        doc(1, 11450, row_ai),
                        doc(3, 11450, row_ai),
                        doc(5, 8888, "| ai | lane (pinned) | 8888 |"),
                        doc(6, 11450, "| ai | lane | 11450 |"),
                        doc(7, 11450, "http://localhost:11450/v1"),
                        doc(9, 11450, row_ai),
                    ]),
                ),
                row("a pin the port has left", &[("[ports]\nlane = 11450", "[ports]\nlane = 8500")], &[("README.md", &format!("<!-- MIOS-GEN:ports:ai -->\n{row_ai}\n"))], &trimmed(&[doc(2, 11450, row_ai)])),
                row(
                    "live ports in a document and in code, whatever its name",
                    &[],
                    &[("README.md", live), ("usr/libexec/mios/serve", live), ("usr/lib/mios/bare", live), ("usr/lib/mios/renamed.so", "ok\u{c}  PORT = 8640\r\n")],
                    &trimmed(&[
                        doc(1, 11450, "http://localhost:11450/v1"),
                        doc(2, 8640, "LEGACY_PORT = 8640"),
                        code("usr/libexec/mios/serve", 1, 11450, "http://localhost:11450/v1"),
                        code("usr/libexec/mios/serve", 2, 8640, "LEGACY_PORT = 8640"),
                        code("usr/lib/mios/bare", 1, 11450, "http://localhost:11450/v1"),
                        code("usr/lib/mios/bare", 2, 8640, "LEGACY_PORT = 8640"),
                        code("usr/lib/mios/renamed.so", 2, 8640, "PORT = 8640"),
                    ]),
                ),
                row(
                    "a live port in a Rust tool, but not in the tests that end it",
                    &[],
                    &[("src/mios-rs/mios-runtime/src/port/a.rs", "const PORT: u16 = 8640;\n#[cfg(test)]\nmod tests {\n    // 11450\n}\n"), ("usr/lib/mios/a.py", "#[cfg(test)]\nPORT = 8640\n")],
                    &trimmed(&[
                        code("usr/lib/mios/a.py", 2, 8640, "PORT = 8640"),
                        code("src/mios-rs/mios-runtime/src/port/a.rs", 1, 8640, "const PORT: u16 = 8640;"),
                    ]),
                ),
                row("the port table in a file rendered from the SSOT", &[RENDERED], &[("usr/lib/mios/page.js", "const p = {\"lane\":11450,\"categories\":{\"tools\":{\"pinned\":{\"web\":8888}}}}[key];\n")], clean),
                row(
                    "a rendered file with another port than the table, or one of its own",
                    &[RENDERED],
                    &[("usr/lib/mios/page.js", "x = {\"lane\":8640,\"web\":8888}\ny = {\"lane\":11450}[8888]\n")],
                    &trimmed(&[
                        code("usr/lib/mios/page.js", 1, 8640, "x = {\"lane\":8640,\"web\":8888}"),
                        code("usr/lib/mios/page.js", 2, 8888, "y = {\"lane\":11450}[8888]"),
                    ]),
                ),
                row("the port table in a file nobody renders", &[], &[("usr/lib/mios/page.js", "{\"lane\":11450}\n")], &trimmed(&[code("usr/lib/mios/page.js", 1, 11450, "{\"lane\":11450}")])),
                row(
                    "digits of a UUID, and a port beside one",
                    &[],
                    &[("usr/lib/mios/id", "ID=1b2c8888-8640-4a11-8888-0123456789ab\nID=1b2c8888-8640-4a11-8888-0123456789ab:8640\n")],
                    &trimmed(&[code("usr/lib/mios/id", 2, 8640, "ID=1b2c8888-8640-4a11-8888-0123456789ab:8640")]),
                ),
                row("a document that is a binary", &[], &[("README.md", "raw:\u{7f}ELF\0\n11450")], &unread("README.md", "NUL byte in a text input")),
                row("a document that is not UTF-8", &[], &[("README.md", "raw:clean\n\u{ff}")], &unread("README.md", "invalid utf-8...")),
                row(
                    "code that cannot be read as text",
                    &[],
                    &[("usr/libexec/mios/a", "PORT=8640\0"), ("usr/libexec/mios/b", "raw:PORT=\u{ff}8640"), ("usr/libexec/mios/c", "socket:")],
                    &[
                        unread("usr/libexec/mios/a", "NUL byte in a text input"),
                        unread("usr/libexec/mios/b", "invalid utf-8 sequence of 1 bytes from index 5"),
                        unread("usr/libexec/mios/c", "No such device or address (os error 6)"),
                    ]
                    .join("\n"),
                ),
                row("a tracked code directory that is gone", &[], &[("usr/lib/mios/x", "gone:")], "check_doc_port_scheme: cannot scan usr/lib/mios: usr/lib/mios is tracked but missing from the worktree..."),
                row("no retired port", &[("[11450, 8888, 8640]", "[]")], &[], ports_must),
                row("a retired port in quotes", &[("[11450, 8888, 8640]", "[\"11450\"]")], &[], ports_must),
                row("a retired port that is true", &[("[11450, 8888, 8640]", "[true]")], &[], ports_must),
                row("a retired port out of range", &[("[11450, 8888, 8640]", "[65536]")], &[], ports_must),
                row("no clean document", &[("[\"README.md\"]", "[]")], &[], clean_must),
                row("clean documents that are no list", &[("[\"README.md\"]", "\"README.md\"")], &[], clean_must),
                row("a clean document without a name", &[("[\"README.md\"]", "[\"\"]")], &[], clean_must),
                row("exemptions that are no list", &[("exemptions = []", "exemptions = \"x\"")], &[], exempt_must),
                row("a clean document that is not there", &[("\"README.md\"", "\"missing.md\"")], &[], "[docs].port_clean names a missing file: missing.md"),
                row("a clean document that is a dead link", &[("\"README.md\"", "\"usr/libexec/mios/alias\"")], &[("usr/libexec/mios/alias", "link:/no-such-file")], "[docs].port_clean names a missing file: usr/libexec/mios/alias"),
                row("an SSOT that does not parse", &[], &[(support::SSOT, "not = [valid")], "cannot run: check_doc_port_scheme: cannot read required SSOT: ROOT/usr/share/mios/mios.toml..."),
                row("no SSOT", &[], &[(support::SSOT, "gone:")], "cannot run: check_doc_port_scheme: cannot read required SSOT: ROOT/usr/share/mios/mios.toml: No such file..."),
                row("no [docs]", &[], &[(support::SSOT, "")], "cannot run: check_doc_port_scheme: [docs] is missing or malformed"),
                row("a retired port without a successor", &[("8888 = \"web\", 8640 = \"web\"", "8888 = \"web\"")], &[], "[docs].retired_port_successors has no live [ports] key for retired port 8640"),
                row("a successor that is no port", &[("8888 = \"web\"", "8888 = \"no_such_key\"")], &[], "[docs].retired_port_successors has no live [ports] key for retired port 8888"),
                row("a successor of a port not retired", &[("{ ", "{ 9 = \"web\", ")], &[], "[docs].retired_port_successors names 9, which [docs].retired_ports does not"),
                row("an exemption in use", &used, &[old], clean),
                row("an exemption no longer needed", &used, &[("usr/lib/mios/old", "PORT_KEY = 'web'\n")], "[docs].retired_code_exemptions contains clean file usr/lib/mios/old -- remove it to shrink the register"),
                row("an exemption for no file", &used, &[], "[docs].retired_code_exemptions names a missing file: usr/lib/mios/old\n[docs].retired_code_exemptions contains clean file usr/lib/mios/old -- remove it to shrink the register"),
                row("more exemptions than allowed", &used[..1], &[old], "[docs].retired_code_exemptions count 1 EXCEEDS ceiling 0"),
                row("fewer exemptions than allowed", &used[1..], &[], "[docs].retired_code_exemptions count 0 is BELOW ceiling 1 -- lower max_retired_code_exemptions to lock in progress"),
                row("exemptions without a ceiling", &[("max_retired_code_exemptions = 0\n", "")], &[], "[docs].max_retired_code_exemptions is absent or not a nonnegative integer -- no ceiling is configured"),
                row("a negative ceiling", &[("max_retired_code_exemptions = 0", "max_retired_code_exemptions = -1")], &[], "[docs].max_retired_code_exemptions is absent or not a nonnegative integer -- no ceiling is configured"),
            ],
            run,
        );
    }
}
