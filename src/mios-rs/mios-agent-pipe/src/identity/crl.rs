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
    fn ids_are_text_trimmed_and_unique() {
        let crl = Crl::load(&json!(["  pad  ", "dup", "dup", "", "   ", 123]));
        assert_eq!(crl.len(), 3);
        assert!(crl.is_revoked("pad") && crl.is_revoked(" pad ") && crl.is_revoked("123"));
        assert!(crl.is_revoked("\u{1f}pad") && Crl::load(&json!(["\u{1c}k1"])).is_revoked("k1"));
        assert!(!crl.is_revoked("") && !crl.is_revoked("other"));
    }

    #[test]
    fn only_a_list_or_the_revoked_key_counts() {
        let crl = Crl::load(&json!({"revoked": ["gone"], "issued": ["live"]}));
        assert!(crl.is_revoked("gone") && !crl.is_revoked("live"));
        assert!(Crl::load(&json!({"revoked": {"gone": "why"}})).is_revoked("gone"));
        for other in [
            json!(null),
            json!("abc"),
            json!(42),
            json!({"issued": ["x"]}),
            json!({"revoked": null}),
        ] {
            assert!(Crl::load(&other).is_empty(), "{other}");
        }
        assert_eq!(listed(&json!({"revoked": 5})), None);
    }
}
