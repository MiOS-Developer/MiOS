// AI-hint: Documentation ratchets: comment, header, reference and component counts held under the [docs] ceilings, and no retired port number left in documentation or code.
// AI-related: src/mios-rs/mios-gate/src/port/comments.rs, usr/share/mios/mios.toml, usr/share/mios/reference/manual-corpus.tsv, automation/98-drift-checks.sh
use super::support::{self, Check, WALK_SKIP_DIRS};
use mios_resolver::comments::{self, Policy, RefIndex};
use regex::Regex;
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

const CODE_DIRS: [&str; 2] = ["usr/libexec/mios", "usr/lib/mios"];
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
                let Some(hit) = port_in.captures(line) else {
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
    use crate::port::support::Ctx;
    use std::process::Command;

    fn write(root: &Path, rel: &str, body: impl AsRef<[u8]>) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn check(name: &str, root: &Path) -> Check {
        let (_, run) = CHECKS.iter().find(|c| c.0 == name).unwrap();
        run(&Ctx {
            root: root.to_path_buf(),
            args: Vec::new(),
        })
    }

    fn findings(name: &str, root: &Path) -> Vec<String> {
        let check = check(name, root);
        assert_eq!(check.cannot_run, None);
        check.findings
    }

    const NARRATIVE: &str = "echo one\necho two\n\n# one line of the story\n# two lines of the story\n# three lines of it\n# four lines of it\n# five lines of it\n# six lines of it\necho three\n";

    fn ratchet_tree(ceilings: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), support::SSOT, format!("[docs]\n{ceilings}"));
        write(
            tmp.path(),
            "automation/a.sh",
            "# AI-hint: Says one.\necho one\n",
        );
        tmp
    }

    fn track(root: &Path) {
        for args in [&["init", "-q"][..], &["add", "-A"]] {
            let git = Command::new("git").arg("-C").arg(root).args(args).status();
            assert!(git.unwrap().success());
        }
    }

    const ZERO: &str = "max_unmigrated_narrative = 0\nmax_overlong_hints = 0\nmax_stale_refs = 0\nmax_undocumented_components = 0\n";

    #[test]
    fn each_count_over_its_ceiling_is_a_finding() {
        let tmp = ratchet_tree(&format!("{ZERO}[ai_tag]\nhint_max_chars = 40\n"));
        track(tmp.path());
        assert_eq!(findings("docs-ratchet", tmp.path()), [""; 0]);

        write(tmp.path(), "automation/b.sh", NARRATIVE);
        let header = "# AI-hint: A purpose told at far greater length than allowed.\n# AI-related: tools/gone.py\necho\n";
        write(tmp.path(), "automation/c.sh", header);
        track(tmp.path());
        assert_eq!(
            findings("docs-ratchet", tmp.path()),
            [
                "unmigrated narrative comment blocks 1 > ceiling 0 -- harvest them into docs, do NOT raise [docs].max_unmigrated_narrative",
                "over-cap AI-hint headers 1 > ceiling 0 -- shorten them, do NOT raise [docs].max_overlong_hints",
                "stale references 1 > ceiling 0 -- fix or remove stale references, do NOT raise [docs].max_stale_refs",
                "undocumented components 1 > ceiling 0 -- add AI-doc or AI-hint headers, do NOT raise [docs].max_undocumented_components",
            ]
        );
    }

    #[test]
    fn a_block_kept_by_its_document_is_not_counted() {
        let tmp = ratchet_tree(&ZERO.replace("components = 0", "components = 1"));
        let root = tmp.path();
        write(root, "automation/b.sh", NARRATIVE);
        track(root);
        let blocks = comments::lex(&root.join("automation/b.sh").to_string_lossy(), None).0;
        let sha = &blocks[0].sha12;
        let ledger =
            |kept: u32| format!("#\nb.sh\t4\t9\t6\t27\t{sha}\tc\tr\t\t\tdoc.md\tx\t{kept}\t0\n");
        write(root, LEDGER, ledger(27));
        write(root, "doc.md", format!("<!-- mios-src:{sha} -->\n"));
        assert_eq!(findings("docs-ratchet", root), [""; 0]);
        write(root, LEDGER, ledger(20));
        assert_eq!(findings("docs-ratchet", root).len(), 1);
        write(root, LEDGER, ledger(27));
        write(root, "doc.md", "Something else.\n");
        assert_eq!(findings("docs-ratchet", root).len(), 1);
    }

    #[test]
    fn a_ratchet_without_ceiling_or_index_is_not_clean() {
        let tmp = ratchet_tree(&ZERO.replace("max_stale_refs = 0\n", ""));
        assert_eq!(
            findings("docs-ratchet", tmp.path()),
            ["[docs].max_stale_refs is absent -- no ceiling is configured"]
        );
        let tmp = ratchet_tree(ZERO);
        assert!(check("docs-ratchet", tmp.path()).cannot_run.is_some());
    }

    fn port_tree(exempt: &str, max: u32) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let ssot = format!(
            "[ports]\nlane = 11450\nweb = 8888\n[ports.categories.ai.pinned]\nlane = 11450\nweb = 8000\n\
             [docs]\nretired_ports = [11450, 8640]\nretired_port_successors = {{ 11450 = \"lane\", 8640 = \"web\" }}\n\
             port_clean = [\"README.md\"]\nretired_code_exemptions = [{exempt}]\nmax_retired_code_exemptions = {max}\n"
        );
        write(tmp.path(), support::SSOT, ssot);
        tmp
    }

    #[test]
    fn provenance_pinned_rows_and_binaries_hold_no_retired_port() {
        let tmp = port_tree("\"usr/lib/mios/old\"", 1);
        let root = tmp.path();
        write(
            root,
            "README.md",
            "<!-- mios-src:f9c9aeeb4bbd from a.toml:8640-8672 -->\n<!-- MIOS-GEN:ports:ai -->\n| ai | lane (pinned) | 11450 |\n",
        );
        write(root, "usr/lib/mios/old", "8640\n");
        write(root, "usr/lib/mios/port", "186400\n");
        write(root, "usr/lib/mios/target/x", "8640\n");
        write(root, "usr/lib/mios/elf", b"\x7fELF\x00\xff\n8640\n");
        write(
            root,
            "usr/lib/mios/zip",
            b"#!/usr/bin/env python3\nPK\x03\x04\x00\n8640\n",
        );
        assert_eq!(findings("doc-port-scheme", root), [""; 0]);
    }

    #[test]
    fn a_retired_port_is_named_with_its_line_and_successor() {
        let tmp = port_tree("\"usr/lib/mios/clean\", \"gone\"", 1);
        let root = tmp.path();
        write(
            root,
            "README.md",
            "<!-- mios-src:f9c9aeeb4bbd from a.py:1-2 --> :8640\n<!-- MIOS-GEN:ports:ai -->\n<!-- /MIOS-GEN:ports:ai -->\n| ai | lane (pinned) | 11450 |\n",
        );
        write(root, "usr/libexec/mios/serve", "ok\x0c  PORT = 8640\r\n");
        write(root, "usr/lib/mios/clean", "");
        write(root, "usr/lib/mios/nul.so", "8640\0");
        assert_eq!(
            findings("doc-port-scheme", root),
            [
                "retired port literal in README.md:1 (8640 is retired; use [ports].web): <!-- mios-src:f9c9aeeb4bbd from a.py:1-2 --> :8640",
                "retired port literal in README.md:4 (11450 is retired; use [ports].lane): | ai | lane (pinned) | 11450 |",
                "[docs].retired_code_exemptions count 2 EXCEEDS ceiling 1",
                "[docs].retired_code_exemptions names a missing file: gone",
                "retired port 8640 in code file usr/libexec/mios/serve:2 (8640 is retired; use [ports].web): PORT = 8640",
                "check_doc_port_scheme: cannot read text input usr/lib/mios/nul.so: NUL byte in a text input",
                "[docs].retired_code_exemptions contains clean file gone -- remove it to shrink the register",
                "[docs].retired_code_exemptions contains clean file usr/lib/mios/clean -- remove it to shrink the register",
            ]
        );
    }
}
