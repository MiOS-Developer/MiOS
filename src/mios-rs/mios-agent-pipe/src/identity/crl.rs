// AI-hint: The set of revoked token and principal ids that callers and delegating agents are checked against.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/crl.py, src/mios-rs/mios-agent-pipe/src/federation/a2a_crl.rs
use crate::py;
use serde_json::Value;
use std::collections::HashSet;

/// `CRL`
#[derive(Clone, Debug, Default)]
pub struct Crl {
    revoked: HashSet<String>,
}

impl Crl {
    /// Reads a list, or an object with a `revoked` list; anything else gives an empty set.
    pub fn load(source: &Value) -> Crl {
        let ids = listed(source).unwrap_or_default();
        Crl {
            revoked: ids
                .iter()
                .map(|id| py::strip(id).to_owned())
                .filter(|id| !id.is_empty())
                .collect(),
        }
    }

    pub fn is_revoked(&self, tid: &str) -> bool {
        self.revoked.contains(py::strip(tid))
    }

    pub fn len(&self) -> usize {
        self.revoked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.revoked.is_empty()
    }
}

/// The ids a revocation document lists, as written; None when its `revoked` cannot be a list,
/// where Python raises, so that a damaged file does not replace a good list with an empty one.
pub(crate) fn listed(source: &Value) -> Option<Vec<String>> {
    let rows = match source {
        Value::Object(document) => match document.get("revoked") {
            Some(rows) if py::truthy(rows) => rows,
            _ => return Some(Vec::new()),
        },
        Value::Array(_) => source,
        _ => return Some(Vec::new()),
    };
    match rows {
        Value::Array(rows) => Some(rows.iter().map(py::str).collect()),
        Value::Object(rows) => Some(rows.keys().cloned().collect()),
        Value::String(text) => Some(text.chars().map(String::from).collect()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A label, the document, how many ids it revokes, some of those, and ids it does not revoke.
    type Row = (
        &'static str,
        Value,
        usize,
        &'static [&'static str],
        &'static [&'static str],
    );

    #[test]
    fn a_list_or_its_revoked_key_gives_the_ids() {
        let padded = json!(["  pad  ", "dup", "dup", "", "   ", "\u{1c}k1", 123]);
        let both = json!({"revoked": ["gone", "retired"], "issued": ["live"]});
        let rows: [Row; 13] = [
            ("empty", json!([]), 0, &[], &["tok-xyz", "", " "]),
            ("list", json!(["t1", "t2"]), 2, &["t1", "t2"], &["t3", ""]),
            (
                "padded, repeated, blank and whole number",
                padded,
                4,
                &["pad", " pad ", "\u{1f}pad", "dup", "k1", "123", " 123"],
                &["", "   ", "other"],
            ),
            ("object", both, 2, &["gone", "retired"], &["live"]),
            (
                "revoked is an object",
                json!({"revoked": {"gone": "why"}}),
                1,
                &["gone"],
                &["why"],
            ),
            ("no revoked", json!({"issued": ["x"]}), 0, &[], &["x"]),
            ("revoked is null", json!({"revoked": null}), 0, &[], &[""]),
            ("revoked is empty", json!({"revoked": []}), 0, &[], &[""]),
            ("null", json!(null), 0, &[], &["None"]),
            ("text", json!("abc"), 0, &[], &["a", "abc"]),
            ("whole number", json!(42), 0, &[], &["42"]),
            ("fraction", json!(3.5), 0, &[], &["3.5"]),
            ("true", json!(true), 0, &[], &["True"]),
        ];
        for (label, source, count, revoked, live) in rows {
            let crl = Crl::load(&source);
            assert_eq!((crl.len(), crl.is_empty()), (count, count == 0), "{label}");
            for id in revoked {
                assert!(crl.is_revoked(id), "{label}: {id:?} is revoked");
            }
            for id in live {
                assert!(!crl.is_revoked(id), "{label}: {id:?} is not revoked");
            }
        }
        let broken = listed(&json!({"revoked": 5}));
        assert_eq!(broken, None, "a revoked that cannot be a list");
    }
}
