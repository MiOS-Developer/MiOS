// AI-hint: Asserts that a planted fault turns every check of the drift gate red: a row or case in the fault table of mios-tests, or an entry in the [testing.negative_coverage_exempt] register -- a gate that cannot fail is a phantom.
// AI-related: automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs, usr/share/mios/mios.toml

use crate::Report;
use regex::{Captures, Regex};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const CHECK: &str = "negative-coverage";
const GATE: &str = "automation/98-drift-checks.sh";
const FAULTS: &str = "src/mios-rs/mios-tests/src/repo_checks/faults";
const SSOT: &str = "usr/share/mios/mios.toml";
const EXEMPT: &str = "[testing.negative_coverage_exempt]";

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

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

fn all(pattern: &str, text: &str) -> Result<BTreeSet<String>, String> {
    let found = regex(pattern)?;
    let found = found.captures_iter(text).filter_map(|c| c.get(1));
    Ok(found.map(|m| m.as_str().to_owned()).collect())
}

/// The summary and findings, or the one finding that kept anything from being compared.
fn compare(root: &Path) -> Result<(String, Vec<String>), String> {
    let read =
        |path: &str| std::fs::read_to_string(root.join(path)).map_err(|e| format!("{path}: {e}"));
    let settings: toml::Value = read(SSOT)?
        .parse()
        .map_err(|e| format!("mios.toml does not parse: {e}"))?;
    let register = settings
        .get("testing")
        .and_then(|t| t.get("negative_coverage_exempt"));
    let exempt = register.and_then(|r| r.get("exempt")?.as_array());
    let exempt: BTreeSet<String> = exempt
        .into_iter()
        .flatten()
        .filter_map(|name| Some(name.as_str()?.to_owned()))
        .collect();
    let ceiling = register.and_then(|r| r.get("max_exempt")?.as_integer());

    // A check that is defined but not started yet needs its fault too. The body of main() ends at
    // the first closing brace in column zero.
    let gate = read(GATE)?;
    let body = all(r"(?ms)^main\(\) \{$(.*?)(?:^\}|\z)", &gate)?;
    let started = r"(?m)^[ \t]*(?:_run_check[ \t]+)?(check_[a-z0-9_]+)\b";
    let mut checks = all(started, &body.into_iter().collect::<String>())?;
    let mut findings = Vec::new();
    if checks.is_empty() {
        findings.push(format!(
            "main() of {GATE} starts no check, so nothing was compared"
        ));
    }
    checks.extend(all(r"(?m)^(check_[a-z0-9_]+)\(\)", &gate)?);

    let list = read(&format!("{FAULTS}/mod.rs"))?;
    let mut planted = BTreeSet::new();
    let folder = std::fs::read_dir(root.join(FAULTS)).map_err(|e| format!("{FAULTS}: {e}"))?;
    let mut topics: Vec<String> = folder
        .flatten()
        .filter_map(|e| Some(e.file_name().to_str()?.strip_suffix(".rs")?.to_owned()))
        .filter(|topic| topic != "mod")
        .collect();
    topics.sort();
    for topic in &topics {
        let source = read(&format!("{FAULTS}/{topic}.rs"))?;
        for part in ["FAULTS", "CASES"] {
            let named = source.contains(&format!("pub const {part}:"));
            if named && !list.contains(&format!("\n    {topic}::{part},\n")) {
                findings.push(format!(
                    "{FAULTS}/{topic}.rs: its {part} are not in the table of mod.rs, so none of them runs"
                ));
            }
        }
        planted.extend(faults(&source)?);
    }

    match ceiling {
        None => findings.push(format!(
            "{EXEMPT}.max_exempt is missing; the register needs a shrink-only ceiling"
        )),
        Some(max) if i64::try_from(exempt.len()).map_or(true, |held| held > max) => {
            findings.push(format!(
                "{EXEMPT} holds {} checks, above its shrink-only ceiling max_exempt={max}",
                exempt.len()
            ));
        }
        Some(_) => {}
    }
    for name in &exempt {
        if !checks.contains(name) {
            findings.push(format!("{EXEMPT}: '{name}' is no check; remove it"));
        } else if planted.contains(name) {
            findings.push(format!("{EXEMPT}: '{name}' has a fault now; remove it"));
        }
    }
    let bare = checks.difference(&planted).filter(|n| !exempt.contains(*n));
    findings.extend(bare.map(|name| {
        format!("{name}: no planted fault in {FAULTS} turns it red, and it is not exempt")
    }));
    let summary = format!(
        "{} check(s) turned red by a planted fault or exempt ({} exempt)",
        checks.len(),
        exempt.len()
    );
    Ok((summary, findings))
}

/// The checks this topic file plants something for that must be refused. A row without a text, and
/// a case that never asks for a refusal, only accept.
fn faults(source: &str) -> Result<BTreeSet<String>, String> {
    // Of the texts only the name of a check at the start of one counts; comments never do.
    let texts = regex(r##"(?s)r#"(.*?)"#|"((?:\\.|[^"\\])*)"|//[^\n]*"##)?;
    let name = regex(r"^check_[a-z0-9_]+(?::|$)")?;
    let source = texts.replace_all(source, |found: &Captures| {
        match found.get(1).or(found.get(2)).map(|text| text.as_str()) {
            None => String::new(),
            Some("") => "\"\"".to_owned(),
            Some(text) => format!("\"{}\"", name.find(text).map_or("x", |m| m.as_str())),
        }
    });
    let mut red = BTreeSet::new();

    let row = regex(r"\],?\s*,\s*(?:&\[\s*[^\]\s]|[A-Z_]+,?\s*\))")?;
    let checked = regex(r#"check: "(check_[a-z0-9_]+)""#)?;
    let starts: Vec<_> = checked.captures_iter(&source).collect();
    for (i, found) in starts.iter().enumerate() {
        let from = found.get(0).map_or(0, |m| m.end());
        let to = starts.get(i + 1).and_then(|next| next.get(0));
        let fault = &source[from..to.map_or(source.len(), |m| m.start())];
        let fault = fault.split("const CASES:").next().unwrap_or_default();
        if row.is_match(fault) {
            red.insert(found[1].to_owned());
        }
    }

    let function = regex(r"(?ms)^(?:pub )?fn (\w+)[(<].*?\{\n(.*?)^\}")?;
    let functions: BTreeMap<&str, &str> = function
        .captures_iter(&source)
        .map(|f| f.extract())
        .map(|(_, [name, body])| (name, body))
        .collect();
    let asks = regex(
        r"\b(?:judge|refused|run_fault|after_render|assert_ne!)\(|\.code, [1-9]|\bcode == 0\b",
    )?;
    let word = regex(r"\w+")?;
    let cases = source.split("const CASES:").nth(1).unwrap_or_default();
    let cases = cases.split("\n];").next().unwrap_or_default();
    let case = regex(r#""(check_[a-z0-9_]+):""#)?;
    let starts: Vec<_> = case.captures_iter(cases).collect();
    for (i, found) in starts.iter().enumerate() {
        let from = found.get(0).map_or(0, |m| m.end());
        let to = starts.get(i + 1).and_then(|next| next.get(0));
        let mut code = vec![&cases[from..to.map_or(cases.len(), |m| m.start())]];
        let mut seen = BTreeSet::new();
        while let Some(body) = code.pop() {
            if asks.is_match(body) {
                red.insert(found[1].to_owned());
                break;
            }
            let called = word.find_iter(body).map(|m| m.as_str());
            code.extend(
                called
                    .filter(|name| seen.insert(name.to_string()))
                    .filter_map(|name| functions.get(name)),
            );
        }
    }
    Ok(red)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn a_fault_counts_only_when_it_must_be_refused() {
        let table = |rows: &str| {
            format!("pub const FAULTS: &[Fault] = &[Fault {{\n check: \"check_a\",\n rows: &[{rows}],\n}}];\npub const CASES: &[Case] = &[];\n")
        };
        let case = |code: &str| {
            format!("fn deep() -> Check {{\n    tree.gate(X)?.refused(\"why\")\n}}\nfn far() -> Check {{\n    deep()\n}}\nfn fine() -> Check {{\n    has(\"judge(\")\n}}\npub const CASES: &[Case] = &[\n    (\"check_a: something\", {code}),\n];\n")
        };
        for (source, counts) in [
            (table("(\"x\", &[Gone(A)], &[\"why\"])"), true),
            (
                table("(\"x\", &[Gone(A)], &[]), (\"y\", &[], &[WHY])"),
                true,
            ),
            (table("(\"x\", &[Gone(A)], WHY)"), true),
            (table("(\"x\", &[Gone(A)], &[])"), false),
            (table("(\"], &[why\", &[Gone(A)], &[])"), false),
            (table("// (\"x\", &[Gone(A)], &[\"why\"])\n"), false),
            (case("|| judge(&done)"), true),
            (case("far"), true),
            (case("|| {\n assert_eq!(done.code, 1);\n Ok(())\n }"), true),
            (case("fine"), false),
            (case("|| {\n assert_eq!(done.code, 0);\n Ok(())\n }"), false),
        ] {
            let want = counts.then(|| "check_a".to_owned());
            assert_eq!(
                faults(&source).unwrap(),
                want.into_iter().collect(),
                "{source}"
            );
        }
    }

    #[test]
    fn only_a_covered_check_passes() {
        const TOPIC: &str = "pub const FAULTS: &[Fault] = &[Fault { check: \"check_a\", rows: &[(\"x\", &[], &[\"y\"])] }];\n";
        const LIST: &str = "const FAULTS: &[&[Fault]] = &[\n    one::FAULTS,\n];\n";
        const ONE: &str = "main() {\n  _run_check check_a\n}\n";
        const NO_CHECK: &str =
            "main() of automation/98-drift-checks.sh starts no check, so nothing was compared";
        let register = |max: &str, exempt: &str| {
            format!("[testing.negative_coverage_exempt]\n{max}\nexempt = [{exempt}]\n")
        };
        let none = register("max_exempt = 0", "");
        let [exempt_a, exempt_b, exempt_b_and_c, exempt_gone] = [
            "'check_a'",
            "'check_b'",
            "'check_b', 'check_c'",
            "'check_gone'",
        ]
        .map(|names| register("max_exempt = 1", names));
        let no_ceiling = register("", "");
        let bare = |name: &str| {
            format!("{name}: no planted fault in {FAULTS} turns it red, and it is not exempt")
        };
        let held = |rest: &str| format!("{EXEMPT}{rest}");
        // The gate script, the list of topics, the topic and the settings.
        type Row<'a> = (&'a str, [&'a [u8]; 4], &'a [String]);
        let rows: [Row; 14] = [
            ("covered", [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), none.as_bytes()], &[]),
            (
                "an exempt check",
                [b"main() {\n  check_a\n  check_b\n}\n", LIST.as_bytes(), TOPIC.as_bytes(), exempt_b.as_bytes()],
                &[],
            ),
            (
                "one that is started, and one that is only defined",
                [b"check_c() { :; }\nmain() {\n    # check_old\n    check_a\n    _run_check check_b\n", LIST.as_bytes(), TOPIC.as_bytes(), none.as_bytes()],
                &[bare("check_b"), bare("check_c")],
            ),
            ("nothing started", [b"main() {\n  echo\n}\n", LIST.as_bytes(), TOPIC.as_bytes(), none.as_bytes()], &[NO_CHECK.into()]),
            ("an empty gate", [b"", LIST.as_bytes(), TOPIC.as_bytes(), none.as_bytes()], &[NO_CHECK.into()]),
            (
                "a topic nobody lists",
                [ONE.as_bytes(), b"// one::FAULTS,\n", TOPIC.as_bytes(), none.as_bytes()],
                &[format!("{FAULTS}/one.rs: its FAULTS are not in the table of mod.rs, so none of them runs")],
            ),
            ("no ceiling", [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), no_ceiling.as_bytes()], &[held(".max_exempt is missing; the register needs a shrink-only ceiling")]),
            ("no register", [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), b""], &[held(".max_exempt is missing; the register needs a shrink-only ceiling")]),
            (
                "a register that grew",
                [b"main() {\n  check_a\n  check_b\n  check_c\n}\n", LIST.as_bytes(), TOPIC.as_bytes(), exempt_b_and_c.as_bytes()],
                &[held(" holds 2 checks, above its shrink-only ceiling max_exempt=1")],
            ),
            ("an exempt name that is no check", [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), exempt_gone.as_bytes()], &[held(": 'check_gone' is no check; remove it")]),
            ("an exempt check that has a fault", [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), exempt_a.as_bytes()], &[held(": 'check_a' has a fault now; remove it")]),
            (
                "an unreadable gate script",
                [&[0xff], LIST.as_bytes(), TOPIC.as_bytes(), none.as_bytes()],
                &["automation/98-drift-checks.sh: stream did not contain valid UTF-8".into()],
            ),
            (
                "an unreadable topic",
                [ONE.as_bytes(), LIST.as_bytes(), &[0xff], none.as_bytes()],
                &[format!("{FAULTS}/one.rs: stream did not contain valid UTF-8")],
            ),
            (
                "settings that are no TOML",
                [ONE.as_bytes(), LIST.as_bytes(), TOPIC.as_bytes(), b"x"],
                &["mios.toml does not parse: TOML parse error at line 1, column 2\n  |\n1 | x\n  |  ^\nexpected `.`, `=`\n".into()],
            ),
        ];
        let files = [
            GATE.to_owned(),
            format!("{FAULTS}/mod.rs"),
            format!("{FAULTS}/one.rs"),
            SSOT.to_owned(),
        ];
        let plant = |texts: &[&[u8]]| {
            let tmp = tempfile::tempdir().unwrap();
            for (file, text) in files.iter().zip(texts) {
                let path = tmp.path().join(file);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            tmp
        };
        for (name, texts, findings) in rows {
            let got = check(plant(&texts).path());
            assert_eq!(
                (got.ok, &*got.findings),
                (findings.is_empty(), findings),
                "{name}"
            );
        }
        let texts = [
            ONE.as_bytes(),
            LIST.as_bytes(),
            TOPIC.as_bytes(),
            none.as_bytes(),
        ];
        for (file, missing) in files.iter().zip([GATE, "mod.rs", "", SSOT]) {
            let tree = plant(&texts);
            fs::remove_file(tree.path().join(file)).unwrap();
            let got = check(tree.path());
            assert!(!got.ok && got.findings[0].contains(missing), "{file}");
        }
    }
}
