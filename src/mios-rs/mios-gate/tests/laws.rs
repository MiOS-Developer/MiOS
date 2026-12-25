// AI-hint: Table tests for mios-gate's law-enforcers check over fixture trees: a comment is never an enforcer.
// AI-related: src/mios-rs/mios-gate/src/laws.rs, usr/share/mios/mios.toml, automation/99-postcheck.sh

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";

fn put(dir: &Path, rel: &str, body: impl AsRef<[u8]>) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Runs the check and returns its exit code, findings and summary; the tree's path reads ROOT.
fn gate(dir: &Path, check: &str) -> (i32, Vec<String>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-gate"))
        .args([check, "--format", "json", "--root"])
        .arg(dir)
        .env_remove("MIOS_TOML")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace(&*dir.to_string_lossy(), "ROOT");
    let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let code = out.status.code().unwrap_or(-1);
    let status = ["clean", "violations", "could_not_run"].get(code as usize);
    let listed = report["findings"].as_array().into_iter().flatten();
    let mut findings: Vec<String> = listed
        .map(|f| f.as_str().unwrap_or("not a string").to_string())
        .collect();
    if report["check"] != check || report["status"].as_str() != status.copied() {
        findings.push(format!("no {check} report for exit {code}: {text:?}"));
    }
    let summary = report["summary"].as_str().unwrap_or_default();
    (code, findings, summary.to_string())
}

/// Exit 1 wants exactly these findings; exit 0 and 2 want no finding and a summary holding each text.
fn judge(
    bad: &mut Vec<String>,
    name: &str,
    got: (i32, Vec<String>, String),
    code: i32,
    want: &[&str],
) {
    let as_wanted = got.0 == code
        && if code == 1 {
            got.1 == want
        } else {
            got.1.is_empty() && want.iter().all(|w| got.2.contains(w))
        };
    if !as_wanted {
        bad.push(format!("{name}: want exit {code} {want:?}, got {got:#?}"));
    }
}

const DRIFT_SH: &str = "automation/98-drift-checks.sh";
const POST_SH: &str = "automation/99-postcheck.sh";
const DRIFT: &str =
    "#!/usr/bin/env bash\ncheck_a() {\n    true\n}\ncheck_b ()\n{\n    check_called\n}\n";
const POST: &str = "#!/usr/bin/env bash\ndie \"SLUG-ONE: broke\"\nexit 0\n";

#[test]
fn every_enforcer_a_law_names_is_live() {
    const ALIBI: &str = "Law 1 (A) -> 99-postcheck.sh:item17 does not appear in executable text in automation/99-postcheck.sh -- it appears only in a comment or after the file's `exit 0`";
    const NONE: &str = "Law 1 (A) declares no enforced_by";
    // Name, the enforced_by of each law, the change to the tree, exit code, findings or summary text.
    type Row = (
        &'static str,
        &'static [&'static str],
        fn(&Path),
        i32,
        &'static [&'static str],
    );
    let rows: &[Row] = &[
        (
            "live on both sides",
            &["98-drift-checks.sh:check_a", "99-postcheck.sh:SLUG-ONE"],
            |_| {},
            0,
            &["2 law(s): 1 drift-check function(s), 1 postcheck marker(s) in executable text, 0 declared process-enforced"],
        ),
        ("a marker only in a comment after exit", &["99-postcheck.sh:item17"], |d| put(d, POST_SH, "true\nexit 0\n\n# References for laws: item17\n"), 1, &[ALIBI]),
        ("a marker only in code after exit", &["99-postcheck.sh:item17"], |d| put(d, POST_SH, "true\nexit 0\nitem17\n"), 1, &[ALIBI]),
        ("a marker only in a comment before exit", &["99-postcheck.sh:item17"], |d| put(d, POST_SH, "# item17 is handled below\ntrue\nexit 0\n"), 1, &[ALIBI]),
        ("a marker only in an indented comment", &["99-postcheck.sh:item17"], |d| put(d, POST_SH, "a=1\n  # item17\nb=2\nexit 0\n"), 1, &[ALIBI]),
        ("an indented exit ends a branch, not the file", &["99-postcheck.sh:item17"], |d| put(d, POST_SH, "if x; then\n    exit 0\nfi\nitem17\nexit 0\n"), 0, &["1 postcheck marker(s)"]),
        ("code around a comment is still read", &["99-postcheck.sh:a=1,b=2"], |d| put(d, POST_SH, "a=1\n# c\nb=2\nexit 0\n"), 0, &["2 postcheck marker(s)"]),
        (
            "a marker that is nowhere",
            &["99-postcheck.sh:NOWHERE"],
            |_| {},
            1,
            &["Law 1 (A) -> 99-postcheck.sh:NOWHERE does not appear in executable text in automation/99-postcheck.sh"],
        ),
        ("a second enforcer inherits its file", &["98-drift-checks.sh:check_a,check_b"], |_| {}, 0, &["2 drift-check function(s)"]),
        (
            "a second enforcer that is not defined",
            &["98-drift-checks.sh:check_a,check_missing"],
            |_| {},
            1,
            &["Law 1 (A) -> 98-drift-checks.sh:check_missing is not defined in automation/98-drift-checks.sh"],
        ),
        (
            "a call is not a definition",
            &["98-drift-checks.sh:check_called"],
            |_| {},
            1,
            &["Law 1 (A) -> 98-drift-checks.sh:check_called is not defined in automation/98-drift-checks.sh"],
        ),
        ("a declared process", &["process:AGENTS.md in both repos"], |_| {}, 0, &["1 declared process-enforced"]),
        (
            "an unknown kind",
            &["somewhere-else.sh:check_a"],
            |_| {},
            1,
            &["Law 1 (A) -> enforcer kind 'somewhere-else.sh' is not one this check can verify; use 98-drift-checks.sh, 99-postcheck.sh, or process"],
        ),
        ("no enforcer", &[""], |_| {}, 1, &[NONE]),
        ("only commas", &[" , "], |_| {}, 1, &[NONE]),
        ("a file without a name", &["98-drift-checks.sh:"], |_| {}, 1, &["Law 1 (A) -> '98-drift-checks.sh:' names no enforcer"]),
        ("a name without a file", &["check_a"], |_| {}, 1, &["Law 1 (A) -> 'check_a' names no file and follows no target that did"]),
        ("no laws", &[], |_| {}, 2, &["so nothing was checked"]),
        ("no postcheck", &["98-drift-checks.sh:check_a"], |d| fs::remove_file(d.join(POST_SH)).unwrap(), 2, &["automation/99-postcheck.sh could not be read"]),
        ("no drift script", &["process:x"], |d| fs::remove_file(d.join(DRIFT_SH)).unwrap(), 2, &["automation/98-drift-checks.sh could not be read"]),
        ("no SSOT", &["process:x"], |d| fs::remove_file(d.join(SSOT)).unwrap(), 2, &["usr/share/mios/mios.toml could not be read"]),
        ("an SSOT that does not parse", &["process:x"], |d| put(d, SSOT, "[[["), 2, &["usr/share/mios/mios.toml did not parse"]),
    ];
    let mut bad = Vec::new();
    for (name, laws, plant, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        put(dir.path(), DRIFT_SH, DRIFT);
        put(dir.path(), POST_SH, POST);
        let list: String = laws
            .iter()
            .zip(1..)
            .map(|(by, id)| format!("  {{ id = {id}, slug = \"A\", enforced_by = \"{by}\" }},\n"))
            .collect();
        put(dir.path(), SSOT, format!("[laws]\nlaws = [\n{list}]\n"));
        plant(dir.path());
        judge(
            &mut bad,
            name,
            gate(dir.path(), "law-enforcers"),
            *code,
            want,
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
