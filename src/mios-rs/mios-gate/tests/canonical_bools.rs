// AI-hint: Table tests for mios-gate's canonical-bools check over fixture trees.
// AI-related: src/mios-rs/mios-gate/src/canonical_bools.rs, automation/98-drift-checks.sh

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

#[test]
fn every_verb_field_that_means_true_or_false_is_a_bool() {
    // Name, the SSOT (empty: no file), exit code, findings or summary text.
    let rows: &[(&str, &str, i32, &[&str])] = &[
        (
            "real bools",
            "[verbs.deploy]\nhidden = true\nsensitive = false\n[verbs.deploy.params.force]\nrequired = false\ntype = \"boolean\"\ndefault = true\n",
            0,
            &["1 verb(s) carry canonical bool literals in [verbs.*]"],
        ),
        (
            "a quoted hidden",
            "[verbs.legacy]\nhidden = \"yes\"\n",
            1,
            &["non-canonical hidden value in verb 'legacy': 'yes' (must be true/false)"],
        ),
        (
            "a numeric sensitive",
            "[verbs.legacy]\nsensitive = 1\n",
            1,
            &["non-canonical sensitive value in verb 'legacy': 1 (must be true/false)"],
        ),
        (
            "a quoted required",
            "[verbs.build.params.tag]\nrequired = \"true\"\n",
            1,
            &["non-canonical required value in verb 'build' param 'tag': 'true' (must be true/false)"],
        ),
        (
            "a quoted default of a boolean",
            "[verbs.scan.params.deep]\ntype = \"boolean\"\ndefault = \"1\"\n",
            1,
            &["non-canonical default boolean value in verb 'scan' param 'deep': '1' (must be true/false)"],
        ),
        ("a default of a string", "[verbs.pull.params.ref]\ntype = \"string\"\ndefault = \"latest\"\n", 0, &[]),
        ("the defaults table is no verb", "[verbs._defaults]\nhidden = \"no\"\n[verbs.a]\n", 0, &["1 verb(s)"]),
        ("a verb that is no table", "[verbs]\na = 1\n", 1, &["verb 'a' is not a table, so its fields were not read"]),
        (
            "params that are no table",
            "[verbs.a]\nparams = \"x\"\n",
            1,
            &["params of verb 'a' is not a table, so its fields were not read"],
        ),
        (
            "a param that is no table",
            "[verbs.a.params]\nb = 1\n",
            1,
            &["param 'b' of verb 'a' is not a table, so its fields were not read"],
        ),
        (
            "no verbs",
            "[other]\nk = 1\n",
            1,
            &["mios.toml declares no [verbs.*] table, so nothing was compared"],
        ),
        (
            "no SSOT",
            "",
            1,
            &["a required SSOT file is missing (ROOT/usr/share/mios/mios.toml), so nothing was compared"],
        ),
    ];
    let mut bad = Vec::new();
    for (name, ssot, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        if !ssot.is_empty() {
            put(dir.path(), SSOT, ssot);
        }
        judge(
            &mut bad,
            name,
            gate(dir.path(), "canonical-bools"),
            *code,
            want,
        );
    }
    let dir = tempfile::tempdir().unwrap();
    put(dir.path(), SSOT, "[[[");
    let got = gate(dir.path(), "canonical-bools");
    if got.0 != 1 || got.1.len() != 1 || !got.1[0].starts_with("mios.toml does not parse: ") {
        bad.push(format!("an SSOT that does not parse: {got:?}"));
    }
    judge(
        &mut bad,
        "shipped tree",
        gate(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../..")),
            "canonical-bools",
        ),
        0,
        &[],
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
