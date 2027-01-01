// AI-hint: Golden master of the full automation/98-drift-checks.sh output over a frozen (empty) root, so each check ported to `miosd drift-check` must leave the path-normalized output byte-identical (task_2167).
// AI-related: automation/98-drift-checks.sh, src/mios-rs/miosd/src/drift/mod.rs, src/mios-rs/miosd/tests/golden/drift-checks-empty-root.txt, tests/test-task-2167-capture-goldenfile-master-full.py
//
// Review flow (the goldenfile crate's, without the dependency): a mismatch fails
// with a diff hint; an intentional wording change is `UPDATE_GOLDENFILES=1 cargo
// test -p miosd --test golden_drift`, then the golden diff is reviewed in the PR.
// The gate runs the repo's own programs: build them all first (MIOS_NATIVE_BIN_DIR may name
// their directory), or the output lists each as not built.

use std::path::{Path, PathBuf};
use std::process::Command;

const GOLDEN: &str = "tests/golden/drift-checks-empty-root.txt";

fn repo_root() -> PathBuf {
    // src/mios-rs/miosd -> repo root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("repo root above the crate")
        .to_path_buf()
}

/// Name a built `mios*` program without the directory this machine built it in.
fn without_program_dirs(line: &str) -> String {
    let word = |word: &str| match word.rsplit_once('/') {
        Some((dir, name))
            if dir.starts_with('/') && name.starts_with("mios") && Path::new(word).is_file() =>
        {
            format!("<BIN>/{name}")
        }
        _ => word.to_owned(),
    };
    line.split(' ').map(word).collect::<Vec<_>>().join(" ")
}

/// Drop `: line N:` (it moves with every edit to the script) and replace the
/// two machine-specific paths with stable tokens.
fn normalize(raw: &str, root: &Path, script: &Path) -> String {
    let mut text = raw.replace("\r\n", "\n");
    text = text.replace(&script.display().to_string(), "<SCRIPT>");
    text = text.replace(&root.display().to_string(), "<ROOT>");
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let mut l = line.to_string();
        if let Some(i) = l.find(": line ") {
            let rest = &l[i + 7..];
            let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
            if digits > 0 && rest[digits..].starts_with(':') {
                l = format!("{}:{}", &l[..i], &rest[digits + 1..]);
            }
        }
        out.push_str(&without_program_dirs(&l));
        out.push('\n');
    }
    out
}

fn capture() -> String {
    let repo = repo_root();
    let script = repo.join("automation/98-drift-checks.sh");
    let scratch = tempfile::tempdir().expect("scratch root");
    let root = scratch
        .path()
        .canonicalize()
        .expect("canonical scratch root");
    let out = Command::new("bash")
        .arg(&script)
        .env("MIOS_DRIFT_CHECK_ROOT", &root)
        .env("MIOS_MIOSD_BIN", env!("CARGO_BIN_EXE_miosd"))
        .env_remove("MIOS_TOML_ROOT")
        .env_remove("MIOS_DRIFT_CHECK_SOFT")
        .env("LC_ALL", "C")
        .current_dir(&root)
        .output()
        .expect("run 98-drift-checks.sh");
    // The script writes violations to stderr and headers to stdout; the
    // pair is captured separately and joined stdout-then-stderr so the
    // golden does not depend on pipe interleaving.
    let mut body = normalize(&String::from_utf8_lossy(&out.stdout), &root, &script);
    body.push_str("---- stderr ----\n");
    body.push_str(&normalize(
        &String::from_utf8_lossy(&out.stderr),
        &root,
        &script,
    ));
    body.push_str(&format!(
        "---- exit {} ----\n",
        out.status.code().unwrap_or(-1)
    ));
    body
}

#[test]
fn drift_gate_output_matches_golden_master() {
    let golden = Path::new(env!("CARGO_MANIFEST_DIR")).join(GOLDEN);
    let actual = capture();
    if std::env::var_os("UPDATE_GOLDENFILES").is_some() {
        std::fs::write(&golden, &actual).expect("update golden");
        return;
    }
    let want = std::fs::read_to_string(&golden)
        .unwrap_or_else(|e| panic!("golden master {} unreadable: {e}", golden.display()));
    if want != actual {
        let a: Vec<&str> = actual.lines().collect();
        let w: Vec<&str> = want.lines().collect();
        let first = (0..a.len().max(w.len()))
            .find(|&i| a.get(i) != w.get(i))
            .unwrap_or(0);
        panic!(
            "98-drift-checks.sh output drifted from the golden master at line {}:\n  golden: {:?}\n  actual: {:?}\n\
             (golden {} lines, actual {} lines). Review, then UPDATE_GOLDENFILES=1 to accept.",
            first + 1,
            w.get(first),
            a.get(first),
            w.len(),
            a.len()
        );
    }
}

#[test]
fn normalize_strips_line_numbers_and_paths() {
    let root = Path::new("/r/fx");
    let script = Path::new("/r/automation/98-drift-checks.sh");
    let raw = "/r/automation/98-drift-checks.sh: line 1728: /r/fx/VERSION: No such file\n";
    assert_eq!(
        normalize(raw, root, script),
        "<SCRIPT>: <ROOT>/VERSION: No such file\n"
    );
    let program = env!("CARGO_BIN_EXE_miosd");
    let built = format!("rebuild with {program} and /no/such/miosd\n");
    assert_eq!(
        normalize(&built, root, script),
        "rebuild with <BIN>/miosd and /no/such/miosd\n"
    );
    // a dropped or reworded line must change the result
    assert_ne!(
        normalize("a\nb\n", root, script),
        normalize("a\n", root, script)
    );
}
