// AI-hint: Asserts the tree has exactly one Rust layered-SSOT loader (mios-resolver); names any other layered loader or service-core ssot module.
// AI-related: tools/native/mios-resolver/src/tolerant.rs, tools/native/mios-resolver/src/layers.rs, tests/test-task-3627-m8-u1-layered-ssot.py

use crate::Report;
use std::path::Path;

const CHECK: &str = "single-layered-loader";
const SCAN: [&str; 2] = ["tools", "src"];
const NEEDLES: [&str; 2] = [concat!("fn load_", "layered"), concat!("pub mod ", "ssot {")];

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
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
        let Ok(body) = std::fs::read_to_string(f) else { continue };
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
