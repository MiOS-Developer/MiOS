// AI-hint: Pure rules of the human-approval gates: which verbs are in scope, the combined verdict, and the refusal a held call returns.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/hitl.py, src/mios-rs/mios-agent-pipe/src/access/hitlflow.rs, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use serde_json::Value;
use std::collections::BTreeSet;

/// PROCEED, OBSERVE and BLOCK, in rising strictness.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    Proceed,
    Observe,
    Block,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Proceed => "proceed",
            Verdict::Observe => "observe",
            Verdict::Block => "block",
        }
    }
}

/// The keyword arguments of `decide`; the default is a call no gate applies to.
#[derive(Clone, Copy, Debug, Default)]
pub struct Gates<'a> {
    pub in_tier_scope: bool,
    /// `[ai].hitl_mode`
    pub ai_mode: &'a str,
    pub in_name_scope: bool,
    pub hitl_enable: bool,
    /// `[hitl].mode`
    pub hitl_mode: &'a str,
    pub ro2_block: bool,
    pub quarantine_block: bool,
    pub approved: bool,
}

/// The strictest posture of all gates; approval lowers Block to Observe.
pub fn decide(gates: Gates<'_>) -> Verdict {
    todo!("port")
}

/// The comma-separated verbs that need approval; `default_set` when blank.
pub fn parse_scope(csv: &str, default_set: &BTreeSet<String>) -> BTreeSet<String> {
    todo!("port")
}

pub fn requires_approval(tool: &str, enabled: bool, scope: &BTreeSet<String>) -> bool {
    enabled && scope.contains(tool)
}

/// The failed tool result of a call that waits for approval.
pub fn block_result(tool: &str, args: &Value, action_hash: &str) -> Value {
    todo!("port")
}
