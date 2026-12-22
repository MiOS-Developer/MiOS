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

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn a_blank_scope_is_the_default_one() {
        let default = set(&["powershell_run", "pc_click"]);
        assert_eq!(parse_scope("  ", &default), default);
        assert_eq!(parse_scope("a, b ,,c", &default), set(&["a", "b", "c"]));
        assert_eq!(parse_scope(",", &default), set(&[]));
        assert!(requires_approval("pc_click", true, &default));
        assert!(!requires_approval("pc_click", false, &default));
        assert!(!requires_approval("web_search", true, &default));
    }

    #[test]
    fn the_strictest_gate_decides_and_approval_lowers_it() {
        let tier = |ai_mode| Gates {
            in_tier_scope: true,
            ai_mode,
            ..Gates::default()
        };
        let name = |hitl_mode| Gates {
            in_name_scope: true,
            hitl_enable: true,
            hitl_mode,
            ..Gates::default()
        };
        let approved = |gates| Gates {
            approved: true,
            ..gates
        };
        let ro2 = Gates {
            ro2_block: true,
            ..Gates::default()
        };
        let quarantine = Gates {
            quarantine_block: true,
            ..tier("audit")
        };
        for (gates, verdict) in [
            (Gates::default(), "proceed"),
            (tier("off"), "proceed"),
            (tier("bogus"), "proceed"),
            (tier(" BLOCK "), "block"),
            (tier("audit"), "observe"),
            (
                Gates {
                    in_tier_scope: false,
                    ..tier("block")
                },
                "proceed",
            ),
            (name("gate"), "block"),
            (name("log"), "observe"),
            (name(""), "observe"),
            (
                Gates {
                    hitl_enable: false,
                    ..name("gate")
                },
                "proceed",
            ),
            (
                Gates {
                    in_name_scope: false,
                    ..name("gate")
                },
                "proceed",
            ),
            (
                Gates {
                    in_tier_scope: true,
                    ai_mode: "audit",
                    ..name("gate")
                },
                "block",
            ),
            (
                Gates {
                    in_tier_scope: true,
                    ai_mode: "block",
                    ..name("log")
                },
                "block",
            ),
            (ro2, "block"),
            (quarantine, "block"),
            (approved(ro2), "observe"),
            (approved(quarantine), "observe"),
            (approved(tier("block")), "observe"),
            (approved(Gates::default()), "proceed"),
        ] {
            assert_eq!(decide(gates).as_str(), verdict, "{gates:?}");
        }
    }

    #[test]
    fn a_held_call_is_a_failure_that_names_its_reference() {
        assert_eq!(
            block_result(
                "powershell_run",
                &json!({"script": "x"}),
                "powershell_run\0{}"
            )
            .to_string(),
            r#"{"success":false,"tool":"powershell_run","args":{"script":"x"},"output":"","stderr":"hitl_pending: 'powershell_run' awaiting human approval (ref 2b64e7e49fb5); approve via POST /v1/hitl/approve","exit_code":-1,"latency_ms":0,"hitl_pending":true,"action_ref":"2b64e7e49fb5"}"#
        );
    }
}
