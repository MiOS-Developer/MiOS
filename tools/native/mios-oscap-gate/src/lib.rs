// AI-hint: Severity-gated verdict over an OpenSCAP results file (ARF or XCCDF). Counts rule-result/result=fail entries at/above the gate (high>medium>low; "any" = every fail); severity comes from the rule-result's own @severity else the referenced Rule@severity. Namespace-agnostic (local tag names). Mirrors the retired python gate exactly.
// AI-related: ../../../usr/libexec/mios/mios-oscap-gate, ../../../automation/86-oscap-compliance.sh
//! Pure evaluation logic; the CLI lives in `main.rs`.
// main.rs names this crate by its public name in both builds.
extern crate self as mios_oscap_gate;
/// The program itself, for the binary that hosts it ([build.native.folded]).
#[path = "main.rs"]
pub mod cli;

use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use std::collections::HashMap;

/// Outcome of scanning one results document.
#[derive(Debug, PartialEq, Eq)]
pub struct Verdict {
    /// Failed rules at/above the gate.
    pub count: usize,
    /// All failed rules, any severity.
    pub total_fails: usize,
}

fn rank(sev: &str) -> u8 {
    match sev {
        "low" => 1,
        "medium" => 2,
        "high" => 3,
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

fn attr(e: &BytesStart, name: &str) -> Result<Option<String>, String> {
    for a in e.attributes() {
        let a = a.map_err(|x| x.to_string())?;
        if a.key.local_name().as_ref() == name.as_bytes() {
            let v = a.normalized_value(quick_xml::XmlVersion::Implicit1_0).map_err(|x| x.to_string())?;
            return Ok(Some(v.into_owned()));
        }
    }
    Ok(None)
}

fn norm(s: Option<String>) -> String {
    s.unwrap_or_default().trim().to_lowercase()
}

fn note_rule(e: &BytesStart, map: &mut HashMap<String, String>) -> Result<(), String> {
    if let Some(id) = attr(e, "id")? {
        if !id.is_empty() {
            map.insert(id, norm(attr(e, "severity")?));
        }
    }
    Ok(())
}

/// Scan `xml` and return the verdict, or an error string for unparseable input.
pub fn evaluate(xml: &str, gate: &str) -> Result<Verdict, String> {
    let mut reader = Reader::from_str(xml);
    let mut rule_sev: HashMap<String, String> = HashMap::new();
    let mut fails: Vec<(String, String)> = Vec::new();
    // Open rule-result: (idref, own severity, depth, result text, collecting)
    struct Rr {
        idref: String,
        sev: String,
        depth: usize,
        text: String,
        in_result: Option<usize>,
        result_done: bool,
    }
    let mut cur: Option<Rr> = None;
    let mut depth = 0usize;
    let mut saw_root = false;
    loop {
        let ev = reader.read_event().map_err(|e| e.to_string())?;
        match ev {
            Event::Empty(e) => {
                saw_root = true;
                // A self-closed element has no children or text: only a Rule matters.
                if e.local_name().as_ref() == b"Rule" {
                    note_rule(&e, &mut rule_sev)?;
                }
            }
            Event::Start(e) => {
                saw_root = true;
                depth += 1;
                let name = e.local_name();
                let ln = name.as_ref();
                if ln == b"Rule" {
                    note_rule(&e, &mut rule_sev)?;
                }
                if ln == b"rule-result" {
                    cur = Some(Rr {
                        idref: attr(&e, "idref")?.unwrap_or_default(),
                        sev: norm(attr(&e, "severity")?),
                        depth,
                        text: String::new(),
                        in_result: None,
                        result_done: false,
                    });
                } else if let Some(rr) = cur.as_mut() {
                    if depth == rr.depth + 1 && ln == b"result" && !rr.result_done {
                        rr.in_result = Some(depth);
                    }
                }
            }
            Event::End(_) => {
                if let Some(rr) = cur.as_mut() {
                    if rr.in_result == Some(depth) {
                        rr.in_result = None;
                        rr.result_done = true;
                    }
                    if depth == rr.depth {
                        let rr = cur.take().expect("open rule-result");
                        if rr.text.trim().to_lowercase() == "fail" {
                            fails.push((rr.idref, rr.sev));
                        }
                    }
                }
                depth = depth.saturating_sub(1);
            }
            Event::Text(t) => {
                if let Some(rr) = cur.as_mut() {
                    if rr.in_result == Some(depth) {
                        rr.text.push_str(&t.decode().map_err(|e| e.to_string())?);
                    }
                }
            }
            Event::CData(t) => {
                if let Some(rr) = cur.as_mut() {
                    if rr.in_result == Some(depth) {
                        rr.text.push_str(&t.decode().map_err(|e| e.to_string())?);
                    }
                }
            }
            Event::GeneralRef(r) => {
                if let Some(rr) = cur.as_mut() {
                    if rr.in_result == Some(depth) {
                        if let Some(c) = r.resolve_char_ref().map_err(|e| e.to_string())? {
                            rr.text.push(c);
                        } else {
                            match r.decode().map_err(|e| e.to_string())?.as_ref() {
                                "lt" => rr.text.push('<'),
                                "gt" => rr.text.push('>'),
                                "amp" => rr.text.push('&'),
                                "quot" => rr.text.push('"'),
                                "apos" => rr.text.push('\''),
                                o => return Err(format!("undefined entity &{o};")),
                            }
                        }
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !saw_root || depth != 0 {
        return Err("no well-formed root element".to_string());
    }
    let count = fails
        .iter()
        .filter(|(idref, own)| {
            if gate == "any" {
                return true;
            }
            let sev = if own.is_empty() {
                rule_sev.get(idref).map(String::as_str).unwrap_or("")
            } else {
                own.as_str()
            };
            rank(sev) >= rank(gate)
        })
        .count();
    Ok(Verdict { count, total_fails: fails.len() })
}

