// AI-hint: Opt-in proptest differential harness -- generated corpora are linted by the frozen Python oracle and by this crate's binary, and the (path, line, class) violation sets must be identical; proptest shrinks any divergence to a minimal file.
// AI-related: tests/test_hardcode_lint_parity.py (frozen oracle source), tools/native/mios-hardcode-lint/src/main.rs, usr/share/mios/mios.toml [security.nohc_allowlist]
// AI-doc: tests/test-task-2105-prove-python-rust-hardcode.py
#![cfg(feature = "difftest")]

use proptest::prelude::*;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const EXTS: [&str; 5] = ["py", "sh", "ps1", "service", "container"];

/// Lines are limited to shapes both linters can be asked about; a corpus
/// stays far below the oracle's 60-line print cap so sets compare whole.
const FRAGMENTS: [&str; 20] = [
    "Environment=PORT=${MIOS_PORT:-8080}",
    "ExecStart=/usr/bin/x --port 8080",
    "ListenStream=0.0.0.0:9090",
    "bind = \"10.1.2.3:8443\"",
    "host=192.168.7.7",
    "host=100.64.1.9",
    "host=127.0.0.1",
    "host=198.51.100.99",
    "url = \"http://localhost:9999\"",
    "port = [8080]",
    "x = 3 + 8080",
    "# deprecated on 2026-03-30",
    "# plain comment",
    "s = \"note 2026-10-06 here\"",
    "s = \"2026-10-06\"",
    "echo hello",
    "y = 1",
    "ip=\"${MIOS_IP:-203.0.113.5}\"",
    "# GENERATED DO NOT EDIT",
    "",
];

const ALLOW_FILES: [&str; 4] = ["f0\\.py$", "f1\\.sh$", ".*\\.service$", "nomatch$"];
const ALLOW_PATTERNS: [&str; 3] = ["9090", "localhost", "203\\.0\\.113"];

#[derive(Debug, Clone)]
struct Case {
    files: Vec<(usize, Vec<usize>, u8)>, // ext index, fragment indexes, header permutation
    exempt_files: Vec<usize>,
    exempt_patterns: Vec<usize>,
}

fn case_strategy() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(
            (
                0..EXTS.len(),
                prop::collection::vec(0..FRAGMENTS.len(), 0..6),
                0u8..4,
            ),
            1..5,
        ),
        prop::collection::vec(0..ALLOW_FILES.len(), 0..3),
        prop::collection::vec(0..ALLOW_PATTERNS.len(), 0..3),
    )
        .prop_map(|(files, exempt_files, exempt_patterns)| Case {
            files,
            exempt_files,
            exempt_patterns,
        })
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(3)
        .expect("crate sits three levels below the repository root")
        .to_path_buf()
}

/// Writes the frozen oracle (test data owned by the parity suite) once.
fn oracle_script() -> &'static PathBuf {
    static S: OnceLock<PathBuf> = OnceLock::new();
    S.get_or_init(|| {
        let root = repo_root();
        let out = std::env::temp_dir().join(format!("mios-difftest-oracle-{}.py", std::process::id()));
        let driver = "import importlib.util as u,sys\n\
            s=u.spec_from_file_location('p',sys.argv[1]);m=u.module_from_spec(s);s.loader.exec_module(m)\n\
            open(sys.argv[2],'w').write(m.oracle_command(['x'])[2])\n";
        let st = Command::new("python3")
            .args(["-I", "-c", driver])
            .arg(root.join("tests/test_hardcode_lint_parity.py"))
            .arg(&out)
            .status()
            .expect("python3 is required for the oracle");
        assert!(st.success(), "could not extract the frozen oracle");
        out
    })
}

fn materialise(case: &Case, dir: &Path) {
    let toml_dir = dir.join("usr/share/mios");
    std::fs::create_dir_all(&toml_dir).unwrap();
    let list = |v: &[usize], t: &[&str]| {
        v.iter()
            .map(|i| format!("'{}'", t[*i]))
            .collect::<Vec<_>>()
            .join(", ")
    };
    std::fs::write(
        toml_dir.join("mios.toml"),
        format!(
            "[security.nohc_allowlist]\nexempt_files = [{}]\nexempt_patterns = [{}]\n",
            list(&case.exempt_files, &ALLOW_FILES),
            list(&case.exempt_patterns, &ALLOW_PATTERNS)
        ),
    )
    .unwrap();
    for (n, (ext, frags, hdr)) in case.files.iter().enumerate() {
        let mut body: Vec<u8> = Vec::new();
        let lines: Vec<&str> = frags.iter().map(|i| FRAGMENTS[*i]).collect();
        match hdr {
            1 => body.extend_from_slice(b"#!/usr/bin/env bash\n"),
            2 => body.extend_from_slice(b"\xef\xbb\xbf"),
            3 => body.extend_from_slice(b"# AI-hint: x\n#!/bin/sh\n"),
            _ => {}
        }
        body.extend_from_slice(lines.join("\n").as_bytes());
        body.push(b'\n');
        std::fs::write(dir.join(format!("f{n}.{}", EXTS[*ext])), body).unwrap();
    }
}

/// Parses `    <path>:<line>: <CLASS>: <detail>` stderr rows into (rel path, line, class).
fn violations(stderr: &str, root: &Path) -> BTreeSet<(String, u32, String)> {
    let prefix = format!("{}/", root.display());
    stderr
        .lines()
        .filter_map(|l| {
            let l = l.trim_start().strip_prefix(&prefix)?;
            let (path, rest) = l.split_once(':')?;
            let (line, msg) = rest.split_once(':')?;
            let class = msg.trim_start().split(':').next()?.trim().to_string();
            Some((path.to_string(), line.trim().parse().ok()?, class))
        })
        .collect()
}

/// Classes the native lint added after the oracle was frozen (a deliberate,
/// documented superset). They are excluded from the set comparison; a case
/// that emits one also skips the exit-code comparison, since it alone can
/// turn a clean oracle verdict into a failure.
const NATIVE_ONLY_CLASSES: [&str; 1] = ["HARDCODED-TAILNET-IP"];

fn rust_bin() -> String {
    // MIOS_HARDCODE_LINT_BIN lets a reviewer point the harness at a doctored
    // binary to prove a regression is caught and shrunk.
    std::env::var("MIOS_HARDCODE_LINT_BIN")
        .unwrap_or_else(|_| env!("CARGO_BIN_EXE_mios-hardcode-lint").to_string())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn python_and_rust_violation_sets_match(case in case_strategy()) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        materialise(&case, &root);
        let py = Command::new("python3").arg(oracle_script()).arg(&root).output().unwrap();
        let rs = Command::new(rust_bin()).arg(&root).output().unwrap();
        let a = violations(&String::from_utf8_lossy(&py.stderr), &root);
        let mut b = violations(&String::from_utf8_lossy(&rs.stderr), &root);
        let before = b.len();
        b.retain(|(_, _, c)| !NATIVE_ONLY_CLASSES.contains(&c.as_str()));
        if b.len() == before {
            prop_assert_eq!(py.status.code(), rs.status.code(), "exit codes differ");
        }
        prop_assert_eq!(a, b, "violation sets differ (python left, rust right)");
    }
}
