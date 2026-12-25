// AI-hint: Checks every `[ports].<key>` (value) citation in the documents named by [docs].port_citation_docs against the [ports] SSOT table; names file, key and both values.
// AI-related: usr/share/mios/mios.toml, docs/design/mios-field-hypervisor.md, src/mios-rs/mios-gate/src/doc_refs.rs

use crate::Report;
use regex::Regex;
use std::path::Path;

const CHECK: &str = "doc-ssot-citations";

fn cannot_run(why: impl Into<String>) -> Report {
    Report {
        check: CHECK.to_string(),
        ok: false,
        could_not_run: Some(why.into()),
        summary: String::new(),
        findings: Vec::new(),
    }
}

/// Findings for one document's text against the `[ports]` table; returns
/// (citations checked, findings).
fn scan(file: &str, text: &str, ports: &toml::value::Table, re: &Regex) -> (usize, Vec<String>) {
    let mut checked = 0;
    let mut findings = Vec::new();
    for (n, line) in text.lines().enumerate() {
        for c in re.captures_iter(line) {
            checked += 1;
            let (key, cited) = (&c[1], &c[2]);
            match ports.get(key) {
                None => findings.push(format!(
                    "{file}:{}: [ports].{key} cited as ({cited}) but [ports] has no key {key}",
                    n + 1
                )),
                Some(v) => {
                    let actual = match v {
                        toml::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    if actual != cited {
                        findings.push(format!(
                            "{file}:{}: [ports].{key} cited as ({cited}) but the SSOT value is ({actual})",
                            n + 1
                        ));
                    }
                }
            }
        }
    }
    (checked, findings)
}

pub fn check(root: &Path) -> Report {
    let ssot_path = root.join("usr/share/mios/mios.toml");
    let Ok(raw) = std::fs::read_to_string(&ssot_path) else {
        return cannot_run("usr/share/mios/mios.toml could not be read");
    };
    let Ok(ssot) = raw.parse::<toml::Value>() else {
        return cannot_run("usr/share/mios/mios.toml did not parse");
    };
    let Some(ports) = ssot.get("ports").and_then(|v| v.as_table()) else {
        return cannot_run("mios.toml has no [ports] table");
    };
    let Some(docs) = ssot
        .get("docs")
        .and_then(|d| d.get("port_citation_docs"))
        .and_then(|v| v.as_array())
        .and_then(|a| a.iter().map(|v| v.as_str()).collect::<Option<Vec<_>>>())
        .filter(|a| !a.is_empty())
    else {
        return cannot_run("mios.toml [docs].port_citation_docs is not a list of documents");
    };
    let Ok(re) = Regex::new(r"\[ports\]\.([A-Za-z0-9_]+)`?\s*\(([^()\s]+)\)") else {
        return cannot_run("the citation pattern did not compile");
    };
    let mut total = 0;
    let mut findings = Vec::new();
    for d in &docs {
        let Ok(text) = std::fs::read_to_string(root.join(d)) else {
            return cannot_run(format!(
                "{d} is listed in [docs].port_citation_docs but cannot be read"
            ));
        };
        let (n, f) = scan(d, &text, ports, &re);
        total += n;
        findings.extend(f);
    }
    if total == 0 {
        return cannot_run(
            "no [ports] citation was found in [docs].port_citation_docs, so nothing was compared",
        );
    }
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!(
            "{total} [ports] citation(s) in {} document(s) match the SSOT",
            docs.len()
        ),
        findings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const SSOT: &str =
        "[ports]\nheadscale = 8085\nname = \"web\"\n[docs]\nport_citation_docs = [\"docs/a.md\"]\n";
    const DOC: &str = "x\nThe hub is `[ports].headscale` (8085).\n";

    /// Each case writes its SSOT and, unless None, the one listed document.
    #[test]
    fn every_citation_matches_the_ssot_and_an_unread_document_is_not_clean() {
        type Want = Result<Vec<&'static str>, &'static str>;
        let doc = |more: &str| Some(format!("{DOC}{more}"));
        let cases: Vec<(&str, String, Option<String>, Want)> = vec![
            ("the right value", SSOT.into(), doc(""), Ok(vec![])),
            ("a string value and no backticks", SSOT.into(), doc("[ports].name (web)\n"), Ok(vec![])),
            ("a citation without a value", SSOT.into(), doc("Bare `[ports].nothing_here` mention.\n"), Ok(vec![])),
            (
                "a wrong value",
                SSOT.into(),
                Some(DOC.replace("8085", "8086")),
                Ok(vec!["docs/a.md:2: [ports].headscale cited as (8086) but the SSOT value is (8085)"]),
            ),
            (
                "an unknown key",
                SSOT.into(),
                doc("See `[ports].no_such_key_x` (1234).\n"),
                Ok(vec!["docs/a.md:3: [ports].no_such_key_x cited as (1234) but [ports] has no key no_such_key_x"]),
            ),
            (
                "two wrong on one line",
                SSOT.into(),
                Some("[ports].headscale (1) and [ports].name (2)\n".into()),
                Ok(vec![
                    "docs/a.md:1: [ports].headscale cited as (1) but the SSOT value is (8085)",
                    "docs/a.md:1: [ports].name cited as (2) but the SSOT value is (web)",
                ]),
            ),
            ("a listed document that is gone", SSOT.into(), None, Err("docs/a.md is listed in [docs].port_citation_docs but cannot be read")),
            ("no citation at all", SSOT.into(), Some("x\n".into()), Err("so nothing was compared")),
            ("no document listed", SSOT.replace("\"docs/a.md\"", ""), doc(""), Err("is not a list of documents")),
            ("a list with a number in it", SSOT.replace("\"docs/a.md\"", "\"docs/a.md\", 1"), doc(""), Err("is not a list of documents")),
            ("no list", SSOT.replace("port_citation_docs", "other"), doc(""), Err("is not a list of documents")),
            ("no ports table", SSOT.replace("[ports]", "[other]"), doc(""), Err("mios.toml has no [ports] table")),
            ("an SSOT that does not parse", "[[[".into(), doc(""), Err("usr/share/mios/mios.toml did not parse")),
            ("no SSOT", String::new(), doc(""), Err("usr/share/mios/mios.toml could not be read")),
        ];
        let mut bad = Vec::new();
        for (name, ssot, doc, want) in cases {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("usr/share/mios")).unwrap();
            fs::create_dir_all(dir.path().join("docs")).unwrap();
            if !ssot.is_empty() {
                fs::write(dir.path().join("usr/share/mios/mios.toml"), ssot).unwrap();
            }
            if let Some(text) = doc {
                fs::write(dir.path().join("docs/a.md"), text).unwrap();
            }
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
        let shipped = check(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.."));
        if !shipped.ok || !shipped.summary.contains(" [ports] citation(s) in ") {
            bad.push(format!(
                "shipped tree: {:?} {:?} {}",
                shipped.could_not_run, shipped.findings, shipped.summary
            ));
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
