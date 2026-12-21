// AI-hint: The set of revoked token and principal ids that callers and delegating agents are checked against.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/identity/crl.py, src/mios-rs/mios-agent-pipe/src/federation/a2a_crl.rs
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
        todo!("port")
    }

    pub fn is_revoked(&self, tid: &str) -> bool {
        self.revoked.contains(tid.trim())
    }

    pub fn len(&self) -> usize {
        self.revoked.len()
    }

    pub fn is_empty(&self) -> bool {
        self.revoked.is_empty()
    }
}
