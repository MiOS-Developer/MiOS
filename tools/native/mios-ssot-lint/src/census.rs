// AI-hint: namespace census -- referenced MIOS_* names vs resolver emissions (task_2070).
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::normalize;

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

// ---- namespace census (task_2070) -------------------------------------
// referenced MIOS_* names (generated list + live unit scan) vs resolver
// emissions (env-baseline). orphan-consumer = read but never emitted,
// dead-key = emitted but never read, live = both.

fn scan_unit_names(dir: &Path, out: &mut BTreeSet<String>) {
    let mut files = Vec::new();
    walk(dir, &mut files);
    for f in files {
        let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("");
        if !["service", "container", "timer", "socket", "path"].contains(&ext) {
            continue;
        }
        if let Ok(c) = fs::read_to_string(&f) {
            collect_mios_names(&normalize::ingest(&c), out);
        }
    }
}

fn collect_mios_names(text: &str, out: &mut BTreeSet<String>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i + 5 <= b.len() {
        let boundary = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        if boundary && &b[i..i + 5] == b"MIOS_" {
            let mut j = i + 5;
            while j < b.len()
                && (b[j].is_ascii_uppercase() || b[j].is_ascii_digit() || b[j] == b'_')
            {
                j += 1;
            }
            let name = &text[i..j];
            // a name ending in `_` is a prefix/glob fragment, not a key
            if j > i + 5 && !name.ends_with('_') {
                out.insert(name.to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
}

fn read_lines(path: &Path) -> BTreeSet<String> {
    normalize::ingest(&fs::read_to_string(path).unwrap_or_default())
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect()
}

/// The quoted strings of the array at the dotted `path` of mios.toml.
fn read_list(text: &str, path: &str) -> BTreeSet<String> {
    let (section, key) = path.rsplit_once('.').unwrap_or_default();
    let header = format!("[{section}]");
    let mut found = BTreeSet::new();
    let (mut in_sec, mut in_arr) = (false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && !in_arr {
            in_sec = t.split('#').next().unwrap_or("").trim() == header;
            continue;
        }
        if !in_sec || t.starts_with('#') {
            continue;
        }
        if t.strip_prefix(key)
            .is_some_and(|rest| rest.trim_start().starts_with('='))
        {
            in_arr = true;
        }
        if in_arr {
            // Even pieces lie outside the quotes: code, then a comment or the closing bracket.
            for (n, piece) in t.split('"').enumerate() {
                if n % 2 == 1 {
                    found.insert(piece.to_string());
                } else if let Some(end) = piece.find(['#', ']']) {
                    in_arr = piece.as_bytes()[end] != b']';
                    break;
                }
            }
        }
    }
    found
}

/// Files that define or list every name; nothing in them is a read.
const EMITTERS: [&str; 8] = [
    "usr/lib/mios/userenv.sh",
    "tools/lib/userenv.sh",
    "usr/libexec/mios/system-sync-env.sh",
    "automation/lib/globals.sh",
    "automation/lib/globals.ps1",
    "tools/render-globals.py",
    "tools/render-ports.py",
    "etc/profile.d/50-mios.sh",
];
/// Data and prose: they name variables but never read one.
const PROSE: [&str; 7] = [".md", ".txt", ".tsv", ".json", ".jsonl", ".html", ".frag"];

/// `*` globs, as [drift.var_closure].test_file_globs writes them.
fn globbed(glob: &str, name: &str) -> bool {
    match glob.split_once('*') {
        None => glob == name,
        Some((head, rest)) => name.strip_prefix(head).is_some_and(|tail| {
            (0..=tail.len())
                .filter(|at| tail.is_char_boundary(*at))
                .any(|at| globbed(rest, &tail[at..]))
        }),
    }
}

/// How one line uses the name at `at`: Some(true) sets it, Some(false) reads it,
/// None only mentions it in a comment.
fn use_of(path: &str, line: &str, at: usize, name: &str) -> Option<bool> {
    let (before, after) = (&line[..at], &line[at + name.len()..]);
    let code = line.trim_start();
    let rust = path.ends_with(".rs");
    let marker = if rust { "//" } else { "#" };
    let opener = before.trim_end();
    // A unit's comment and a verb's description are text in mios.toml.
    let prose = code.starts_with("comment_") || code.starts_with("description");
    if code.starts_with(marker)
        || ["#", "//", "/*", "--"].iter().any(|o| opener.ends_with(o))
        || before.contains(&format!(" {marker} "))
        || (path.ends_with("mios.toml") && prose)
    {
        return None;
    }
    if rust {
        // `.env("NAME", v)`, or `"NAME=v"` written to an environment file.
        return Some(
            opener.ends_with(".env(\"") || (before.ends_with('"') && after.starts_with('=')),
        );
    }
    let value = after.strip_prefix('+').unwrap_or(after);
    let assigned = !before.ends_with('{')
        && value.strip_prefix('=').is_some_and(|v| {
            // `A="${A:-x}"` and `A == x` are reads.
            !v.starts_with('=') && !v.contains(name)
        });
    let yaml = [".yml", ".yaml"].iter().any(|e| path.ends_with(e))
        && code.starts_with(name)
        && after.starts_with(':');
    let quoted = after
        .strip_prefix(['"', '\''])
        .is_some_and(|rest| rest.starts_with("] = ") || rest.starts_with(": "));
    Some(assigned || yaml || quoted)
}

/// The line before a Rust file's test module. A lone test item above it leaves the rest of the file program text.
fn test_module(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    (0..lines.len()).find(|&at| {
        (lines[at] == "#[cfg(test)]" || lines[at].starts_with("#[cfg(all(test,"))
            && lines[at + 1..]
                .iter()
                .find(|line| line.ends_with(['{', ';']))
                .is_some_and(|item| item.contains("mod ") && item.ends_with('{'))
    })
}

/// `orphans` without the names some file sets itself and the names only tests or
/// comments mention. Without a git listing every name stays.
fn read_and_never_set(root: &Path, ssot: &str, orphans: &[&str]) -> BTreeSet<String> {
    let all: BTreeSet<String> = orphans.iter().map(|n| n.to_string()).collect();
    let mut grep = std::process::Command::new("git");
    grep.arg("-C").arg(root);
    grep.args([
        "grep",
        "-I",
        "-z",
        "-n",
        "--no-color",
        "-F",
        "MIOS_",
        "--",
        ".",
    ]);
    grep.args(EMITTERS.iter().map(|path| format!(":!{path}")));
    grep.args(PROSE.iter().map(|end| format!(":!*{end}")));
    let Ok(out) = grep.output() else { return all };
    if !matches!(out.status.code(), Some(0 | 1)) {
        return all;
    }
    let dirs = read_list(ssot, "drift.var_closure.test_dirs");
    let globs = read_list(ssot, "drift.var_closure.test_file_globs");
    let (mut named, mut read, mut set) = (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    // Rust keeps its unit tests at the end of the file.
    let (mut file, mut in_tests) = (String::new(), None);
    for row in String::from_utf8_lossy(&out.stdout).lines() {
        let mut parts = row.splitn(3, '\0');
        let (Some(path), Some(number), Some(line)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (dir, base) = path.rsplit_once('/').unwrap_or(("", path));
        let mut test = dir.split('/').any(|part| dirs.contains(part))
            || globs.iter().any(|glob| globbed(glob, base));
        if file != path {
            file = path.to_string();
            in_tests = if path.ends_with(".rs") {
                let text = fs::read_to_string(root.join(path)).unwrap_or_default();
                test_module(&text)
            } else {
                None
            };
        }
        test |= in_tests.is_some_and(|first| number.parse().is_ok_and(|n: usize| n > first));
        for (at, _) in line.match_indices("MIOS_") {
            let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
            let end = line[at..]
                .find(|c| !word(c))
                .map_or(line.len(), |len| at + len);
            // `MIOS_PORTS_` and its like are prefixes: they stand for a family, not for a name.
            let name = line[at..end].trim_end_matches('_');
            if line[..at].ends_with(word) || !all.contains(name) {
                continue;
            }
            named.insert(name.to_string());
            let prefix = at + name.len() < end;
            match use_of(path, line, at, name).filter(|_| !test && !prefix) {
                Some(true) => set.insert(name.to_string()),
                Some(false) => read.insert(name.to_string()),
                None => false,
            };
        }
    }
    let excused = |n: &String| set.contains(n) || (named.contains(n) && !read.contains(n));
    all.into_iter().filter(|n| !excused(n)).collect()
}

fn census_rows(root: &Path) -> Vec<(String, &'static str)> {
    let mut refs = read_lines(&root.join("usr/share/mios/referenced_names.txt"));
    for d in [
        "usr/lib/systemd",
        "etc/systemd",
        "usr/share/containers/systemd",
    ] {
        scan_unit_names(&root.join(d), &mut refs);
    }
    let resolved: BTreeSet<String> =
        read_lines(&root.join("usr/share/mios/reference/env-baseline.txt"))
            .iter()
            .filter_map(|l| l.split('=').next().map(|k| k.trim().to_string()))
            .collect();
    let mut rows = Vec::new();
    for n in refs.union(&resolved) {
        let class = match (refs.contains(n), resolved.contains(n)) {
            (true, true) => "live",
            (true, false) => "orphan-consumer",
            _ => "dead-key",
        };
        rows.push((n.clone(), class));
    }
    rows
}

pub fn census_main(root: &Path, args: &[String]) -> i32 {
    let rows = census_rows(root);
    let mut write: Option<PathBuf> = None;
    let mut check: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--write" => write = it.next().map(PathBuf::from),
            "--check" => check = it.next().map(PathBuf::from),
            _ => {
                eprintln!("[namespace-census] unknown argument: {}", a);
                return 2;
            }
        }
    }
    if let Some(w) = &write {
        let mut out = String::from("name\tclass\n");
        for (n, c) in &rows {
            out.push_str(&format!("{}\t{}\n", n, c));
        }
        if let Err(e) = fs::write(w, out) {
            eprintln!("[namespace-census] cannot write {}: {}", w.display(), e);
            return 2;
        }
    }
    let count = |c: &str| rows.iter().filter(|r| r.1 == c).count();
    println!(
        "[namespace-census] live={} orphan-consumer={} dead-key={}",
        count("live"),
        count("orphan-consumer"),
        count("dead-key")
    );
    let Some(base) = check else { return 0 };
    let Ok(base_txt) = fs::read_to_string(&base) else {
        eprintln!(
            "[namespace-census] FAIL: baseline census {} missing (run: mios-ssot-lint census --write {})",
            base.display(),
            base.display()
        );
        return 1;
    };
    // Normalization assertion: the committed census and its inputs must be
    // LF / BOM-free / newline-terminated, or the byte-exact gates false-drift.
    let mut bad = 0;
    for (label, p) in [
        ("baseline census", base.clone()),
        (
            "env-baseline",
            root.join("usr/share/mios/reference/env-baseline.txt"),
        ),
        (
            "referenced names",
            root.join("usr/share/mios/referenced_names.txt"),
        ),
    ] {
        if let Ok(t) = fs::read_to_string(&p) {
            for d in normalize::defects(&t) {
                eprintln!(
                    "[namespace-census] ERROR: {} {} has {} (pin eol=lf in .gitattributes)",
                    label,
                    p.display(),
                    d
                );
                bad += 1;
            }
        }
    }
    if bad > 0 {
        eprintln!("[namespace-census] FAIL: {} normalization defect(s)", bad);
        return 1;
    }
    let base_txt = normalize::ingest(&base_txt);
    let known: BTreeSet<&str> = base_txt
        .lines()
        .filter_map(|l| {
            let mut p = l.split('\t');
            let n = p.next()?;
            (p.next()? == "orphan-consumer").then_some(n)
        })
        .collect();
    let ssot = fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap_or_default();
    let mut allow = read_list(&ssot, "namespace_census.allow_orphans");
    allow.extend(read_list(&ssot, "generation.walk.emit_exempt.names"));
    let orphans: Vec<&str> = rows
        .iter()
        .filter(|(n, c)| *c == "orphan-consumer" && !known.contains(n.as_str()))
        .map(|(n, _)| n.as_str())
        .collect();
    let orphans = read_and_never_set(root, &ssot, &orphans);
    let mut new = 0;
    for n in orphans.difference(&allow) {
        eprintln!(
            "[namespace-census] ERROR: new orphan consumer {} -- read but never emitted by the resolver",
            n
        );
        new += 1;
    }
    if new > 0 {
        eprintln!(
            "[namespace-census] FAIL: {} new orphan(s); emit them from mios.toml or list in [namespace_census].allow_orphans",
            new
        );
        return 1;
    }
    println!("[namespace-census] PASS: no new orphan consumers");
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_collect_mios_names() {
        let mut o = BTreeSet::new();
        collect_mios_names("A=${MIOS_FOO_BAR:-1} XMIOS_NO MIOS_PFX_ MIOS_Z9", &mut o);
        assert!(o.contains("MIOS_FOO_BAR") && o.contains("MIOS_Z9"));
        assert_eq!(o.len(), 2);
    }
}
