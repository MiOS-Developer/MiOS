// AI-hint: Asserts every path named in an AI-related/AI-doc header or a markdown link resolves in the repository; the corpus is the TRACKED tree, so the verdict never moves with a developer's untracked working copies.
// AI-related: usr/share/mios/mios.toml, automation/98-drift-checks.sh

use crate::port::support::{linked_to_program, present, ssot, text, tracked};
use crate::Report;
use regex::Regex;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const CHECK: &str = "doc-refs-resolve";
const BASELINE_FILE: &str = "usr/share/mios/reference/stale-refs-baseline.tsv";
const SCAN_EXT: [&str; 16] = [
    ".py",
    ".sh",
    ".bash",
    ".toml",
    ".ps1",
    ".psm1",
    ".rs",
    ".service",
    ".container",
    ".timer",
    ".socket",
    ".target",
    ".conf",
    ".yml",
    ".yaml",
    ".md",
];
/// Files whose references are deliberately outside the check: task registers
/// name planned paths.
const SKIP_BASENAME: [&str; 2] = ["tasks.jsonl", "doc-generative-documentation.md"];
/// Upstream code the repository carries but does not author.
const SKIP_SEGMENT: &str = "vendored/";
/// Runtime and system trees, never repository paths.
const RUNTIME_PREFIX: [&str; 6] = ["/etc/", "/var/", "/tmp/", "/proc/", "/sys/", "/run/"];
const URL_PREFIX: [&str; 3] = ["http://", "https://", "localhost"];
const REF_SUFFIX: [&str; 8] = [
    ".sh", ".py", ".toml", ".ps1", ".json", ".yaml", ".yml", ".md",
];
const LINK_SUFFIX: [&str; 8] = [
    ".md", ".sh", ".py", ".toml", ".json", ".txt", ".png", ".svg",
];

fn report(ok: bool, summary: String, findings: Vec<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary,
        findings,
    }
}

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

struct Res {
    header: Regex,
    link: Regex,
    line_suffix: Regex,
    parens: Regex,
    section: Regex,
}

impl Res {
    fn new() -> Result<Res, String> {
        let regex = |p: &str| Regex::new(p).map_err(|e| e.to_string());
        Ok(Res {
            header: regex(
                r"(?m)^[^\S\n]*(?:#|//)[^\S\n]*AI-(?:related|doc):[^\S\n]*(.+)$|<!--\s*AI-(?:related|doc):\s*(.*?)\s*-->",
            )?,
            link: regex(r"\[([^\]]+)\]\(([^)]+)\)")?,
            line_suffix: regex(r":\d+.*$")?,
            parens: regex(r"\s*\([^)]*\)")?,
            section: regex(r"(?:\s*\[[^\]]*\]|(?:\s+\[[^\]]*\](?:\.[\w.-]+)?)+)\s*$")?,
        })
    }
}

/// The tracked files that can hold a reference. A filesystem walk would read every worktree
/// checked out under the repository and report one reference once per copy.
fn corpus(root: &Path) -> Result<Vec<String>, String> {
    let mut files = tracked(root, &[])?;
    files.retain(|f| {
        let base = f.rsplit('/').next().unwrap_or(f);
        SCAN_EXT.iter().any(|e| f.ends_with(e))
            && !f.contains(SKIP_SEGMENT)
            && !SKIP_BASENAME.contains(&base)
            // A tracked symlink names an image-root path that need not exist on the checking
            // host; the file it points at is tracked and read under its own path.
            && !root.join(f).is_symlink()
    });
    if files.is_empty() {
        return Err("the tracked corpus is empty, so this check proved nothing".into());
    }
    Ok(files)
}

/// The candidate roots a reference may be written against, in the order the
/// gate has always tried them: beside the file, one and two directories up,
/// the agent-pipe tree, and the repository root.
fn resolves(root: &Path, dir: &Path, rel: &str) -> bool {
    let rel = rel.trim_start_matches('/');
    let mut cands: Vec<PathBuf> = vec![dir.join(rel)];
    if let Some(p) = dir.parent() {
        cands.push(p.join(rel));
        if let Some(pp) = p.parent() {
            cands.push(pp.join(rel));
        }
    }
    cands.push(root.join("usr/lib/mios/agent-pipe").join(rel));
    cands.push(root.join(rel));
    // A ported tool is a link that dangles in a checkout; its program must still know its name.
    cands.iter().any(|c| c.exists()) || cands.iter().any(|c| linked_to_program(root, c))
}

/// One AI-header token, reduced to the path it names.
fn clean(tok: &str, re: &Res) -> String {
    let t = tok.trim().trim_end_matches(',').trim();
    let t = re.line_suffix.replace(t, "");
    let t = re.parens.replace_all(t.trim(), "");
    // "file.toml [section] [other].key" is a file and its settings, not a path.
    re.section.replace(t.trim(), "").trim().to_string()
}

fn header_ref_is_path(t: &str) -> bool {
    if t.is_empty() || t.starts_with('[') || t.starts_with("@@") || t.starts_with('<') {
        return false;
    }
    if !(t.contains('/') || REF_SUFFIX.iter().any(|e| t.ends_with(e))) {
        return false;
    }
    if RUNTIME_PREFIX.iter().any(|p| t.starts_with(p)) {
        return false;
    }
    // In a format string, {} stands for a path.
    !t.contains("{}") && !URL_PREFIX.iter().any(|p| t.starts_with(p))
}

fn link_is_path(t: &str) -> bool {
    if t.is_empty() {
        return false;
    }
    if t.starts_with("http://")
        || t.starts_with("https://")
        || t.starts_with("mailto:")
        || t.starts_with('#')
        || t.starts_with("file://")
    {
        return false;
    }
    LINK_SUFFIX.iter().any(|e| t.ends_with(e)) || t.ends_with(".jpg") || t.contains('/')
}

fn glob_to_regex_str(pat: &str) -> String {
    let mut s = String::from("^");
    for c in pat.chars() {
        match c {
            '*' => s.push_str(".*"),
            '?' => s.push('.'),
            '.' | '+' | '(' | ')' | '[' | ']' | '{' | '}' | '^' | '$' | '|' | '\\' => {
                s.push('\\');
                s.push(c);
            }
            _ => s.push(c),
        }
    }
    s.push('$');
    s
}

fn is_allowlisted(t: &str, allowlist: &[String]) -> bool {
    let t_trim = t.trim_start_matches('/');
    for a in allowlist {
        let a_trim = a.trim_start_matches('/');
        if t == a || t_trim == a_trim {
            return true;
        }
        if (a.ends_with('/') || a.ends_with('-') || a.ends_with('_'))
            && (t.starts_with(a) || t_trim.starts_with(a_trim))
        {
            return true;
        }
        if a.contains('*') || a.contains('?') {
            let pat = glob_to_regex_str(a_trim);
            if let Ok(re) = Regex::new(&pat) {
                if re.is_match(t_trim) {
                    return true;
                }
            }
        }
    }
    false
}

fn slugify_heading(h: &str) -> String {
    let mut clean = h.trim();
    if let Some(pos) = clean.rfind("{#") {
        if clean.ends_with('}') {
            clean = clean[..pos].trim();
        }
    }
    let mut without_html = String::new();
    let mut in_tag = false;
    for c in clean.chars() {
        if c == '<' {
            in_tag = true;
        } else if c == '>' {
            in_tag = false;
        } else if !in_tag {
            without_html.push(c);
        }
    }
    let s = without_html.to_lowercase();
    let mut slug = String::new();
    for c in s.chars() {
        if c.is_alphanumeric() || c == '_' || c == '-' {
            slug.push(c);
        } else if c.is_whitespace() {
            slug.push('-');
        }
    }
    slug
}

fn collapse_hyphens(s: &str) -> String {
    let mut out = String::new();
    let mut last_was_hyphen = false;
    for c in s.chars() {
        if c == '-' {
            if !last_was_hyphen {
                out.push(c);
                last_was_hyphen = true;
            }
        } else {
            out.push(c);
            last_was_hyphen = false;
        }
    }
    out
}

fn extract_markdown_anchors(text: &str) -> Vec<String> {
    let mut anchors = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let without_hashes = trimmed.trim_start_matches('#');
            if without_hashes.starts_with(' ') || without_hashes.starts_with('\t') {
                let h = without_hashes.trim();
                let slug = slugify_heading(h);
                if !slug.is_empty() {
                    let collapsed = collapse_hyphens(&slug);
                    if collapsed != slug {
                        anchors.push(collapsed);
                    }
                    anchors.push(slug);
                }
                if let Some(start) = h.rfind("{#") {
                    if let Some(end) = h[start..].find('}') {
                        let cid = &h[start + 2..start + end];
                        if !cid.is_empty() {
                            anchors.push(cid.to_string());
                        }
                    }
                }
            }
        }
    }
    for part in text.split('<') {
        if let Some(gt) = part.find('>') {
            let tag = &part[..gt];
            for attr in ["name=", "id="] {
                if let Some(pos) = tag.find(attr) {
                    let rest = &tag[pos + attr.len()..];
                    if let Some(quote) = rest.chars().next() {
                        if quote == '"' || quote == '\'' {
                            if let Some(end_quote) = rest[1..].find(quote) {
                                let val = &rest[1..1 + end_quote];
                                if !val.is_empty() {
                                    anchors.push(val.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    anchors
}

/// Where `git` says the last commit that touched `stale` moved it.
fn renamed_to(root: &Path, stale: &str) -> Vec<String> {
    let git = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(root).args(args).output();
        let out = out.ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    let commit = git(&["log", "-1", "--format=%H", "--", stale]).unwrap_or_default();
    if commit.trim().is_empty() {
        return Vec::new();
    }
    let show = [
        "show",
        "-M",
        "--diff-filter=R",
        "--name-status",
        "--format=",
        commit.trim(),
    ];
    let moves = git(&show).unwrap_or_default();
    let moves = moves
        .lines()
        .map(|line| line.split('\t').collect::<Vec<_>>());
    moves
        .filter_map(|fields| match fields[..] {
            [kind, from, to, ..] if kind.starts_with('R') && from.trim() == stale => {
                Some(to.trim().to_owned())
            }
            _ => None,
        })
        .collect()
}

/// The files a stale path may have become: its rename in git, else the corpus files of its name.
fn successors(root: &Path, files: &[String], stale: &str) -> Vec<String> {
    let stale = stale.trim_start_matches('/');
    let renamed = renamed_to(root, stale);
    let gone_again = renamed.len() == 1 && !root.join(&renamed[0]).exists();
    if !renamed.is_empty() && !gone_again {
        return renamed;
    }
    let name = |path: &str| path.rsplit('/').next().map(str::to_owned);
    let mut same: Vec<_> = files
        .iter()
        .filter(|f| name(f) == name(stale) && *f != stale)
        .cloned()
        .collect();
    same.sort();
    same
}

/// The `file: target` pairs already tolerated; None in a tree without a baseline.
fn load_baseline(root: &Path) -> Result<Option<HashSet<String>>, String> {
    let path = root.join(BASELINE_FILE);
    if !present(root, &path)? {
        return Ok(None);
    }
    let mut set = HashSet::new();
    for line in text(&path)?.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((f, rest)) = line.split_once('\t') {
            let tok = rest.split('\t').next().unwrap_or(rest).trim();
            set.insert(format!("{}: {}", f.trim(), tok));
        } else if let Some((f, tok)) = line.split_once(':') {
            set.insert(format!("{}: {}", f.trim(), tok.trim()));
        } else {
            set.insert(line.to_string());
        }
    }
    Ok(Some(set))
}

/// A `rel: target` finding, naming the target's successor when there is one and every candidate
/// when there are more.
fn with_rename_hint(root: &Path, files: &[String], finding: &str) -> String {
    let target = finding.split_once(": ").map_or(finding, |(_, t)| t);
    let target = target.split('#').next().unwrap_or(target);
    match &successors(root, files, target)[..] {
        [] => finding.to_string(),
        [only] => format!("{finding} (renamed: {only})"),
        many => format!("{finding} (candidates: {})", many.join(", ")),
    }
}

/// What both entry points read from [docs]: the ceiling and the allowlist.
fn docs_policy(root: &Path) -> Result<(i64, Vec<String>), String> {
    let data = ssot(root)?;
    let docs = data.get("docs").and_then(|d| d.as_table());
    let max_stale = docs
        .and_then(|d| d.get("max_stale_doc_refs"))
        .and_then(|v| v.as_integer())
        .unwrap_or(0);
    let allowlist: Vec<String> = docs
        .and_then(|d| d.get("ref_allowlist"))
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default();
    Ok((max_stale, allowlist))
}

/// Every path one file's AI-related/AI-doc headers name that does not resolve.
fn header_stale(root: &Path, dir: &Path, body: &str, re: &Res, allow: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for c in re.header.captures_iter(body) {
        let raw = c
            .get(1)
            .or_else(|| c.get(2))
            .map(|m| m.as_str())
            .unwrap_or("");
        // In a string literal, the header ends at the escaped line break.
        let raw = raw.split("\\n").next().unwrap_or(raw);
        for tok in raw.split(',') {
            let t = clean(tok, re);
            if header_ref_is_path(&t) && !is_allowlisted(&t, allow) && !resolves(root, dir, &t) {
                out.push(t);
            }
        }
    }
    out
}

/// `doc-refs-headers`: every unresolved header path as `rel<TAB>target`, with
/// no baseline, so the comment census can mark the blocks that name one (R7).
pub fn headers(root: &Path) -> Report {
    let report = unresolved_headers(root).unwrap_or_else(cannot_run);
    Report {
        check: "doc-refs-headers".to_string(),
        ..report
    }
}

fn unresolved_headers(root: &Path) -> Result<Report, String> {
    let re = Res::new()?;
    let (_, allowlist) = docs_policy(root)?;
    // The doc-refs-resolve corpus, so the two verdicts can never disagree.
    let files = corpus(root)?;
    let mut findings = Vec::new();
    for rel in &files {
        let fpath = root.join(rel);
        let dir = fpath.parent().unwrap_or(root).to_path_buf();
        let body = match std::fs::read(&fpath) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            Err(e) => return Err(format!("{rel} is unreadable: {e}")),
        };
        for t in header_stale(root, &dir, &body, &re, &allowlist) {
            findings.push(format!("{rel}\t{t}"));
        }
    }
    let summary = format!(
        "{} unresolved AI header reference(s) across {} tracked file(s)",
        findings.len(),
        files.len()
    );
    Ok(report(findings.is_empty(), summary, findings))
}

pub fn check(root: &Path) -> Report {
    resolve(root).unwrap_or_else(cannot_run)
}

fn resolve(root: &Path) -> Result<Report, String> {
    let re = Res::new()?;
    let (max_stale, allowlist) = docs_policy(root)?;
    let files = corpus(root)?;

    let mut stale: Vec<String> = Vec::new();
    let mut unreadable: Vec<String> = Vec::new();
    for rel in &files {
        let fpath = root.join(rel);
        let dir = fpath.parent().unwrap_or(root).to_path_buf();
        let base = rel.rsplit('/').next().unwrap_or(rel);
        let body = match std::fs::read(&fpath) {
            Ok(b) => String::from_utf8_lossy(&b).into_owned(),
            // A read failure used to be swallowed, dropping the file from the
            // corpus while the check still reported success over the rest.
            Err(e) => {
                unreadable.push(format!("{rel}: {e}"));
                continue;
            }
        };
        for t in header_stale(root, &dir, &body, &re, &allowlist) {
            stale.push(format!("{rel}: {t}"));
        }
        if base.ends_with(".md") {
            for c in re.link.captures_iter(&body) {
                let raw_link = c.get(2).map(|m| m.as_str()).unwrap_or("").trim();
                if raw_link.is_empty()
                    || raw_link.starts_with("http://")
                    || raw_link.starts_with("https://")
                    || raw_link.starts_with("mailto:")
                    || raw_link.starts_with("file://")
                {
                    continue;
                }
                let (target_file, fragment) = match raw_link.split_once('#') {
                    Some((f, frag)) => (f.trim(), Some(frag.trim())),
                    None => (raw_link, None),
                };
                if !target_file.is_empty() && !link_is_path(target_file) {
                    continue;
                }
                if is_allowlisted(raw_link, &allowlist)
                    || (!target_file.is_empty() && is_allowlisted(target_file, &allowlist))
                {
                    continue;
                }
                if let Some(frag) = fragment {
                    if is_allowlisted(frag, &allowlist) {
                        continue;
                    }
                }
                let resolved_path = if target_file.is_empty() {
                    Some(fpath.clone())
                } else {
                    let rel_t = target_file.trim_start_matches('/');
                    let mut cand = None;
                    if dir.join(rel_t).exists() {
                        cand = Some(dir.join(rel_t));
                    } else if root.join(rel_t).exists() {
                        cand = Some(root.join(rel_t));
                    } else if let Some(p) = dir.parent() {
                        if p.join(rel_t).exists() {
                            cand = Some(p.join(rel_t));
                        }
                    }
                    cand
                };

                let Some(tpath) = resolved_path else {
                    stale.push(format!("{rel}: {target_file}"));
                    continue;
                };

                if let Some(frag) = fragment {
                    if !frag.is_empty() && tpath.extension().is_some_and(|ext| ext == "md") {
                        let target_content = if tpath == fpath {
                            body.clone()
                        } else {
                            match std::fs::read(&tpath) {
                                Ok(b) => String::from_utf8_lossy(&b).into_owned(),
                                Err(e) => {
                                    unreadable.push(format!("{}: {e}", tpath.display()));
                                    continue;
                                }
                            }
                        };
                        let anchors = extract_markdown_anchors(&target_content);
                        let frag_lower = frag.to_lowercase();
                        let frag_slug = slugify_heading(frag);
                        let frag_collapsed = collapse_hyphens(&frag_slug);
                        let found = anchors.iter().any(|a| {
                            a == frag
                                || a.to_lowercase() == frag_lower
                                || *a == frag_slug
                                || *a == frag_collapsed
                        });
                        if !found {
                            stale.push(format!("{rel}: {raw_link}"));
                        }
                    }
                }
            }
        }
    }

    if !unreadable.is_empty() {
        let n = unreadable.len();
        unreadable.truncate(10);
        return Ok(report(
            false,
            String::new(),
            std::iter::once(format!(
                "{n} tracked file(s) unreadable, so their references went unchecked"
            ))
            .chain(unreadable)
            .collect(),
        ));
    }

    let baseline = load_baseline(root)?;
    if let Some(base_set) = &baseline {
        let new_breaks: Vec<&String> = stale.iter().filter(|f| !base_set.contains(*f)).collect();
        if !new_breaks.is_empty() {
            let mut findings = vec![format!(
                "{} new stale reference(s) not in baseline ({}):",
                new_breaks.len(),
                BASELINE_FILE
            )];
            for nb in new_breaks {
                findings.push(with_rename_hint(root, &files, nb));
            }
            return Ok(report(false, String::new(), findings));
        }
    }

    let n = stale.len() as i64;
    let allowed_ceiling = baseline.map_or(max_stale, |b| b.len() as i64);
    if n > allowed_ceiling {
        let mut findings = vec![format!(
            "{n} stale reference(s) across {} tracked file(s) (max allowed {allowed_ceiling}):",
            files.len()
        )];
        // Every one: this list is the backlog someone has to work through.
        findings.extend(stale.iter().map(|f| with_rename_hint(root, &files, f)));
        return Ok(report(false, String::new(), findings));
    }
    // The pass line states the count it measured, in the same form as the
    // failure line. Without it a clean tree printed no number, and anything
    // reading the count (the negative test's baseline) saw nothing to compare.
    // Under a non-zero ceiling it also stops a pass from claiming every path
    // resolves while some are only tolerated.
    let verdict = if n == 0 {
        "every path named in an AI header or a markdown link resolves"
    } else {
        "the remainder is tolerated by the ceiling, not resolved"
    };
    Ok(report(
        true,
        format!(
            "{n} stale reference(s) across {} tracked file(s) (max allowed {allowed_ceiling}); {verdict}",
            files.len()
        ),
        Vec::new(),
    ))
}
/// Planted trees for the tests here and in the documentation checks under `port`.
#[cfg(test)]
pub(crate) mod fixture {
    use crate::Report;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::Write;
    use std::path::Path;
    use std::process::{Command, Stdio};

    pub type Pairs<'a> = &'a [(&'a str, &'a str)];

    /// One planted change to a check's clean tree, and all the check then says.
    pub struct Row {
        name: String,
        check: String,
        /// Text replaced in the base files.
        edit: Vec<(String, String)>,
        files: Vec<(String, String)>,
        want: String,
    }

    pub fn row(name: &str, check: &str, edit: Pairs, files: Pairs, want: &str) -> Row {
        let own = |pairs: Pairs| {
            let pairs = pairs
                .iter()
                .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()));
            pairs.collect()
        };
        Row {
            name: name.to_owned(),
            check: check.to_owned(),
            edit: own(edit),
            files: own(files),
            want: want.to_owned(),
        }
    }

    fn git(root: &Path, args: &[&str], input: &str) {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=g", "-c", "user.email=g@example.invalid"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        drop(stdin);
        assert!(child.wait().unwrap().success(), "git {args:?}");
    }

    /// Writes `files` below `root` and tracks them. A body may open with a word that makes it
    /// something else: `raw:` one byte per character, `link:` a symlink, `socket:` a file no read
    /// can open, `was:OLD` a file renamed from OLD in the last commit, `then:` a file written after
    /// tracking, `gone:` one removed after it, and `unmerged:` a path a merge left open.
    pub fn plant<'a>(root: &Path, files: impl IntoIterator<Item = (&'a str, &'a str)>) {
        let mut later = Vec::new();
        for (rel, body) in files {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match body.split_once(':') {
                Some(("raw", bytes)) => {
                    let bytes: Vec<u8> = bytes.chars().map(|c| u8::try_from(c).unwrap()).collect();
                    fs::write(path, bytes).unwrap();
                }
                Some(("link", to)) => std::os::unix::fs::symlink(to, path).unwrap(),
                Some(("socket", _)) => {
                    std::os::unix::net::UnixListener::bind(path).unwrap();
                }
                Some(("was", old)) => {
                    fs::write(root.join(old), "# one\n").unwrap();
                    later.push((rel, "was", old));
                }
                Some(("unmerged", _)) => {
                    fs::write(path, "").unwrap();
                    later.push((rel, "unmerged", ""));
                }
                Some(("then", text)) => later.push((rel, "then", text)),
                Some(("gone", text)) => {
                    if !rel.starts_with(".git") {
                        fs::write(path, text).unwrap();
                    }
                    later.push((rel, "gone", ""));
                }
                _ => fs::write(path, body).unwrap(),
            }
        }
        git(root, &["init", "-q"], "");
        git(root, &["add", "-A"], "");
        for (rel, what, text) in later {
            let path = root.join(rel);
            match what {
                "was" => {
                    git(root, &["commit", "-qm", "one"], "");
                    git(root, &["mv", text, rel], "");
                    git(root, &["commit", "-qm", "two"], "");
                }
                "unmerged" => {
                    let empty = "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391";
                    let stages = format!(
                        "0 {empty}\t{rel}\n100644 {empty} 1\t{rel}\n100644 {empty} 2\t{rel}\n"
                    );
                    git(root, &["update-index", "--index-info"], &stages);
                }
                "then" => fs::write(path, text).unwrap(),
                _ if path.is_dir() => fs::remove_dir_all(path).unwrap(),
                _ => {
                    fs::remove_file(&path).unwrap();
                    // As git does, leave no empty directory behind.
                    let mut dir = path.parent();
                    while let Some(empty) = dir.filter(|d| fs::remove_dir(d).is_ok()) {
                        dir = empty.parent();
                    }
                }
            }
        }
    }

    /// All a report says, with the tree's own path written as ROOT.
    pub fn said(report: Report, root: &Path) -> String {
        let text = match report.could_not_run {
            Some(why) => format!("cannot run: {why}"),
            None if report.ok => format!("clean: {}", report.summary),
            None => report.findings.join("\n"),
        };
        text.replace(&*root.to_string_lossy(), "ROOT")
    }

    /// Fails with every `(name, got, want)` that differs; a want ending in `...` is a beginning.
    pub fn agree(rows: impl IntoIterator<Item = (String, String, String)>) {
        let mut failed = String::new();
        for (name, got, want) in rows {
            let same = match want.strip_suffix("...") {
                Some(start) => got.starts_with(start),
                None => got == want,
            };
            if !same {
                failed += &format!("\n--- {name}\ngot:  {got}\nwant: {want}\n");
            }
        }
        assert!(failed.is_empty(), "{failed}");
    }

    /// Runs each row's check over its base files, edited and added to.
    pub fn every(bases: &[(&str, Pairs)], rows: &[Row], run: impl Fn(&str, &Path) -> Report) {
        agree(rows.iter().map(|row| {
            let base = bases.iter().filter(|(check, _)| *check == row.check);
            let base = base.flat_map(|(_, files)| *files);
            let mut files: BTreeMap<&str, String> =
                base.map(|(rel, body)| (*rel, (*body).to_owned())).collect();
            let mut idle = String::new();
            for (from, to) in &row.edit {
                if !files.values().any(|body| body.contains(from)) {
                    idle += &format!("no base file holds {from:?}; ");
                }
                for body in files.values_mut() {
                    *body = body.replace(from, to);
                }
            }
            files.extend(row.files.iter().map(|(rel, body)| (&**rel, body.clone())));
            let tmp = tempfile::tempdir().unwrap();
            plant(tmp.path(), files.iter().map(|(rel, body)| (*rel, &**body)));
            let got = said(run(&row.check, tmp.path()), tmp.path());
            (row.name.clone(), idle + &got, row.want.clone())
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{every, row, Pairs};
    use super::*;

    const RESOLVE: &str = "doc-refs-resolve";
    const HEADERS: &str = "doc-refs-headers";
    const SSOT: &str = "usr/share/mios/mios.toml";
    const PORTED: &str = "src/mios-rs/mios-runtime/src/port/tool.rs";
    const POLICY: Pairs = &[(
        SSOT,
        "[docs]\nmax_stale_doc_refs = 0\nref_allowlist = [\"some/allowed/path.py\", \"gen-\", \"*.unit\"]\n",
    )];

    #[test]
    fn references() {
        let numbers = || (0..25).map(|i| format!("tools/missing-{i}.py"));
        let many = format!(
            "# AI-related: {}\n",
            numbers().collect::<Vec<_>>().join(", ")
        );
        let each: String = numbers().map(|n| format!("\nf.py: {n}")).collect();
        let clean = |files: usize| {
            format!("clean: 0 stale reference(s) across {files} tracked file(s) (max allowed 0); every path named in an AI header or a markdown link resolves")
        };
        let stale = |files: usize, found: &str| {
            let n = found.trim_start().lines().count();
            format!(
                "{n} stale reference(s) across {files} tracked file(s) (max allowed 0):\n{}",
                found.trim_start()
            )
        };
        let row = |name: &str, files: Pairs, want: &str| row(name, RESOLVE, &[], files, want);
        let baseline = "# file\ttarget\na.py\ttools/gone.py\tdangling\n";
        let heading = "# Real Heading\n\nContent\n";
        every(
            &[(RESOLVE, POLICY)],
            &[
                row("a header naming a missing file", &[("a.py", "# AI-related: tools/gone.py\n")], &stale(2, "a.py: tools/gone.py")),
                row("a header naming a present file", &[("b.py", "# AI-related: a.py\n"), ("a.py", "x = 1\n")], &clean(3)),
                row("none of 25 is left out", &[("f.py", &many)], &stale(2, &each)),
                row("a file git does not track", &[("kept.py", "# AI-related: kept.py\n"), ("stray.py", "then:# AI-related: tools/gone.py\n")], &clean(2)),
                row("a worktree under the repository", &[("a.py", "# AI-related: tools/gone.py\n"), (".worktrees/lane/a.py", "then:# AI-related: tools/gone.py\n")], &stale(2, "a.py: tools/gone.py")),
                row("allowed by name, prefix and glob", &[("c.py", "# AI-related: some/allowed/path.py, gen-x.py, a/b.unit\n")], &clean(2)),
                row("a token that only contains an allowed one", &[("d.py", "# AI-related: prefix/some/allowed/path.py/suffix.py\n")], &stale(2, "d.py: prefix/some/allowed/path.py/suffix.py")),
                row("a link in .github", &[(".github/notes.md", "[x](../tools/gone.py)\n")], &stale(2, ".github/notes.md: ../tools/gone.py")),
                row("a link to a missing heading", &[("target.md", heading), ("doc.md", "[l](target.md#nonexistent-heading)\n")], &stale(3, "doc.md: target.md#nonexistent-heading")),
                row("a link to a heading", &[("target.md", heading), ("doc.md", "[l](target.md#real-heading)\n")], &clean(3)),
                row("a Rust header", &[("lib.rs", "// AI-related: nonexistent/missing.rs\n")], &stale(2, "lib.rs: nonexistent/missing.rs")),
                row("a TOML header", &[("config.toml", "# AI-related: nonexistent/missing.toml\n")], &stale(2, "config.toml: nonexistent/missing.toml")),
                row("a unit header", &[("app.service", "# AI-related: nonexistent/missing.service\n")], &stale(2, "app.service: nonexistent/missing.service")),
                row("a name outside ASCII", &[("\u{e9}.py", "# AI-related: tools/gone.py\n")], &stale(2, "\u{e9}.py: tools/gone.py")),
                row("a file and its settings", &[("lib.rs", "// AI-related: lib.rs [a] [b.c], lib.rs [a].key [d-e].f, lib.rs[a]\n")], &clean(2)),
                row("settings of a missing file", &[("lib.rs", "// AI-related: gone.toml [a] [b.c], gone.py [a].key\n")], &stale(2, "lib.rs: gone.toml\nlib.rs: gone.py")),
                row("a header in a string literal", &[("lib.rs", "    \"\\\n# AI-related: lib.rs, /{}, a.sh\\n{body}\"\n"), ("a.sh", "")], &clean(3)),
                row("a dead one there", &[("lib.rs", "    \"\\\n# AI-related: lib.rs, gone.sh\\n{body}\"\n")], &stale(2, "lib.rs: gone.sh")),
                row("links to programs", &[("a.py", "# AI-related: bin/tool, bin/other, bin/lost\n"), ("bin/tool", "link:../../bin/miosd"), ("bin/other", "link:../../bin/miosd"), ("bin/lost", "link:gone.py"), (PORTED, "(\"tool\", main)\n")], &stale(3, "a.py: bin/other\na.py: bin/lost")),
                row("one rename", &[("a.py", "# AI-related: old_module.py\n"), ("new_module.py", "was:old_module.py")], &stale(3, "a.py: old_module.py (renamed: new_module.py)")),
                row("two candidates", &[("a.py", "# AI-related: target.py\n"), ("dir_a/target.py", "# A\n"), ("dir_b/target.py", "# B\n")], &stale(4, "a.py: target.py (candidates: dir_a/target.py, dir_b/target.py)")),
                row("one tolerated break", &[(BASELINE_FILE, baseline), ("a.py", "# AI-related: tools/gone.py\n")], "clean: 1 stale reference(s) across 2 tracked file(s) (max allowed 1); the remainder is tolerated by the ceiling, not resolved"),
                row("another break at the same total", &[(BASELINE_FILE, baseline), ("a.py", "# AI-related: present.py\n"), ("present.py", "x = 1\n"), ("b.py", "# AI-related: tools/missing_b.py\n")], "1 new stale reference(s) not in baseline (usr/share/mios/reference/stale-refs-baseline.tsv):\nb.py: tools/missing_b.py"),
                row("a baseline that cannot be read", &[(BASELINE_FILE, "raw:\u{ff}\n"), ("a.py", "x = 1\n")], "cannot run: ROOT/usr/share/mios/reference/stale-refs-baseline.tsv: invalid utf-8..."),
                row("a tracked file that is gone", &[("a.py", "x = 1\n"), ("b.py", "gone:x = 1\n")], "1 tracked file(s) unreadable, so their references went unchecked\nb.py: No such file or directory (os error 2)"),
                row("a link target that cannot be read", &[("a.md", "[l](d.md#x)\n"), ("d.md/x", "")], "1 tracked file(s) unreadable, so their references went unchecked\nROOT/d.md: Is a directory (os error 21)"),
                row("nothing tracked", &[(".git/index", "gone:")], "cannot run: git ls-files listed no tracked file in ROOT..."),
                row("nothing to scan", &[(SSOT, "then:[docs]\n"), ("a.txt", "")], "cannot run: the tracked corpus is empty, so this check proved nothing"),
                row("no SSOT", &[(SSOT, "gone:"), ("a.py", "")], "cannot run: ROOT/usr/share/mios/mios.toml: No such file or directory (os error 2)"),
            ],
            |_, root| check(root),
        );
    }

    #[test]
    fn unresolved_headers_are_listed_by_file() {
        let clean = "clean: 0 unresolved AI header reference(s) across 3 tracked file(s)";
        every(
            &[(HEADERS, POLICY)],
            &[
                row(
                    "resolving headers",
                    HEADERS,
                    &[],
                    &[("a.py", "# AI-related: a.py\n"), ("b.sh", "true\n")],
                    clean,
                ),
                row(
                    "two that do not resolve",
                    HEADERS,
                    &[],
                    &[
                        ("a.py", "# AI-related: a.py, tools/gone.py\n"),
                        ("b.sh", "# AI-doc: tools/also-gone.sh\n"),
                    ],
                    "a.py\ttools/gone.py\nb.sh\ttools/also-gone.sh",
                ),
                row(
                    "not a checkout",
                    HEADERS,
                    &[],
                    &[(".git", "gone:")],
                    "cannot run: git ls-files failed in ROOT (exit 128)...",
                ),
            ],
            |name, root| {
                let report = headers(root);
                assert_eq!(report.check, name);
                report
            },
        );
    }
}
