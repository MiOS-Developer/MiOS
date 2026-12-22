// AI-hint: The Rule-of-Two gate: untrusted input, sensitive access and a state change may not all meet in one tool call.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/ruleof2.py, src/mios-rs/mios-agent-pipe/src/access/quarantine.rs, src/mios-rs/mios-agent-pipe/src/access/sandbox.rs
use crate::access::sandbox::resolve_profile;
use serde_json::{json, Value};

/// MODE_OFF, MODE_AUDIT and MODE_ENFORCE.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Off,
    Audit,
    Enforce,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Audit => "audit",
            Mode::Enforce => "enforce",
        }
    }

    /// What this mode does when the forbidden combination is present: "proceed", "audit" or "gate".
    pub fn action(self, violated: bool) -> &'static str {
        match self {
            Mode::Audit if violated => "audit",
            Mode::Enforce if violated => "gate",
            _ => "proceed",
        }
    }
}

/// An empty or unknown mode is Off.
pub fn normalize_mode(mode: &str) -> Mode {
    match mode.trim().to_lowercase().as_str() {
        "audit" => Mode::Audit,
        "enforce" => Mode::Enforce,
        _ => Mode::Off,
    }
}

/// Whether verbs of this tier run confined; "" and unknown tiers count as state-changing.
pub fn is_state_change(permission_tier: &str) -> bool {
    resolve_profile(permission_tier, None).confined()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuleOfTwoVerdict {
    pub untrusted: bool,
    pub sensitive: bool,
    pub state_change: bool,
    pub mode: Mode,
}

impl RuleOfTwoVerdict {
    pub fn count(&self) -> usize {
        [self.untrusted, self.sensitive, self.state_change]
            .into_iter()
            .filter(|held| *held)
            .count()
    }

    pub fn all_three(&self) -> bool {
        self.untrusted && self.sensitive && self.state_change
    }

    /// "proceed", "audit" or "gate".
    pub fn action(&self) -> &'static str {
        self.mode.action(self.all_three())
    }

    pub fn to_dict(&self) -> Value {
        json!({
            "properties": {
                "untrusted_input": self.untrusted,
                "sensitive_access": self.sensitive,
                "state_change": self.state_change,
            },
            "count": self.count(),
            "all_three": self.all_three(),
            "mode": self.mode.as_str(),
            "action": self.action(),
        })
    }
}

pub fn evaluate(
    session_tainted: bool,
    permission_tier: &str,
    sensitive: bool,
    mode: Mode,
) -> RuleOfTwoVerdict {
    RuleOfTwoVerdict {
        untrusted: session_tainted,
        sensitive,
        state_change: is_state_change(permission_tier),
        mode,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_modes_are_off() {
        for (text, mode) in [
            (" ENFORCE ", Mode::Enforce),
            ("audit", Mode::Audit),
            ("off", Mode::Off),
            ("bogus", Mode::Off),
            ("", Mode::Off),
        ] {
            assert_eq!(normalize_mode(text), mode, "{text}");
        }
    }

    #[test]
    fn only_reads_leave_the_state_alone() {
        assert!(!is_state_change("read"));
        assert!(["write", "interactive", "zzz", ""].map(is_state_change) == [true; 4]);
    }

    #[test]
    fn the_gate_needs_all_three_properties() {
        let action =
            |tainted, tier, sensitive| evaluate(tainted, tier, sensitive, Mode::Enforce).action();
        assert_eq!(action(true, "write", true), "gate");
        assert_eq!(action(true, "read", true), "proceed");
        assert_eq!(action(true, "write", false), "proceed");
        assert_eq!(action(false, "write", true), "proceed");
        assert_eq!(evaluate(true, "write", true, Mode::Off).action(), "proceed");
        assert_eq!(
            evaluate(true, "write", true, Mode::Audit)
                .to_dict()
                .to_string(),
            r#"{"properties":{"untrusted_input":true,"sensitive_access":true,"state_change":true},"count":3,"all_three":true,"mode":"audit","action":"audit"}"#
        );
    }
}
