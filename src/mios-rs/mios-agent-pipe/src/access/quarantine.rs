// AI-hint: The stricter injection gate: untrusted content in a session may not drive a sensitive read or a state change.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/quarantine.py, src/mios-rs/mios-agent-pipe/src/routing/ruleof2.rs
use crate::routing::ruleof2::is_state_change;
pub use crate::routing::ruleof2::{normalize_mode, Mode};
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuarantineVerdict {
    pub untrusted: bool,
    pub sensitive: bool,
    pub state_change: bool,
    pub mode: Mode,
}

impl QuarantineVerdict {
    pub fn privileged(&self) -> bool {
        self.sensitive || self.state_change
    }

    pub fn bites(&self) -> bool {
        self.untrusted && self.privileged()
    }

    /// "proceed", "audit" or "gate".
    pub fn action(&self) -> &'static str {
        self.mode.action(self.bites())
    }

    pub fn to_dict(&self) -> Value {
        json!({
            "properties": {
                "untrusted_input": self.untrusted,
                "sensitive_access": self.sensitive,
                "state_change": self.state_change,
            },
            "privileged": self.privileged(),
            "bites": self.bites(),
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
) -> QuarantineVerdict {
    QuarantineVerdict {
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
    fn untrusted_content_and_one_privilege_are_enough() {
        let action =
            |tainted, tier, sensitive| evaluate(tainted, tier, sensitive, Mode::Enforce).action();
        assert_eq!(action(true, "read", true), "gate");
        assert_eq!(action(true, "write", false), "gate");
        assert_eq!(action(true, "unknown", false), "gate");
        assert_eq!(action(true, "read", false), "proceed");
        assert_eq!(action(false, "write", true), "proceed");
        assert_eq!(evaluate(true, "write", true, Mode::Off).action(), "proceed");
        assert_eq!(
            evaluate(true, "read", true, Mode::Audit)
                .to_dict()
                .to_string(),
            r#"{"properties":{"untrusted_input":true,"sensitive_access":true,"state_change":false},"privileged":true,"bites":true,"mode":"audit","action":"audit"}"#
        );
    }
}
