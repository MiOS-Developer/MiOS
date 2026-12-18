// AI-hint: Proptest differential gate: random valid mios.toml documents must resolve to the same MIOS_* set under mios-resolver, mios_toml.py and userenv.sh.
// AI-related: tools/resolver-differential-oracle.py, usr/lib/mios/userenv.sh, usr/lib/mios/mios_toml.py, automation/98-drift-checks.sh

use proptest::prelude::*;
use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..").canonicalize().unwrap()
}

/// Empty when the three resolvers agree, otherwise the oracle's disagreement report.
fn disagreement(doc: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mios.toml");
    std::fs::write(&path, doc).unwrap();
    let out = Command::new("python3")
        .arg(repo_root().join("tools/resolver-differential-oracle.py"))
        .arg(env!("CARGO_BIN_EXE_mios-resolver"))
        .arg(&path)
        .output()
        .expect("python3 must be available");
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    if !out.status.success() && text.is_empty() {
        text = format!("oracle failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    text
}

fn port() -> impl Strategy<Value = i64> {
    prop_oneof![Just(53i64), Just(1i64), Just(65535i64), 1i64..65536]
}
fn word() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]{0,7}"
}
fn hex() -> impl Strategy<Value = String> {
    "#[0-9a-f]{6}"
}
fn text() -> impl Strategy<Value = String> {
    prop_oneof![Just(String::new()), "[A-Za-z0-9 ._/:-]{1,16}"]
}

fn document() -> impl Strategy<Value = String> {
    let ports = (0i64..4, proptest::collection::btree_map(word(), port(), 0..4)).prop_map(|(id, m)| {
        let mut s = format!("[ports]\nstack_id = {id}\n");
        for (k, v) in m.iter().filter(|(k, _)| *k != "stack_id") {
            s += &format!("{k} = {v}\n");
        }
        s
    });
    let colors = proptest::collection::btree_map(word(), hex(), 0..4)
        .prop_map(|m| m.iter().fold("[colors]\n".to_string(), |s, (k, v)| s + &format!("{k} = \"{v}\"\n")));
    // Table order and short-vs-long engine spellings (MIOS_VLLM_* / MIOS_AI_VLLM_*) both vary.
    let engines = (
        proptest::option::of((text(), any::<bool>(), 0.1f64..1.0)),
        proptest::option::of((text(), 1i64..100000)),
    )
        .prop_map(|(v, g)| {
            let mut s = String::new();
            if let Some((name, flag, util)) = v {
                s += &format!("[ai.vllm]\nserved_name = \"{name}\"\nprefix_caching = {flag}\ngpu_util = {util:.2}\n");
            }
            if let Some((name, len)) = g {
                s += &format!("[ai.sglang]\nserved_name = \"{name}\"\nmax_model_len = {len}\n");
            }
            s
        });
    let sidecars = proptest::collection::btree_map(word(), (word(), word()), 0..3).prop_map(|m| {
        m.iter()
            .fold("[image.sidecars]\n".to_string(), |s, (k, (n, t))| s + &format!("{k} = \"{n}:{t}\"\n"))
    });
    let env = proptest::collection::btree_map("MIOS_X[A-Z0-9_]{1,8}", text(), 0..4)
        .prop_map(|m| m.iter().fold("[env]\n".to_string(), |s, (k, v)| s + &format!("{k} = \"{v}\"\n")));
    (ports, colors, engines, sidecars, env).prop_map(|(a, b, c, d, e)| [a, b, c, d, e].join("\n"))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(std::env::var("MIOS_DIFF_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(24)))]
    #[test]
    fn differential_three_resolvers_agree(doc in document()) {
        let report = disagreement(&doc);
        prop_assert!(report.is_empty(), "resolvers disagree:\n{report}");
    }
}

#[test]
fn differential_oracle_reports_a_planted_divergence() {
    // Negative control: a bash-only difference must be reported, not hidden.
    let doc = "[env]\nMIOS_XPLANT = \"a\"\n";
    assert!(disagreement(doc).is_empty());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mios.toml");
    std::fs::write(&path, doc).unwrap();
    let out = Command::new("python3")
        .arg(repo_root().join("tools/resolver-differential-oracle.py"))
        .arg(env!("CARGO_BIN_EXE_mios-resolver"))
        .arg(&path)
        .env("MIOS_ORACLE_PLANT", "1")
        .output()
        .unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stdout).contains("MIOS_PLANTED"));
}
