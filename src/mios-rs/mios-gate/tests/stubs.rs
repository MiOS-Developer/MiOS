// AI-hint: Table tests for mios-gate's drift-stubs check: a Check that never reads the tree must not claim a verdict.
// AI-related: src/mios-rs/mios-gate/src/stubs.rs, src/mios-rs/miosd/src/drift/, usr/share/mios/mios.toml

use std::fs;
use std::path::Path;
use std::process::Command;

const SSOT: &str = "usr/share/mios/mios.toml";

fn put(dir: &Path, rel: &str, body: impl AsRef<[u8]>) {
    let path = dir.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// Replaces text that must be there, so a plant that lands nowhere fails.
fn edit(dir: &Path, rel: &str, from: &str, to: &str) {
    let text = fs::read_to_string(dir.join(rel)).unwrap();
    assert!(text.contains(from), "{rel} does not hold {from}");
    put(dir, rel, text.replacen(from, to, 1));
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

const DRIFT: &str = "src/mios-rs/miosd/src/drift";
const STUB: &str = "Verdict::Skip(\"NOT IMPLEMENTED: probe\".to_string())";
const LIAR: &str = "Verdict::Pass(\"probe verified\".to_string())";
const REAL: &str = "let _ = fs::read_to_string(ctx.root.join(\"x\"));\n        Verdict::Pass(\"probe verified\".to_string())";
/// Hands ctx to a helper that does the reading.
const DELEGATES: &str = "super::regen::regen_and_diff(ctx, \"g.py\", &[\"t\"], &[\"--check\"])";
/// Hands the root itself to a generator that checks that tree.
const ROOT_ARG: &str = "match crate::native_generator::command(&ctx.root, \"pod-quadlets\", true)\n            .and_then(|mut c| c.output().map_err(|e| e.to_string()))\n        {\n            Ok(o) if o.status.success() => Verdict::Pass(\"matches\".into()),\n            _ => Verdict::Fail(\"drift\".into()),\n        }";
/// Names ctx and reads a flag of it, never the tree.
const BLIND: &str = "if ctx.in_image {\n            return Verdict::Skip(\"in image\".to_string());\n        }\n        Verdict::Pass(\"probe verified\".to_string())";
/// The formatter may split `ctx.root` over lines.
const SPLIT: &str = "let t = fs::read_to_string(ctx\n            .root\n            .join(\"x\"));\n        let _ = t;\n        Verdict::Pass(\"probe verified\".to_string())";
/// Builds a path and asks whether it exists; opens nothing.
const STAT_ONLY: &str = "if !ctx.root.join(\"x\").exists() {\n            return Verdict::Fail(\"missing\".to_string());\n        }\n        Verdict::Pass(\"probe verified\".to_string())";
const IS_DIR: &str = "if ctx.root.is_dir() {\n            return Verdict::Pass(\"probe verified\".to_string());\n        }\n        Verdict::Fail(\"missing\".to_string())";

#[test]
fn a_check_that_cannot_look_does_not_claim() {
    const CLAIMS: &str = "check_0: run() never consults ctx.root, yet returns Verdict::Pass -- a check that cannot look must not claim";
    const UNLISTED: &str = "check_0: an unimplemented check that is not on [drift.unimplemented].checks -- register it, or implement it";
    // Name, the run() bodies, the register, its ceiling, the change to the tree, exit code, findings or summary text.
    type Row = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        i64,
        fn(&Path),
        i32,
        &'static [&'static str],
    );
    let rows: &[Row] = &[
        ("a registered stub and a real check", &[STUB, REAL], &["check_0"], 1, |_| {}, 0, &["2 Check impl(s) scanned, 1 unimplemented and registered (ceiling 1)"]),
        ("a constant pass", &[LIAR], &[], 0, |_| {}, 1, &[CLAIMS]),
        ("a flag of ctx is not the tree", &[BLIND], &[], 0, |_| {}, 1, &[CLAIMS]),
        ("a path that is only tested", &[STAT_ONLY], &[], 0, |_| {}, 1, &[CLAIMS]),
        ("a root that is only tested", &[IS_DIR], &[], 0, |_| {}, 1, &[CLAIMS]),
        ("a read split over lines", &[SPLIT], &[], 0, |_| {}, 0, &[]),
        ("ctx handed to a helper", &[DELEGATES], &[], 0, |_| {}, 0, &[]),
        ("the root handed to a generator", &[ROOT_ARG], &[], 0, |_| {}, 0, &[]),
        (
            "a stub off the register",
            &[STUB],
            &[],
            0,
            |_| {},
            1,
            &[UNLISTED, "1 unimplemented check(s) exceeds the ceiling 0 -- implement one instead of raising max_unimplemented"],
        ),
        (
            "a raised ceiling does not absorb it",
            &[STUB],
            &[],
            999,
            |_| {},
            1,
            &[UNLISTED, "[drift.unimplemented].max_unimplemented is 999 but only 1 check(s) are stubs -- lower the ceiling to 1"],
        ),
        (
            "a ceiling above the measurement",
            &[REAL],
            &[],
            3,
            |_| {},
            1,
            &["[drift.unimplemented].max_unimplemented is 3 but only 0 check(s) are stubs -- lower the ceiling to 0"],
        ),
        (
            "a register entry that is no stub",
            &[STUB],
            &["check_0", "check_gone"],
            1,
            |_| {},
            1,
            &["check_gone: on [drift.unimplemented].checks but no longer a stub -- take it off the register"],
        ),
        (
            "a stub without an id",
            &[LIAR],
            &[],
            0,
            |d| edit(d, &format!("{DRIFT}/probe.rs"), "fn id(", "fn name("),
            1,
            &["C0: a Check impl with no readable id()"],
        ),
        (
            "a check without a readable run",
            &[LIAR],
            &[],
            0,
            |d| edit(d, &format!("{DRIFT}/probe.rs"), "fn run(&self,", "fn run(self: &Self,"),
            1,
            &["C0: a Check impl whose run() could not be read"],
        ),
        ("mod.rs holds no checks", &[REAL], &[], 0, |d| put(d, &format!("{DRIFT}/mod.rs"), "impl Check for Double {\n}\n"), 0, &["1 Check impl(s) scanned"]),
        ("no check", &[], &[], 0, |_| {}, 2, &["no `impl Check for` blocks were found, so nothing was compared"]),
        ("no module", &[], &[], 0, |d| fs::remove_file(d.join(DRIFT).join("probe.rs")).unwrap(), 2, &["no drift modules were scanned, so nothing was compared"]),
        ("a module that cannot be read", &[REAL], &[], 0, |d| put(d, &format!("{DRIFT}/bad.rs"), b"\xff\n"), 2, &["bad.rs could not be read"]),
        ("no drift directory", &[REAL], &[], 0, |d| fs::remove_dir_all(d.join(DRIFT)).unwrap(), 2, &["ROOT/src/mios-rs/miosd/src/drift is missing"]),
        ("no register", &[STUB], &["check_0"], 1, |d| put(d, SSOT, "[other]\nk = 1\n"), 2, &["mios.toml [drift.unimplemented].max_unimplemented is absent"]),
        ("an SSOT that does not parse", &[STUB], &["check_0"], 1, |d| put(d, SSOT, "[[["), 2, &["usr/share/mios/mios.toml did not parse"]),
        ("no SSOT", &[REAL], &[], 0, |d| fs::remove_file(d.join(SSOT)).unwrap(), 2, &["ROOT/usr/share/mios/mios.toml is missing"]),
    ];
    let mut bad = Vec::new();
    for (name, bodies, listed, ceiling, plant, code, want) in rows {
        let dir = tempfile::tempdir().unwrap();
        let module: String = bodies
            .iter()
            .enumerate()
            .map(|(n, body)| {
                format!(
                    "impl Check for C{n} {{\n    fn id(&self) -> &str {{\n        \"check_{n}\"\n    }}\n    \
                     fn run(&self, ctx: &DriftCtx) -> Verdict {{\n        {body}\n    }}\n}}\n\n"
                )
            })
            .collect();
        put(dir.path(), &format!("{DRIFT}/probe.rs"), module);
        put(
            dir.path(),
            SSOT,
            format!("[drift.unimplemented]\nmax_unimplemented = {ceiling}\nchecks = {listed:?}\n"),
        );
        plant(dir.path());
        judge(&mut bad, name, gate(dir.path(), "drift-stubs"), *code, want);
    }
    judge(
        &mut bad,
        "shipped tree",
        gate(
            Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../..")),
            "drift-stubs",
        ),
        0,
        &["Check impl(s) scanned"],
    );
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
