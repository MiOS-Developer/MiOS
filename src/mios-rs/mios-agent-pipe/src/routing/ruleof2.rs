// AI-hint: The Rule-of-Two gate: untrusted input, sensitive access and a state change may not all meet in one tool call.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/ruleof2.py, src/mios-rs/mios-agent-pipe/src/access/quarantine.rs, src/mios-rs/mios-agent-pipe/src/access/sandbox.rs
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
    todo!("port")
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
