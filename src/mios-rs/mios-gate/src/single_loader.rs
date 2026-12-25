// AI-hint: Asserts the tree has exactly one Rust layered-SSOT loader (mios-resolver); names any other layered loader or service-core ssot module.
// AI-related: tools/native/mios-resolver/src/tolerant.rs, tools/native/mios-resolver/src/layers.rs

use crate::Report;
use std::path::Path;

const CHECK: &str = "single-layered-loader";
const SCAN: [&str; 2] = ["tools", "src"];
const NEEDLES: [&str; 3] = [
    concat!("fn load_", "layered"),
    concat!("pub mod ", "ssot {"),
    concat!("pub mod ", "ssot;"),
];

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for e in rd.flatten() {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        if name == "target" || name == ".git" {
            continue;
        }
        if p.is_dir() {
            walk(&p, out);
        } else if name.ends_with(".rs") {
            out.push(p);
        }
    }
}

pub fn check(root: &Path) -> Report {
    let mut files = Vec::new();
    for top in SCAN {
        walk(&root.join(top), &mut files);
    }
    files.sort();
    let mut findings = Vec::new();
    for f in &files {
        let Ok(body) = std::fs::read_to_string(f) else {
            continue;
        };
        for (i, line) in body.lines().enumerate() {
            if NEEDLES.iter().any(|n| line.contains(n)) {
                let rel = f.strip_prefix(root).unwrap_or(f).display();
                findings.push(format!(
                    "{rel}:{}: second layered loader; load through mios-resolver",
                    i + 1
                ));
            }
        }
    }
    let ok = findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run: None,
        summary: if ok {
            format!("one layered loader across {} Rust files", files.len())
        } else {
            format!("{} extra layered loader(s)", findings.len())
        },
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_loader_is_named() {
        let tmp = tempfile::tempdir().unwrap();
        for (path, line) in [
            ("tools/native/gen/src/clean.rs", "fn load_one() {}"),
            ("tools/target/built.rs", NEEDLES[0]),
            ("tools/notes.md", NEEDLES[0]),
            ("src/a/x.rs", NEEDLES[0]),
            ("src/b/x.rs", NEEDLES[1]),
            ("tools/native/gen/src/x.rs", NEEDLES[2]),
        ] {
            let path = tmp.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, format!("// one\n{line}\n")).unwrap();
        }
        let report = check(tmp.path());
        assert!(!report.ok);
        let named =
            |file: &str| format!("{file}:2: second layered loader; load through mios-resolver");
        let want = ["src/a/x.rs", "src/b/x.rs", "tools/native/gen/src/x.rs"].map(named);
        assert_eq!(report.findings, want);

        std::fs::remove_dir_all(tmp.path().join("src")).unwrap();
        std::fs::remove_file(tmp.path().join("tools/native/gen/src/x.rs")).unwrap();
        assert!(check(tmp.path()).ok);
    }
}
