// AI-hint: Severity-gated verdict over an OpenSCAP results file (ARF or XCCDF). Counts rule-result/result=fail entries at/above the gate (high>medium>low; "any" = every fail); severity comes from the rule-result's own @severity else the referenced Rule@severity. Namespace-agnostic (local tag names). Mirrors the retired python gate exactly.
// AI-related: ../../../usr/libexec/mios/mios-oscap-gate, ../../../automation/86-oscap-compliance.sh
//! Pure evaluation logic; the CLI lives in `main.rs`.
// main.rs names this crate by its public name in both builds.
extern crate self as mios_oscap_gate;
/// The program itself, for the binary that hosts it ([build.native.folded]).
#[path = "main.rs"]
pub mod cli;

use roxmltree::{Attribute, Document, Node, ParsingOptions};
use std::collections::HashMap;

/// Outcome of scanning one results document.
#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    /// Failed rules at/above the gate.
    pub count: usize,
    /// All failed rules, any severity.
    pub total_fails: usize,
}

/// How grave a severity is; 0 for one that is unknown or not named.
pub fn rank(severity: &str) -> u8 {
    match severity {
        "low" => 1,
        "medium" => 2,
        "high" | "critical" => 3,
        _ => 0,
    }
}

/// Normalise a gate argument: unknown values fall back to `high`.
pub fn normalize_gate(arg: Option<&str>) -> String {
    let g = arg.map(|s| s.trim().to_lowercase()).unwrap_or_default();
    match g.as_str() {
        "low" | "medium" | "high" | "any" => g,
        _ => "high".to_string(),
    }
}

/// A rule that failed.
#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub rule: String,
    /// The result's own severity, else the rule's, in lower case; empty when neither names one.
    pub severity: String,
}

/// Scan `xml` and return the verdict, or an error string for unparseable input.
pub fn evaluate(xml: &str, gate: &str) -> Result<Verdict, String> {
    let fails = failures(xml)?;
    let counts = |fail: &&Failure| gate == "any" || rank(&fail.severity) >= rank(gate);
    Ok(Verdict {
        count: fails.iter().filter(counts).count(),
        total_fails: fails.len(),
    })
}

/// Every failed rule in the report, or an error string for input that is not well-formed XML.
pub fn failures(xml: &str) -> Result<Vec<Failure>, String> {
    let options = ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let report = Document::parse_with_options(xml, options).map_err(|e| e.to_string())?;
    let named = |name: &'static str| {
        let all = report.descendants();
        all.filter(move |node| node.tag_name().name() == name)
    };
    // Only the attribute without a prefix is meant.
    let word = |node: Node, name: &str| {
        let plain = |part: &Attribute| part.namespace().is_none() && part.name() == name;
        let found = node.attributes().find(plain);
        found.map_or("", |found| found.value()).trim().to_owned()
    };
    let severity = |node: Node| word(node, "severity").to_lowercase();
    let rules: HashMap<String, String> = named("Rule")
        .map(|rule| (word(rule, "id"), severity(rule)))
        .collect();
    let failed = |result: &Node| {
        let mut parts = result.children();
        let said = parts.find(|part| part.tag_name().name() == "result");
        said.is_some_and(|said| text(said).trim().to_lowercase() == "fail")
    };
    let failure = |result: Node| {
        let (rule, mut severity) = (word(result, "idref"), severity(result));
        if severity.is_empty() {
            severity = rules.get(&rule).cloned().unwrap_or_default();
        }
        Failure { rule, severity }
    };
    Ok(named("rule-result").filter(failed).map(failure).collect())
}

/// The text before the first element in `node`.
fn text(node: Node) -> String {
    let before = node.children().take_while(|part| !part.is_element());
    let texts = before.filter(Node::is_text);
    texts.filter_map(|part| part.text()).collect()
}
