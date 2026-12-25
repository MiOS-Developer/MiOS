// AI-hint: Tells a high-consequence prompt from an ordinary one and turns a finished deliberation into its Decision Packet.
// AI-related: usr/lib/mios/agent-pipe/mios_deliberate.py, src/mios-rs/mios-agent-pipe/src/routing/dci.rs
use crate::py;
use fancy_regex::Regex;
use serde_json::{json, Value};
use std::sync::LazyLock;

/// The operations that need a deliberation when `[dci].consequential_patterns` names none.
const DEFAULT_CONSEQUENTIAL_PATTERNS: [&str; 4] = [
    r"\b(delete|remove|wipe|erase|format|destroy|drop|truncate|purge)\b",
    r"\b(rm\s+-rf|mkfs|dd\s+if=|git\s+push|force[- ]push|reset\s+--hard)\b",
    r"\b(deploy|publish|release|install|uninstall|upgrade|reboot|shutdown|bootc\s+switch|bootc\s+upgrade|daemon-reload|systemctl\s+(stop|disable|mask))\b",
    r"\b(production|prod|credentials?|secrets?|passwords?|api[- ]keys?|firewall|kernel\s+args?|partition)\b",
];
static DEFAULTS: LazyLock<Vec<Regex>> =
    LazyLock::new(|| consequential_patterns(DEFAULT_CONSEQUENTIAL_PATTERNS));

/// What a deliberation decided, what stayed contested, and when to reopen it.
#[derive(Clone, Debug, PartialEq)]
pub struct DecisionPacket {
    pub session_id: String,
    pub chosen_actions: Vec<String>,
    pub residual_objections: Vec<String>,
    pub reopen_conditions: Vec<String>,
    pub round_count: i64,
    /// 0.0 to 1.0
    pub consensus_score: f64,
}

impl DecisionPacket {
    pub fn to_dict(&self) -> Value {
        json!({
            "session_id": self.session_id,
            "chosen_actions": self.chosen_actions,
            "residual_objections": self.residual_objections,
            "reopen_conditions": self.reopen_conditions,
            "round_count": self.round_count,
            "consensus_score": self.consensus_score,
        })
    }
}

/// The patterns, compiled to ignore case; one that does not compile is passed over.
pub fn consequential_patterns<T: AsRef<str>>(patterns: impl IntoIterator<Item = T>) -> Vec<Regex> {
    patterns
        .into_iter()
        .filter_map(|text| Regex::new(&format!("(?i){}", text.as_ref())).ok())
        .collect()
}

/// True when the text names a high-consequence operation. `patterns` replaces the built-in ones.
pub fn is_consequential(text: &str, patterns: Option<&[Regex]>) -> bool {
    // Python's IGNORECASE also takes the dotted capital and the dotless small i for an i.
    let plain = text.replace(['\u{130}', '\u{131}'], "i");
    !text.is_empty()
        && patterns.unwrap_or(&DEFAULTS).iter().any(|pattern| {
            [text, &plain]
                .iter()
                .any(|text| pattern.is_match(text).unwrap_or(false))
        })
}

/// The packet of a `run_dci_flow` result.
pub fn packet_from_flow(result: &Value, session_id: &str) -> DecisionPacket {
    let decision = &result["decision"];
    let decided = py::truthy(decision);
    let dissents = result["dissents"].as_array().map_or(&[][..], Vec::as_slice);
    let converged = py::truthy(&result["converged"]);
    let mut reopen_conditions = vec!["Reopen if critical safety objection raised.".to_owned()];
    if !converged {
        reopen_conditions.push("Reopen: deliberation did not converge.".to_owned());
    }
    DecisionPacket {
        session_id: session_id.to_owned(),
        chosen_actions: Some(py::str_or_empty(&decision["content"]))
            .filter(|content| !content.is_empty())
            .into_iter()
            .collect(),
        residual_objections: dissents
            .iter()
            .map(|dissent| py::head(&py::str_or_empty(&dissent["content"]), 500).to_owned())
            .collect(),
        reopen_conditions,
        round_count: py::int(&result["rounds_used"]).unwrap_or(0),
        consensus_score: match (decided, dissents.is_empty(), converged) {
            (false, ..) => 0.0,
            (true, true, true) => 1.0,
            (true, true, false) => 0.75,
            (true, false, _) => 0.5,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_high_consequence_prompt_is_told_from_an_ordinary_one() {
        let own = consequential_patterns(["(", r"\bsail(?=ing)"]);
        assert_eq!(own.len(), 1, "a pattern that does not compile is left out");
        let none = consequential_patterns(["("]);
        for (patterns, text, expected) in [
            (None, "delete the production database", true),
            (None, "please RM  -RF the cache", true),
            (None, "systemctl mask foo", true),
            (None, "rotate the API keys", true),
            (None, "dd if=disk.img", true),
            (None, "run bootc switch", true),
            (None, "force-push it", true),
            (None, "\u{130}NSTALL it", true),
            (None, "", false),
            (None, "what is the weather", false),
            (None, "undeleted information", false),
            (None, "systemctl status foo", false),
            // The closing word boundary keeps a path after `if=` out.
            (None, "dd if=/dev/zero", false),
            // The operator's patterns replace the built-in ones, even when none of them compiles.
            (Some(&own[..]), "go SAILING", true),
            (Some(&own[..]), "delete everything", false),
            (Some(&none[..]), "delete everything", false),
        ] {
            let own = patterns.map(<[Regex]>::len);
            assert_eq!(is_consequential(text, patterns), expected, "{own:?} {text}");
        }
    }

    #[test]
    fn a_packet_scores_agreement_and_keeps_objections() {
        let long = "\u{e9}".repeat(600);
        let safety = "Reopen if critical safety objection raised.";
        let open = "Reopen: deliberation did not converge.";
        for (label, flow, chosen, objections, reopen, rounds, score) in [
            (
                "contested",
                json!({"decision": {"content": "proceed with backup first"}, "converged": true,
                       "dissents": [{"content": long}, {"content": null}], "rounds_used": 2}),
                json!(["proceed with backup first"]),
                json!(["\u{e9}".repeat(500), ""]),
                json!([safety]),
                2,
                0.5,
            ),
            (
                "agreed",
                json!({"decision": {"content": "go"}, "converged": true}),
                json!(["go"]),
                json!([]),
                json!([safety]),
                0,
                1.0,
            ),
            (
                "a fallback without words",
                json!({"decision": {"act": "bridge"}, "converged": false}),
                json!([]),
                json!([]),
                json!([safety, open]),
                0,
                0.75,
            ),
            (
                "no decision",
                json!({"decision": null, "converged": false, "rounds_used": 3}),
                json!([]),
                json!([]),
                json!([safety, open]),
                3,
                0.0,
            ),
        ] {
            assert_eq!(
                packet_from_flow(&flow, "s9").to_dict(),
                json!({"session_id": "s9", "chosen_actions": chosen, "residual_objections": objections,
                       "reopen_conditions": reopen, "round_count": rounds, "consensus_score": score}),
                "{label}"
            );
        }
    }
}
