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

    #[test]
    fn a_list_or_its_revoked_key_gives_the_ids() {
        // The document | how many ids it revokes | some of those | ids it does not revoke.
        let rows = r#"
            [] | 0 | [] | ["tok-xyz", "", " "]
            ["t1", "t2"] | 2 | ["t1", "t2"] | ["t3", ""]
            ["  pad  ", "dup", "dup", "", "   ", "\u001ck1", 123] | 4 | ["pad", " pad ", "\u001fpad", "dup", "k1", "123", " 123"] | ["", "   ", "other"]
            {"revoked": ["gone", "retired"], "issued": ["live"]} | 2 | ["gone", "retired"] | ["live"]
            {"revoked": {"gone": "why"}} | 1 | ["gone"] | ["why"]
            {"issued": ["x"]} | 0 | [] | ["x"]
            {"revoked": null} | 0 | [] | [""]
            {"revoked": []} | 0 | [] | [""]
            null | 0 | [] | ["None"]
            "abc" | 0 | [] | ["a", "abc"]
            42 | 0 | [] | ["42"]
            3.5 | 0 | [] | ["3.5"]
            true | 0 | [] | ["True"]
        "#;
        for row in rows.trim().lines() {
            let cells: Vec<Value> = row
                .split(" | ")
                .map(|cell| serde_json::from_str(cell).unwrap())
                .collect();
            let crl = Crl::load(&cells[0]);
            let size = (json!(crl.len()), crl.is_empty());
            assert_eq!(size, (cells[1].clone(), cells[1] == 0), "{row}");
            for (ids, revoked) in [(&cells[2], true), (&cells[3], false)] {
                for id in ids.as_array().unwrap() {
                    let got = crl.is_revoked(id.as_str().unwrap());
                    assert_eq!(got, revoked, "{row}: {id}");
                }
            }
        }
        let broken = listed(&json!({"revoked": 5}));
        assert_eq!(broken, None, "a revoked that cannot be a list");
    }
}
