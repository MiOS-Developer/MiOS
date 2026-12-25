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
    pub fn new(ids: &[String]) -> Crl {
        let ids = ids.iter().map(|id| py::strip(id).to_owned());
        Crl {
            revoked: ids.filter(|id| !id.is_empty()).collect(),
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

    /// `sorted(self._revoked)`
    pub fn ids(&self) -> Vec<String> {
        let mut ids: Vec<_> = self.revoked.iter().cloned().collect();
        ids.sort_unstable();
        ids
    }
}

/// The ids of a revocation document, as written: a list, or an object with a `revoked` list. Anything else is damaged.
pub(crate) fn listed(document: &Value) -> Result<Vec<String>, String> {
    let rows = match document {
        Value::Object(document) => match document.get("revoked") {
            Some(rows) => rows,
            None => return Ok(Vec::new()),
        },
        rows => rows,
    };
    let rows = rows.as_array().ok_or_else(|| {
        let kind = py::type_name(rows);
        format!("expected a list of ids, found {kind}")
    })?;
    Ok(rows.iter().map(py::str).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_or_its_revoked_key_gives_the_ids() {
        // The document | the ids it revokes, in order | other ways to name them | ids it does not revoke.
        let rows = r#"
            [] | [] | [] | ["tok-xyz", "", " "]
            ["t2", "t1"] | ["t1", "t2"] | [] | ["t3", ""]
            ["  pad  ", "dup", "dup", "", "   ", "\u001ck1", 123] | ["123", "dup", "k1", "pad"] | [" pad ", "\u001fpad", " 123"] | ["", "   ", "other"]
            {"revoked": ["gone", "retired"], "issued": ["live"]} | ["gone", "retired"] | [] | ["live"]
            {"issued": ["x"]} | [] | [] | ["x"]
            {"revoked": []} | [] | [] | [""]
        "#;
        for row in rows.trim().lines() {
            let cells: Vec<Value> = row
                .split(" | ")
                .map(|cell| serde_json::from_str(cell).unwrap())
                .collect();
            let crl = Crl::new(&listed(&cells[0]).unwrap());
            let ids = crl.ids();
            assert_eq!(Value::from(ids.clone()), cells[1], "{row}");
            assert_eq!((crl.len(), crl.is_empty()), (ids.len(), ids.is_empty()));
            for (ids, revoked) in [(&cells[1], true), (&cells[2], true), (&cells[3], false)] {
                for id in ids.as_array().unwrap() {
                    let got = crl.is_revoked(id.as_str().unwrap());
                    assert_eq!(got, revoked, "{row}: {id}");
                }
            }
        }
        for (damaged, kind) in [
            (r#"{"revoked": {"gone": "why"}}"#, "dict"),
            (r#"{"revoked": null}"#, "NoneType"),
            (r#"{"revoked": "gone"}"#, "str"),
            (r#"{"revoked": 5}"#, "int"),
            ("null", "NoneType"),
            (r#""gone""#, "str"),
            ("3.5", "float"),
            ("true", "bool"),
        ] {
            let why = format!("expected a list of ids, found {kind}");
            let read = listed(&serde_json::from_str(damaged).unwrap());
            assert_eq!(read, Err(why), "{damaged}");
        }
    }
}
