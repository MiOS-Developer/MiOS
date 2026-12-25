// AI-hint: Asserts the tree has exactly one Rust layered-SSOT loader (mios-resolver); names any other layered loader or service-core ssot module.
// AI-related: tools/native/mios-resolver/src/tolerant.rs, tools/native/mios-resolver/src/layers.rs

use crate::Report;
use regex::Regex;
use std::path::{Path, PathBuf};

const CHECK: &str = "single-layered-loader";
const SCAN: [&str; 2] = ["tools", "src"];
const LOADER: &str = concat!("fn load_", "layered|pub mod ", r"ssot\b");

/// Every Rust source under `dir`; a directory that cannot be listed is an error.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == "target" || name == ".git" {
            continue;
        }
        if entry.file_type()?.is_dir() {
            walk(&entry.path(), out)?;
        } else if name.ends_with(".rs") {
            out.push(entry.path());
        }
    }
    Ok(())
}

fn scan(root: &Path) -> Result<(usize, Vec<String>), String> {
    let loader = Regex::new(LOADER).map_err(|e| e.to_string())?;
    let mut files = Vec::new();
    for top in SCAN {
        let before = files.len();
        walk(&root.join(top), &mut files).map_err(|e| format!("{top}/ could not be read: {e}"))?;
        if files.len() == before {
            return Err(format!(
                "{top}/ holds no Rust source, so it was not checked for a second loader"
            ));
        }
    }
    files.sort();
    let mut findings = Vec::new();
    for file in &files {
        let rel = file.strip_prefix(root).unwrap_or(file).display();
        let body = std::fs::read(file).map_err(|e| format!("{rel} could not be read: {e}"))?;
        for (i, line) in String::from_utf8_lossy(&body).lines().enumerate() {
            if loader.is_match(line) {
                findings.push(format!(
                    "{rel}:{}: second layered loader; load through mios-resolver",
                    i + 1
                ));
            }
        }
    }
    Ok((files.len(), findings))
}

pub fn check(root: &Path) -> Report {
    let (could_not_run, count, findings) = match scan(root) {
        Ok((count, findings)) => (None, count, findings),
        Err(why) => (Some(why), 0, Vec::new()),
    };
    let ok = could_not_run.is_none() && findings.is_empty();
    Report {
        check: CHECK.to_string(),
        ok,
        could_not_run,
        summary: if ok {
            format!("one layered loader across {count} Rust files")
        } else {
            format!("{} extra layered loader(s)", findings.len())
        },
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const FN: &str = concat!("pub fn load_", "layered(r: &Path) {}\n");
    const MOD: &str = concat!("pub mod ", "ssot");

    /// Each case adds files to a tree of one clean source under tools/ and one under src/.
    #[test]
    fn a_second_loader_is_named_and_an_unread_tree_is_not_clean() {
        struct Case(
            &'static str,
            fn(&Path),
            Result<Vec<&'static str>, &'static str>,
        );
        fn put(root: &Path, rel: &str, body: impl AsRef<[u8]>) {
            let path = root.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        const X1: &str =
            "tools/native/mios-gen/src/x.rs:1: second layered loader; load through mios-resolver";
        const Y2: &str = "src/y.rs:2: second layered loader; load through mios-resolver";
        let cases = [
            Case("one loader", |_| {}, Ok(vec![])),
            Case(
                "a loader function",
                |r| put(r, "tools/native/mios-gen/src/x.rs", FN),
                Ok(vec![X1]),
            ),
            Case(
                "an inline module",
                |r| put(r, "src/y.rs", format!("\n{MOD} {{}}\n")),
                Ok(vec![Y2]),
            ),
            Case(
                "a module in its own file",
                |r| put(r, "src/y.rs", format!("\n{MOD};\n")),
                Ok(vec![Y2]),
            ),
            Case(
                "a longer module name",
                |r| put(r, "src/y.rs", format!("{MOD}_lint;\n")),
                Ok(vec![]),
            ),
            Case(
                "both roots, in order",
                |r| {
                    put(r, "tools/native/mios-gen/src/x.rs", FN);
                    put(r, "src/y.rs", format!("\n{FN}"));
                },
                Ok(vec![Y2, X1]),
            ),
            Case(
                "a source that is not UTF-8",
                |r| put(r, "src/y.rs", [b"\xff\n", FN.as_bytes()].concat()),
                Ok(vec![Y2]),
            ),
            Case(
                "build output, git files and other languages",
                |r| {
                    put(r, "src/target/x.rs", FN);
                    put(r, "tools/.git/x.rs", FN);
                    put(r, "tools/x.py", FN);
                },
                Ok(vec![]),
            ),
            Case(
                "no tools directory",
                |r| fs::remove_dir_all(r.join("tools")).unwrap(),
                Err("tools/ could not be read"),
            ),
            Case(
                "no source under src",
                |r| fs::remove_file(r.join("src/a.rs")).unwrap(),
                Err("src/ holds no Rust source"),
            ),
            #[cfg(unix)]
            Case(
                "a source that cannot be read",
                |r| std::os::unix::fs::symlink("gone", r.join("src/y.rs")).unwrap(),
                Err("src/y.rs could not be read"),
            ),
        ];
        let mut bad = Vec::new();
        for Case(name, plant, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            put(dir.path(), "tools/a.rs", "fn a() {}\n");
            put(dir.path(), "src/a.rs", "fn a() {}\n");
            plant(dir.path());
            let got = check(dir.path());
            let as_wanted = match &want {
                Ok(findings) => {
                    got.could_not_run.is_none()
                        && got.findings == *findings
                        && got.ok == findings.is_empty()
                }
                Err(why) => !got.ok && got.could_not_run.as_ref().is_some_and(|w| w.contains(why)),
            };
            if !as_wanted {
                bad.push(format!(
                    "{name}: want {want:?}, got {:?} {:?}",
                    got.could_not_run, got.findings
                ));
            }
        }
        // The shipped tree: no second loader, and its readers go through the one there is.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let shipped = check(&root);
        if !shipped.ok {
            bad.push(format!(
                "shipped tree: {:?} {:?}",
                shipped.could_not_run, shipped.findings
            ));
        }
        for (rel, uses) in [
            ("tools/native/mios-gen/src/render.rs", "resolve_tolerant"),
            (
                "tools/native/mios-service-core/src/config.rs",
                "mios_resolver",
            ),
            ("tools/native/mios-resolver/src/lib.rs", "pub mod tolerant"),
        ] {
            if !fs::read_to_string(root.join(rel)).is_ok_and(|text| text.contains(uses)) {
                bad.push(format!("shipped tree: {rel} does not use {uses}"));
            }
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
