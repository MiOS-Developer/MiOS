// AI-hint: Pure rules of the human-approval gates: which verbs are in scope, the combined verdict, and the refusal a held call returns.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/hitl.py, src/mios-rs/mios-agent-pipe/src/access/hitlflow.rs, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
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
    let is = |mode: &str, wanted: &str| mode.trim().to_lowercase() == wanted;
    let by_tier = match gates.ai_mode {
        _ if !gates.in_tier_scope => Verdict::Proceed,
        mode if is(mode, "block") => Verdict::Block,
        mode if is(mode, "audit") => Verdict::Observe,
        _ => Verdict::Proceed,
    };
    let by_name = match gates.hitl_mode {
        _ if !gates.in_name_scope || !gates.hitl_enable => Verdict::Proceed,
        mode if is(mode, "gate") => Verdict::Block,
        _ => Verdict::Observe,
    };
    let by_content = match gates.ro2_block || gates.quarantine_block {
        true => Verdict::Block,
        false => Verdict::Proceed,
    };
    match by_tier.max(by_name).max(by_content) {
        Verdict::Block if gates.approved => Verdict::Observe,
        strictest => strictest,
    }
}

/// The comma-separated verbs that need approval; `default_set` when blank.
pub fn parse_scope(csv: &str, default_set: &BTreeSet<String>) -> BTreeSet<String> {
    if csv.trim().is_empty() {
        return default_set.clone();
    }
    csv.split(',')
        .map(str::trim)
        .filter(|verb| !verb.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn requires_approval(tool: &str, enabled: bool, scope: &BTreeSet<String>) -> bool {
    enabled && scope.contains(tool)
}

/// The failed tool result of a call that waits for approval.
pub fn block_result(tool: &str, args: &Value, action_hash: &str) -> Value {
    let digest = format!("{:x}", Sha256::digest(action_hash));
    let short = &digest[..12];
    json!({
        "success": false,
        "tool": tool,
        "args": args,
        "output": "",
        "stderr": format!(
            "hitl_pending: '{tool}' awaiting human approval (ref {short}); approve via POST /v1/hitl/approve"
        ),
        "exit_code": -1,
        "latency_ms": 0,
        "hitl_pending": true,
        "action_ref": short,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scoped_call_is_held_with_a_reference_of_its_own() {
        let set = |names: &[&str]| BTreeSet::from_iter(names.iter().map(|name| name.to_string()));
        let default = set(&["powershell_run", "pc_click"]);
        for (csv, scope) in [
            ("", &["powershell_run", "pc_click"][..]),
            ("  ", &["powershell_run", "pc_click"]),
            ("a, b ,c", &["a", "b", "c"]),
            ("a,,b,", &["a", "b"]),
            (",", &[]),
        ] {
            assert_eq!(parse_scope(csv, &default), set(scope), "{csv:?}");
        }
        for (tool, enabled, scope, asks) in [
            ("pc_click", true, &default, true),
            ("pc_click", false, &default, false),
            ("web_search", true, &default, false),
            ("pc_click", true, &set(&[]), false),
        ] {
            assert_eq!(
                requires_approval(tool, enabled, scope),
                asks,
                "{tool} {enabled}"
            );
        }
        assert_eq!(
            block_result(
                "powershell_run",
                &json!({"script": "x"}),
                "powershell_run\0{}"
            )
            .to_string(),
            r#"{"success":false,"tool":"powershell_run","args":{"script":"x"},"output":"","stderr":"hitl_pending: 'powershell_run' awaiting human approval (ref 2b64e7e49fb5); approve via POST /v1/hitl/approve","exit_code":-1,"latency_ms":0,"hitl_pending":true,"action_ref":"2b64e7e49fb5"}"#
        );
        let other = block_result("pc_click", &json!({"x": 1}), "pc_click\0{}");
        assert_eq!(other["action_ref"], "66ad996d6b69");
    }

    #[test]
    fn the_strictest_gate_decides_and_approval_lowers_it() {
        // In the tier's scope, its mode; in the name's scope, its mode; what else is set.
        for (tier, ai_mode, name, hitl_mode, more, verdict) in [
            (false, "", false, "", "", "proceed"),
            (true, "off", false, "", "", "proceed"),
            (true, "bogus", false, "", "", "proceed"),
            (true, " BLOCK ", false, "", "", "block"),
            (true, "block", false, "", "", "block"),
            (true, "audit", false, "", "", "observe"),
            (false, "block", false, "", "", "proceed"),
            (false, "", true, "gate", "", "block"),
            (false, "", true, "GATE", "", "block"),
            (false, "", true, "log", "", "observe"),
            (false, "", true, "", "", "observe"),
            (false, "", true, "gate", "disabled", "proceed"),
            (false, "", false, "gate", "", "proceed"),
            (true, "audit", true, "gate", "", "block"),
            (true, "block", true, "log", "", "block"),
            (false, "", false, "", "ro2", "block"),
            (true, "audit", false, "", "ro2", "block"),
            (false, "", false, "", "quarantine", "block"),
            (true, "audit", false, "", "quarantine", "block"),
            (false, "", false, "", "ro2 quarantine", "block"),
            (false, "", false, "", "ro2 approved", "observe"),
            (false, "", false, "", "quarantine approved", "observe"),
            (true, "audit", false, "", "quarantine approved", "observe"),
            (true, "block", false, "", "approved", "observe"),
            (false, "", true, "gate", "approved", "observe"),
            (false, "", false, "", "approved", "proceed"),
        ] {
            let gates = Gates {
                in_tier_scope: tier,
                ai_mode,
                in_name_scope: name,
                hitl_enable: !more.contains("disabled"),
                hitl_mode,
                ro2_block: more.contains("ro2"),
                quarantine_block: more.contains("quarantine"),
                approved: more.contains("approved"),
            };
            assert_eq!(decide(gates).as_str(), verdict, "{gates:?}");
        }
    }
}
