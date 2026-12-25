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

/// `[namespace_census] allow_orphans = ["MIOS_X", ...]` in mios.toml:
/// deliberate degrade-open consumers (reader supplies its own default).
fn read_allow_orphans(toml: &Path) -> BTreeSet<String> {
    let text = fs::read_to_string(toml).unwrap_or_default();
    let mut allow = BTreeSet::new();
    let (mut in_sec, mut in_arr) = (false, false);
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && !in_arr {
            in_sec = t == "[namespace_census]";
            continue;
        }
        if !in_sec {
            continue;
        }
        if t.starts_with("allow_orphans") {
            in_arr = true;
        }
        if in_arr {
            let mut rest = t;
            while let Some(a) = rest.find('"') {
                let tail = &rest[a + 1..];
                if let Some(e) = tail.find('"') {
                    allow.insert(tail[..e].to_string());
                    rest = &tail[e + 1..];
                } else {
                    break;
                }
            }
            if t.contains(']') {
                in_arr = false;
            }
        }
    }
    allow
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
    let allow = read_allow_orphans(&root.join("usr/share/mios/mios.toml"));
    let mut new = 0;
    for (n, c) in &rows {
        if *c == "orphan-consumer" && !known.contains(n.as_str()) && !allow.contains(n) {
            eprintln!(
                "[namespace-census] ERROR: new orphan consumer {} -- read but never emitted by the resolver",
                n
            );
            new += 1;
        }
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
