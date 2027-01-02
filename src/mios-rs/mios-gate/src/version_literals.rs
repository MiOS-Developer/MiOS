// AI-hint: Asserts no hardcoded version literal in automation/, usr/libexec/ or tools/ diverges from the mios.toml [meta].mios_version SSOT; Rust twin of the retired python scanner, consolidated beside doc_refs so one implementation decides one verdict.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, src/mios-rs/mios-gate/src/doc_refs.rs

use crate::Report;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

const CHECK: &str = "version-literals-ssot";
const SSOT: &str = "usr/share/mios/mios.toml";
/// The trees this check governs. Hand-written glue and tooling only; the PASS
/// line states this scope rather than claiming the whole tree.
const SCAN_PREFIX: [&str; 3] = ["automation", "usr/libexec/", "tools"];
/// Binaries, build leftovers and machine projections carry version strings that
/// are not authored here.
const SKIP_EXT: [&str; 13] = [
    ".pyc",
    ".png",
    ".jpg",
    ".generated",
    ".json",
    ".log",
    ".ready",
    ".lock",
    ".d",
    ".o",
    ".rlib",
    ".rmeta",
    ".a",
];
/// Golden fixtures are recorded output, not authored literals.
const SKIP_SEGMENT: &str = "/tests/golden/";
/// Third-party versions the repository pins on purpose. Carried over verbatim
/// from the python scanner so this port changes no verdict; note in passing that
/// exempting a VALUE exempts it in every file, which is a wider allowlist than
/// any single pin needs (see the ledger entry that ports this check).
const EXEMPT_VALUE: [&str; 11] = [
    "0.0.0", "0.0.1", "0.8.3", "0.2.4", "0.5.0", "0.6.0", "0.6.15", "0.80.0", "0.9.6", "0.0.76",
    "0.1.0",
];
/// Lines whose version is documented as an upstream fallback, not ours. A CMake
/// `CMAKE_SYSTEM_VERSION` names the Windows SDK platform a vendored build
/// targets (tools/patches/tmux-windows.patch), never this project's release.
const EXEMPT_LINE: [&str; 3] = [
    "INTEL_SG_FALLBACK_TAG",
    "Upstream v0.15.0",
    "set(CMAKE_SYSTEM_VERSION ",
];

fn cannot_run(why: &str) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.to_string()),
        summary: why.to_string(),
        findings: Vec::new(),
    }
}

/// Comments, strings and characters of Rust source, which may hold any brace.
const RUST_TEXT: &str = r###"(?s)//[^\n]*|/\*.*?\*/|\br##".*?"##|\br#".*?"#|\br"[^"]*"|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])'"###;

/// 1-based line numbers inside Rust `#[cfg(test)]` items; `.rs` only, else empty.
///
/// A version literal in a Rust test module is test DATA -- an upstream tag handed
/// to the code under test -- not this project's shipped identity. The tag-sorting
/// fixtures in mios-bake-plan need several DIFFERENT versions by construction, so
/// requiring each to equal the canonical version would make the test assert
/// nothing. Only NON-canonical literals are ever reported, so a test hardcoding
/// the real version was never flagged and no coverage is lost.
fn cfg_test_lines(rel: &str, body: &str, text: &Regex) -> HashSet<usize> {
    let mut out: HashSet<usize> = HashSet::new();
    if !rel.ends_with(".rs") {
        return out;
    }
    // Only the braces of the code itself count; every line keeps its number.
    let code = text.replace_all(body, |found: &regex::Captures| {
        "\n".repeat(found[0].matches('\n').count())
    });
    let lines: Vec<&str> = code.split('\n').collect();
    let n = lines.len();
    let mut i = 0usize;
    while i < n {
        if !lines[i].trim_start().starts_with("#[cfg(test)]") {
            i += 1;
            continue;
        }
        let mut depth: i64 = 0;
        let mut opened = false;
        let mut j = i;
        while j < n {
            depth += lines[j].matches('{').count() as i64 - lines[j].matches('}').count() as i64;
            opened = opened || lines[j].contains('{');
            // `mod x;` and `use x;` have no braces of their own.
            if (opened && depth <= 0) || (!opened && lines[j].trim_end().ends_with(';')) {
                break;
            }
            j += 1;
        }
        let end = j.min(n.saturating_sub(1));
        for l in (i + 1)..=(end + 1) {
            out.insert(l);
        }
        i = end + 1;
    }
    out
}

/// Whether a whole file is test data: `test_*.py`, or a Rust module that its parent declares under `#[cfg(test)]`.
fn is_test_file(root: &Path, rel: &str) -> bool {
    let (dir, name) = rel.rsplit_once('/').unwrap_or(("", rel));
    if name.starts_with("test_") && name.ends_with(".py") {
        return true;
    }
    let Some(module) = name.strip_suffix(".rs") else {
        return false;
    };
    let declares = |parent: String| {
        let parent = std::fs::read_to_string(root.join(parent)).unwrap_or_default();
        parent.split("#[cfg(test)]").skip(1).any(|after| {
            let item = after.trim_start().split(';').next().unwrap_or_default();
            matches!(item.split_once("mod "), Some(("" | "pub " | "pub(crate) " | "pub(super) ", found)) if found == module)
        })
    };
    ["/mod.rs", "/lib.rs", "/main.rs", ".rs"]
        .iter()
        .any(|parent| declares(format!("{dir}{parent}")))
}

/// The lines of a Rust file that are neither a comment nor of a test.
pub(crate) fn rust_code(root: &Path, rel: &str, body: &str) -> Result<String, String> {
    if is_test_file(root, rel) {
        return Ok(String::new());
    }
    let tests = cfg_test_lines(
        rel,
        body,
        &Regex::new(RUST_TEXT).map_err(|e| e.to_string())?,
    );
    let lines = body
        .lines()
        .enumerate()
        .filter(|(at, line)| !tests.contains(&(at + 1)) && !line.trim_start().starts_with("//"));
    Ok(lines.map(|(_, line)| line.to_owned() + "\n").collect())
}

/// 1-based line numbers of the dependency tables of a Cargo.toml: those versions are of other projects.
fn dependency_lines(rel: &str, lines: &[&str]) -> HashSet<usize> {
    let mut inside = false;
    let mut out = HashSet::new();
    if rel.rsplit('/').next() != Some("Cargo.toml") {
        return out;
    }
    for (index, line) in lines.iter().enumerate() {
        if let Some(header) = line.trim_start().strip_prefix('[') {
            let header = header.split(']').next().unwrap_or_default();
            inside = header.split('.').any(|part| part.ends_with("dependencies"));
        }
        if inside {
            out.insert(index + 1);
        }
    }
    out
}

/// The canonical version: the one the shell gate hands over, else the SSOT's.
fn canonical(root: &Path, given: Option<&str>) -> String {
    if let Some(v) = given.map(str::trim).filter(|v| !v.is_empty()) {
        return v.to_string();
    }
    let body = std::fs::read_to_string(root.join(SSOT)).unwrap_or_default();
    let parsed: toml::Value = body.parse().unwrap_or(toml::Value::Boolean(false));
    for (table, key) in [("meta", "mios_version"), ("system", "version")] {
        if let Some(v) = parsed
            .get(table)
            .and_then(|t| t.get(key))
            .and_then(|v| v.as_str())
        {
            if !v.trim().is_empty() {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

/// The tracked corpus. `None` means git did not answer, which is never "clean":
/// a scanner that reports zero findings over a corpus git never gave it is the
/// defect class this gate exists to catch.
fn corpus(root: &Path, git: &str) -> Option<Vec<String>> {
    // -z: without it git quotes a non-ASCII path, which then matches no prefix.
    let out = Command::new(git)
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Some(
        text.split_terminator('\0')
            .filter(|f| SCAN_PREFIX.iter().any(|p| f.starts_with(p)))
            .filter(|f| !SKIP_EXT.iter().any(|e| f.ends_with(e)))
            .filter(|f| !f.contains(SKIP_SEGMENT))
            .map(|f| f.to_string())
            .collect(),
    )
}

/// Exact generated assignments of SSOT values that carry a version literal.
/// Such a value belongs to the named SSOT key -- an upstream pin
/// ([build.native.windows].driver_version) or an upstream release cited in
/// prose ([windows.xbox.research.sources].vive) -- not to the MiOS release
/// identity, and the SSOT itself is outside this check's scan. Only these two
/// generated files may use the assignments, and only byte-exact: a hand-changed
/// value, or the same text in authored glue, continues through the ordinary
/// literal check.
fn upstream_projection_lines(
    merged: &toml::Value,
    pattern: &Regex,
) -> Result<HashSet<String>, String> {
    let names = mios_resolver::names::registry(merged)?;
    let version = pattern;
    let mut lines = HashSet::new();
    for entry in names.entries {
        if !entry.emitted || entry.key == "meta.mios_version" {
            continue;
        }
        let value = entry
            .key
            .split('.')
            .try_fold(merged, |value, key| value.get(key));
        let Some(value) = value
            .and_then(toml::Value::as_str)
            .filter(|v| version.is_match(v))
        else {
            continue;
        };
        let name = entry.canonical;
        lines.insert(format!(": \"${{{name}:={value}}}\""));
        lines.insert(format!(
            "$script:{name} = if ($env:{name}) {{ $env:{name} }} else {{ '{value}' }}"
        ));
    }
    Ok(lines)
}

/// cargo-vet keeps its store in `supply-chain/` under each workspace it gates
/// (config.toml, audits.toml, imports.lock). `cargo vet` writes those files and
/// they record the versions of third-party crates, never this project's
/// release. The workspaces come from [supply_chain.cargo_vet].workspaces, so a
/// store is out of scope only where the SSOT says cargo-vet runs; the same
/// directory name anywhere else is scanned as authored text.
fn vet_store_prefixes(merged: &toml::Value) -> Vec<String> {
    merged
        .get("supply_chain")
        .and_then(|table| table.get("cargo_vet"))
        .and_then(|table| table.get("workspaces"))
        .and_then(toml::Value::as_array)
        .map(|workspaces| {
            workspaces
                .iter()
                .filter_map(toml::Value::as_str)
                .map(|workspace| format!("{}/supply-chain/", workspace.trim_end_matches('/')))
                .collect()
        })
        .unwrap_or_default()
}

/// A three-part version match can overlap the tail of an IPv4 address.
/// Validate the complete numeric token, rather than exempting a file or line:
/// a real version beside the address must still be checked.
fn is_ipv4_literal(line: &str, found: &regex::Match<'_>) -> bool {
    let bytes = line.as_bytes();
    let mut start = found.start();
    let mut end = found.end();
    while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
        start -= 1;
    }
    while end < bytes.len() && (bytes[end].is_ascii_digit() || bytes[end] == b'.') {
        end += 1;
    }
    line[start..end]
        .trim_matches('.')
        .parse::<std::net::Ipv4Addr>()
        .is_ok()
}

pub fn check(root: &Path) -> Report {
    let given = std::env::var("MIOS_CANONICAL_VER").ok();
    scan(root, "git", given.as_deref())
}

fn scan(root: &Path, git: &str, given: Option<&str>) -> Report {
    // Not a checkout of this repository at all: cannot run, not ok.
    if !root.join(".git").exists() {
        return cannot_run("not a git checkout (.git directory missing)");
    }
    let want = canonical(root, given);
    if want.is_empty() {
        return cannot_run("mios.toml [meta].mios_version is empty or unparseable");
    }
    let Some(files) = corpus(root, git) else {
        return cannot_run("git ls-files failed, so no file was scanned");
    };
    if files.is_empty() {
        return cannot_run("the tracked corpus is empty, so this check proved nothing");
    }
    let patterns =
        Regex::new(r"\bv?0\.[0-9]+\.[0-9]+\b").and_then(|p| Ok((p, Regex::new(RUST_TEXT)?)));
    let Ok((pat, rust_text)) = patterns else {
        return cannot_run("the version-literal pattern did not compile");
    };
    let merged = match mios_resolver::resolve_projection(root) {
        Ok(merged) => merged,
        Err(error) => {
            return cannot_run(&format!(
                "cannot verify generated SSOT version pins: {error}"
            ))
        }
    };
    let vet_stores = vet_store_prefixes(&merged);
    let projected = match upstream_projection_lines(&merged, &pat) {
        Ok(lines) => lines,
        Err(error) => {
            return cannot_run(&format!(
                "cannot verify generated SSOT version pins: {error}"
            ))
        }
    };

    let mut findings: Vec<String> = Vec::new();
    let mut scanned = 0usize;
    for rel in &files {
        if vet_stores.iter().any(|store| rel.starts_with(store)) {
            continue;
        }
        let path = root.join(rel);
        let body = match std::fs::read(&path) {
            Ok(body) => body,
            // A tracked deletion not yet staged, or a gitlink: no text here.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound || path.is_dir() => continue,
            Err(e) => return cannot_run(&format!("{rel} could not be read: {e}")),
        };
        let text = String::from_utf8_lossy(&body).into_owned();
        let lines: Vec<&str> = text.lines().collect();
        scanned += 1;
        if is_test_file(root, rel) {
            continue;
        }
        let mut skip = cfg_test_lines(rel, &text, &rust_text);
        skip.extend(dependency_lines(rel, &lines));
        for (idx, line) in lines.iter().enumerate() {
            if matches!(
                rel.as_str(),
                "automation/lib/globals.sh" | "automation/lib/globals.ps1"
            ) && projected.contains(line.trim())
            {
                continue;
            }
            if skip.contains(&(idx + 1)) {
                continue;
            }
            if EXEMPT_LINE.iter().any(|e| line.contains(e)) {
                continue;
            }
            for m in pat.find_iter(line) {
                if is_ipv4_literal(line, &m) {
                    continue;
                }
                let raw = m.as_str();
                let bare = raw.strip_prefix('v').unwrap_or(raw);
                if bare == want || EXEMPT_VALUE.contains(&bare) {
                    continue;
                }
                findings.push(format!(
                    "{}:{} hardcodes different version literal [{}], expected [{}]",
                    rel,
                    idx + 1,
                    raw,
                    want
                ));
            }
        }
    }
    if scanned == 0 {
        return cannot_run("no tracked file in scope is in the worktree, so nothing was scanned");
    }
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "no version literal in automation/, usr/libexec/ or tools/ diverges from [meta].mios_version={} ({} file(s) scanned)",
            want, scanned
        ),
        findings,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const META: &str = "[meta]\nmios_version='0.3.0'\n";
    const PIN: &str = "[build.native.windows]\ndriver_version='0.23.1'\n";
    const PINNED: &str = ": \"${MIOS_BUILD_NATIVE_WINDOWS_DRIVER_VERSION:=0.23.1}\"\n";
    /// Prose that cites an upstream release, and its two generated projections.
    const PROSE: &str =
        "[research.sources]\nvive='ViVeTool v0.3.4 (github.com/x/ViVe/releases/tag/v0.3.4)'\n";
    const PROSE_SH: &str = ": \"${MIOS_RESEARCH_SOURCES_VIVE:=ViVeTool v0.3.4 (github.com/x/ViVe/releases/tag/v0.3.4)}\"\n";
    const PROSE_PS: &str = "$script:MIOS_RESEARCH_SOURCES_VIVE = if ($env:MIOS_RESEARCH_SOURCES_VIVE) { $env:MIOS_RESEARCH_SOURCES_VIVE } else { 'ViVeTool v0.3.4 (github.com/x/ViVe/releases/tag/v0.3.4)' }\n";
    const VET: &str = "[supply_chain.cargo_vet]\nworkspaces=['tools/native']\n";
    const VETTED: &str = "[[exemptions.anyhow]]\nversion = \"0.25.1\"\n";
    const SH: &str = "automation/lib/globals.sh";
    const PS: &str = "automation/lib/globals.ps1";
    const USE: &str = "tools/consumer.sh";

    /// `->PATH` as a file's text plants a symlink there instead.
    struct Case {
        ssot: String,
        files: Vec<(&'static str, String)>,
        /// Tracked, then deleted from the worktree.
        gone: &'static str,
        /// What `.git` is: "init", "none" or "hollow" (a directory git refuses).
        repo: &'static str,
        git: &'static str,
        given: Option<&'static str>,
    }

    fn case(extra: &str, files: &[(&'static str, &str)]) -> Case {
        Case {
            ssot: format!("{META}{extra}"),
            files: files.iter().map(|(p, t)| (*p, t.to_string())).collect(),
            gone: "",
            repo: "init",
            git: "git",
            given: None,
        }
    }

    fn run(case: &Case) -> Report {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for (rel, text) in case.files.iter().chain([&(SSOT, case.ssot.clone())]) {
            let path = root.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            match text.strip_prefix("->") {
                Some(to) => std::os::unix::fs::symlink(to, path).unwrap(),
                None => std::fs::write(path, text).unwrap(),
            }
        }
        match case.repo {
            "init" => {
                for args in [["init", "-q"], ["add", "."]] {
                    let mut git = Command::new("git");
                    let ran = git.arg("-C").arg(root).args(args).status().unwrap();
                    assert!(ran.success(), "git {args:?}");
                }
            }
            "hollow" => std::fs::create_dir(root.join(".git")).unwrap(),
            _ => {}
        }
        if !case.gone.is_empty() {
            std::fs::remove_file(root.join(case.gone)).unwrap();
        }
        scan(root, case.git, case.given)
    }

    /// Wanted: `path:line [literal]` for every finding, or why the scan could not run.
    #[test]
    fn literals_are_found_exactly_where_they_are_authored() {
        type Want = Result<&'static [&'static str], &'static str>;
        let cfg_test = "fn prod() {} // 0.9.1\n#[cfg(test)] // 0.9.2\nmod tests { // 0.9.3\n  let v = \"v0.9.4\";\n} // 0.9.5\nfn after() {} // 0.9.7\n";
        let rows: Vec<(&str, Case, Want)> = vec![
            (
                "the release version is clean",
                case("", &[(USE, "echo 0.3.0\n")]),
                Ok(&[]),
            ),
            (
                "another version is named by file and line",
                case("", &[(USE, "echo 0.987.654\n")]),
                Ok(&["tools/consumer.sh:1 [0.987.654]"]),
            ),
            (
                "every governed tree is scanned, others and machine output are not",
                case(
                    "",
                    &[
                        ("automation/a.sh", "0.9.1"),
                        ("tools/a.json", "0.9.2"),
                        ("tools/tests/golden/a.txt", "0.9.3"),
                        ("usr/libexec/a", "\n0.9.4"),
                        ("usr/share/a", "0.9.5"),
                        (USE, "0.8.3\nINTEL_SG_FALLBACK_TAG=v0.9.7"),
                    ],
                ),
                Ok(&["automation/a.sh:1 [0.9.1]", "usr/libexec/a:2 [0.9.4]"]),
            ),
            (
                "a path git would quote is scanned",
                case("", &[("tools/\u{e9}.sh", "0.9.1")]),
                Ok(&["tools/\u{e9}.sh:1 [0.9.1]"]),
            ),
            (
                "a given version wins over the SSOT",
                Case {
                    given: Some(" 0.9.1 "),
                    ..case("", &[(USE, "0.9.1 0.3.0")])
                },
                Ok(&["tools/consumer.sh:1 [0.3.0]"]),
            ),
            (
                "a blank given version falls back to the SSOT",
                Case {
                    given: Some(" "),
                    ..case("", &[(USE, "0.3.0")])
                },
                Ok(&[]),
            ),
            (
                "[system].version stands in for [meta]",
                Case {
                    ssot: "[system]\nversion='0.9.1'\n".into(),
                    ..case("", &[(USE, "0.9.1")])
                },
                Ok(&[]),
            ),
            // SSOT values projected into the generated globals.
            (
                "an exact upstream pin projection is clean",
                case(PIN, &[(SH, PINNED)]),
                Ok(&[]),
            ),
            (
                "a changed upstream pin is not",
                case(PIN, &[(SH, &PINNED.replace("0.23.1", "0.23.2"))]),
                Ok(&["automation/lib/globals.sh:1 [0.23.2]"]),
            ),
            (
                "a pin is not exempt in authored glue",
                case(PIN, &[(SH, PINNED), ("automation/authored.sh", PINNED)]),
                Ok(&["automation/authored.sh:1 [0.23.1]"]),
            ),
            (
                "an authored line beside a projection is checked",
                case(PIN, &[(SH, &format!("{PINNED}echo 0.23.1\n"))]),
                Ok(&["automation/lib/globals.sh:2 [0.23.1]"]),
            ),
            (
                "a version cited in SSOT prose projects cleanly",
                case(PROSE, &[(SH, PROSE_SH), (PS, PROSE_PS)]),
                Ok(&[]),
            ),
            (
                "a hand-changed prose projection is a finding",
                case(
                    PROSE,
                    &[
                        (SH, &PROSE_SH.replace("v0.3.4 (", "v0.3.5 (")),
                        (PS, PROSE_PS),
                    ],
                ),
                Ok(&[
                    "automation/lib/globals.sh:1 [v0.3.5]",
                    "automation/lib/globals.sh:1 [v0.3.4]",
                ]),
            ),
            (
                "the same prose in authored glue is a finding",
                case(
                    PROSE,
                    &[
                        (SH, PROSE_SH),
                        (PS, PROSE_PS),
                        ("automation/authored.sh", PROSE_SH),
                    ],
                ),
                Ok(&[
                    "automation/authored.sh:1 [v0.3.4]",
                    "automation/authored.sh:1 [v0.3.4]",
                ]),
            ),
            // Addresses.
            (
                "an IPv4 address is not a version",
                case("", &[(USE, "curl http://127.0.0.2:19090/health\n")]),
                Ok(&[]),
            ),
            (
                "an address does not hide a version beside it",
                case("", &[(USE, "curl http://127.0.0.2:19090/v0.9.9\n")]),
                Ok(&["tools/consumer.sh:1 [v0.9.9]"]),
            ),
            (
                "an invalid address is not exempt",
                case("", &[(USE, "echo 256.0.0.2 0.9.8\n")]),
                Ok(&["tools/consumer.sh:1 [0.0.2]", "tools/consumer.sh:1 [0.9.8]"]),
            ),
            // Rust test modules hold test data.
            (
                "a cfg(test) item is skipped to its closing brace and no further",
                case("", &[("tools/b.rs", cfg_test)]),
                Ok(&["tools/b.rs:1 [0.9.1]", "tools/b.rs:6 [0.9.7]"]),
            ),
            (
                "only Rust has cfg(test) items",
                case(
                    "",
                    &[
                        ("automation/x.sh", "#[cfg(test)]\nmod tests {\n0.9.1 }"),
                        ("tools/x.py", "#[cfg(test)]\nmod tests {\n0.9.1 }"),
                    ],
                ),
                Ok(&["automation/x.sh:3 [0.9.1]", "tools/x.py:3 [0.9.1]"]),
            ),
            (
                "a brace in a string, a character or a comment ends nothing",
                case(
                    "",
                    &[(
                        "tools/a.rs",
                        "#[cfg(test)]\nmod t { let s = (\"}\", r#\"\"}\"#, '}'); // }\nlet v = \"v0.9.8\";\n}\n// {\nlet v = \"v0.9.9\";\n",
                    )],
                ),
                Ok(&["tools/a.rs:6 [v0.9.9]"]),
            ),
            (
                "an item without braces ends at its semicolon",
                case("", &[("tools/a.rs", "#[cfg(test)]\nmod t;\nconst V: &str = \"0.9.1\";\nfn a() {}\n")]),
                Ok(&["tools/a.rs:3 [0.9.1]"]),
            ),
            (
                "a file that is a test module holds test data, one beside it does not",
                case(
                    "",
                    &[
                        ("tools/a/mod.rs", "#[cfg(test)]\npub(crate) mod fake;\nmod real;\n#[cfg(test)]\nmod t {}\n"),
                        ("tools/a/fake.rs", "0.9.1"),
                        ("tools/a/real.rs", "0.9.2"),
                        ("usr/libexec/test_a.py", "0.9.3"),
                        ("usr/libexec/a_test_a.py", "0.9.4"),
                    ],
                ),
                Ok(&["tools/a/real.rs:1 [0.9.2]", "usr/libexec/a_test_a.py:1 [0.9.4]"]),
            ),
            (
                "a dependency has a version of its own, the package has ours",
                case(
                    "",
                    &[(
                        "tools/a/Cargo.toml",
                        "[package]\nversion = \"0.9.1\"\n[target.x.dependencies]\na = \"0.9.2\"\n[dev-dependencies.b]\nversion = \"0.9.3\"\n[package.metadata]\nx = \"0.9.4\"\n",
                    )],
                ),
                Ok(&["tools/a/Cargo.toml:2 [0.9.1]", "tools/a/Cargo.toml:8 [0.9.4]"]),
            ),
            // cargo-vet's store lists third-party versions.
            (
                "a cargo-vet store is skipped where the SSOT says cargo-vet runs",
                case(
                    VET,
                    &[("tools/native/supply-chain/config.toml", VETTED), (USE, "")],
                ),
                Ok(&[]),
            ),
            (
                "the same directory name elsewhere is authored text",
                case(
                    VET,
                    &[
                        ("tools/native/supply-chain/config.toml", VETTED),
                        ("tools/other/supply-chain/config.toml", VETTED),
                    ],
                ),
                Ok(&["tools/other/supply-chain/config.toml:2 [0.25.1]"]),
            ),
            (
                "no store is skipped without the SSOT table",
                case("", &[("tools/native/supply-chain/config.toml", VETTED)]),
                Ok(&["tools/native/supply-chain/config.toml:2 [0.25.1]"]),
            ),
            // Nothing scanned is never clean.
            (
                "no checkout",
                Case {
                    repo: "none",
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("not a git checkout"),
            ),
            (
                "git refuses the tree",
                Case {
                    repo: "hollow",
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("git ls-files failed"),
            ),
            (
                "git is not installed",
                Case {
                    git: "/nonexistent/git",
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("git ls-files failed"),
            ),
            (
                "no tracked file in scope",
                case("", &[]),
                Err("tracked corpus is empty"),
            ),
            (
                "a deleted file is skipped beside others",
                Case {
                    gone: USE,
                    ..case("", &[(USE, "0.9.1"), ("tools/b.sh", "0.9.2")])
                },
                Ok(&["tools/b.sh:1 [0.9.2]"]),
            ),
            (
                "every file deleted",
                Case {
                    gone: USE,
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("nothing was scanned"),
            ),
            (
                "an unreadable file",
                case("", &[(USE, "->consumer.sh")]),
                Err("tools/consumer.sh could not be read"),
            ),
            (
                "no release version",
                Case {
                    ssot: "[meta]\n".into(),
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("mios_version is empty"),
            ),
            (
                "an SSOT that does not parse",
                Case {
                    ssot: "[meta\n".into(),
                    given: Some("0.3.0"),
                    ..case("", &[(USE, "0.3.0")])
                },
                Err("cannot verify generated SSOT version pins"),
            ),
        ];
        let mut failed = Vec::new();
        for (name, case, want) in &rows {
            let r = run(case);
            let expected = case.given.map(str::trim).filter(|v| !v.is_empty());
            let expected = expected.unwrap_or(if case.ssot.contains("system") {
                "0.9.1"
            } else {
                "0.3.0"
            });
            let good = match want {
                Ok(lines) => {
                    let lines: Vec<String> = lines
                        .iter()
                        .map(|l| {
                            format!(
                                "{}, expected [{expected}]",
                                l.replace(" [", " hardcodes different version literal [")
                            )
                        })
                        .collect();
                    r.could_not_run.is_none() && r.findings == lines && r.ok == lines.is_empty()
                }
                Err(why) => {
                    let json: serde_json::Value = serde_json::from_str(&r.render_json()).unwrap();
                    r.code() == crate::EXIT_CANNOT_RUN
                        && !r.ok
                        && json["status"] == "could_not_run"
                        && json["summary"].as_str().is_some_and(|s| s.contains(why))
                }
            };
            if !good {
                failed.push(format!(
                    "{name}: want {want:?}, got {:?} {:?}",
                    r.could_not_run, r.findings
                ));
            }
        }
        assert!(failed.is_empty(), "\n{}", failed.join("\n"));
    }
}
