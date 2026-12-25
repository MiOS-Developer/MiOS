// AI-hint: Asserts every drift check dispatched from main() has a negative test in tests/drift-gate-negatives.sh or sits in the [testing.negative_coverage_exempt] register -- a gate that cannot fail is a phantom, and this keeps phantoms at zero.
// AI-related: automation/98-drift-checks.sh, tests/drift-gate-negatives.sh, usr/share/mios/mios.toml

use crate::Report;
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;

const CHECK: &str = "negative-coverage";

pub fn check(root: &Path) -> Report {
    // A missing or unreadable subject is a violation, not a reason to report success.
    let (summary, findings) =
        compare(root).unwrap_or_else(|finding| (String::new(), vec![finding]));
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary,
        findings,
    }
}

/// The summary and findings, or the one finding that kept anything from being compared.
fn compare(root: &Path) -> Result<(String, Vec<String>), String> {
    let checks_sh = root.join("automation/98-drift-checks.sh");
    let negatives_sh = root.join("tests/drift-gate-negatives.sh");
    let toml_path = root.join("usr/share/mios/mios.toml");
    if !(checks_sh.is_file() && negatives_sh.is_file() && toml_path.is_file()) {
        return Err("a required SSOT file is missing (98-drift-checks.sh, drift-gate-negatives.sh or mios.toml), so nothing was compared".to_string());
    }
    let read = |path: &Path| {
        std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
    };
    let parsed: toml::Value = read(&toml_path)?
        .parse()
        .map_err(|e| format!("mios.toml does not parse: {e}"))?;
    let exempt: BTreeSet<&str> = parsed
        .get("testing")
        .and_then(|t| t.get("negative_coverage_exempt"))
        .and_then(|n| n.get("exempt"))
        .and_then(|e| e.as_array())
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_str)
        .collect();
    let checks = read(&checks_sh)?;
    let negatives = read(&negatives_sh)?;

    // Dispatched = the checks main() starts, by themselves or through _run_check. Its body ends at
    // the first closing brace in column zero, so functions defined after it are not counted.
    let regex = |pattern: &str| Regex::new(pattern).map_err(|e| e.to_string());
    let body = regex(r"(?ms)^main\(\) \{$(.*?)(?:^\}|\z)")?;
    let dispatch = regex(r"(?m)^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)\b")?;
    let named = regex(r"check_[a-z0-9_]+\b")?;
    let dispatched: BTreeSet<&str> = body
        .captures_iter(&checks)
        .filter_map(|main| main.get(1))
        .flat_map(|main| dispatch.captures_iter(main.as_str()))
        .filter_map(|call| call.get(1))
        .map(|name| name.as_str())
        .collect();
    let covered: BTreeSet<&str> = named.find_iter(&negatives).map(|m| m.as_str()).collect();

    // An empty input proves nothing: with no dispatched check, "all covered" is vacuously true.
    let mut empty = Vec::new();
    if checks.trim().is_empty() {
        empty.push(format!(
            "{} is empty, so no dispatched checks could be read",
            checks_sh.display()
        ));
    }
    if negatives.trim().is_empty() {
        empty.push(format!(
            "{} is empty, so no negative test coverage could be read",
            negatives_sh.display()
        ));
    }
    if dispatched.is_empty() {
        empty.push("no check_* dispatch found in main() of 98-drift-checks.sh; an empty dispatched set cannot be called covered".to_string());
    }
    if !empty.is_empty() {
        return Ok((
            "0 dispatched check(s): nothing to compare, refusing a vacuous pass".to_string(),
            empty,
        ));
    }

    let uncovered: Vec<String> = dispatched
        .iter()
        .filter(|name| !covered.contains(*name) && !exempt.contains(*name))
        .map(|name| format!("'{name}'"))
        .collect();
    if !uncovered.is_empty() {
        return Ok((
            format!(
                "{} dispatched check(s) lack negative coverage",
                uncovered.len()
            ),
            vec![format!(
                "dispatched drift checks lacking negative test coverage and not exempt: [{}]",
                uncovered.join(", ")
            )],
        ));
    }
    Ok((
        format!(
            "{} dispatched check(s) all covered by negatives or exempt ({} exempt)",
            dispatched.len(),
            exempt.len()
        ),
        Vec::new(),
    ))
}

#[cfg(test)]
mod tests {
    use super::check;
    use std::fs;

    const FILES: [&str; 3] = [
        "automation/98-drift-checks.sh",
        "tests/drift-gate-negatives.sh",
        "usr/share/mios/mios.toml",
    ];

    #[test]
    fn only_a_covered_dispatch_passes() {
        const NO_DISPATCH: &str = "no check_* dispatch found in main() of 98-drift-checks.sh; an empty dispatched set cannot be called covered";
        const VACUOUS: &str = "0 dispatched check(s): nothing to compare, refusing a vacuous pass";
        let one = "main() {\n  check_foo\n}\n";
        let pass = "1 dispatched check(s) all covered by negatives or exempt (0 exempt)";
        let after = "main() {\n    _run_check check_foo\n}\ncheck_late() {\n  check_later\n}\n";
        let guarded = "check_foo() { :; }\nmain() {\n    # check_old\n    _run_check check_foo\n    _run_check check_bar\n";
        // The gate script, the harness and the settings; {root} stands for the tree in a finding.
        type Row<'a> = (&'a str, [&'a [u8]; 3], &'a str, &'a [&'a str]);
        let rows: [Row; 10] = [
            ("covered", [one.as_bytes(), b"check_foo\n", b""], pass, &[]),
            (
                "started through _run_check, with functions after main",
                [after.as_bytes(), b"check_foo\n", b""],
                pass,
                &[],
            ),
            (
                "uncovered through _run_check, main not closed",
                [guarded.as_bytes(), b"check_fooled\n", b""],
                "2 dispatched check(s) lack negative coverage",
                &["dispatched drift checks lacking negative test coverage and not exempt: ['check_bar', 'check_foo']"],
            ),
            (
                "zero-byte files",
                [b"", b"", b""],
                VACUOUS,
                &[
                    "{root}/automation/98-drift-checks.sh is empty, so no dispatched checks could be read",
                    "{root}/tests/drift-gate-negatives.sh is empty, so no negative test coverage could be read",
                    NO_DISPATCH,
                ],
            ),
            (
                "nothing dispatched",
                [b"main() {\n  echo hi\n}\n", b"check_foo\n", b""],
                VACUOUS,
                &[NO_DISPATCH],
            ),
            (
                "no main",
                [b"check_foo\n", b"check_foo\n", b""],
                VACUOUS,
                &[NO_DISPATCH],
            ),
            (
                "an unreadable gate script",
                [&[0xff], b"check_foo\n", b""],
                "",
                &["cannot read {root}/automation/98-drift-checks.sh: stream did not contain valid UTF-8"],
            ),
            (
                "an unreadable harness",
                [one.as_bytes(), &[0xff], b""],
                "",
                &["cannot read {root}/tests/drift-gate-negatives.sh: stream did not contain valid UTF-8"],
            ),
            (
                "unreadable settings",
                [one.as_bytes(), b"check_foo\n", &[0xff]],
                "",
                &["cannot read {root}/usr/share/mios/mios.toml: stream did not contain valid UTF-8"],
            ),
            (
                "settings that are no TOML",
                [one.as_bytes(), b"check_foo\n", b"x"],
                "",
                &["mios.toml does not parse: TOML parse error at line 1, column 2\n  |\n1 | x\n  |  ^\nexpected `.`, `=`\n"],
            ),
        ];
        let mut failed = Vec::new();
        for (name, texts, summary, findings) in rows {
            let tmp = tempfile::tempdir().unwrap();
            for (file, text) in FILES.iter().zip(texts) {
                let path = tmp.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            let root = tmp.path().display().to_string();
            let want: Vec<_> = findings
                .iter()
                .map(|f| f.replace("{root}", &root))
                .collect();
            let got = check(tmp.path());
            if (got.ok, &*got.summary, &got.findings) != (want.is_empty(), summary, &want) {
                failed.push(format!(
                    "{name}: got ok={} {:?} {:?}, want {summary:?} {want:?}",
                    got.ok, got.summary, got.findings
                ));
            }
        }
        assert!(failed.is_empty(), "{}", failed.join("\n"));
    }
}
