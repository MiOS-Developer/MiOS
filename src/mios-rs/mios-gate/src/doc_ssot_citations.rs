// AI-hint: Checks every `[ports].<key>` (value) citation in the documents named by [docs].port_citation_docs against the [ports] SSOT table; names file, key and both values.
// AI-related: usr/share/mios/mios.toml [docs].port_citation_docs, docs/design/mios-field-hypervisor.md, src/mios-rs/mios-gate/src/doc_refs.rs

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
    else {
        return cannot_run("mios.toml is missing [docs].port_citation_docs");
    };
    let Ok(re) = Regex::new(r"\[ports\]\.([A-Za-z0-9_]+)`?\s*\(([^()\s]+)\)") else {
        return cannot_run("the citation pattern did not compile");
    };
    let mut total = 0;
    let mut findings = Vec::new();
    let mut count = 0;
    for d in docs.iter().filter_map(|v| v.as_str()) {
        count += 1;
        let Ok(text) = std::fs::read_to_string(root.join(d)) else {
            return cannot_run(format!("{d} is listed in [docs].port_citation_docs but cannot be read"));
        };
        let (n, f) = scan(d, &text, ports, &re);
        total += n;
        findings.extend(f);
    }
    Report {
        check: CHECK.to_string(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary: format!("{total} [ports] citation(s) in {count} document(s) match the SSOT"),
        findings,
    }
}
