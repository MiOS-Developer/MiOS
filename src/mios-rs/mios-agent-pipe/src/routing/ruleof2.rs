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
    use crate::{
        access::{
            hitl::{self, Gates, Verdict},
            hitlflow::pending_hash,
            policy::HitlApproved,
        },
        ctx,
        dispatch::dispatch_mios_verb,
        routing::dispatch_cmd::tests::app_with_every_field,
    };
    use sha2::{Digest, Sha256};
    use std::{
        sync::{Arc, Mutex},
        time::Duration,
    };

    #[test]
    fn only_all_three_properties_together_are_acted_on() {
        for (text, mode) in [
            (" ENFORCE ", Mode::Enforce),
            ("enforce", Mode::Enforce),
            ("audit", Mode::Audit),
            ("off", Mode::Off),
            ("bogus", Mode::Off),
            ("", Mode::Off),
        ] {
            assert_eq!(normalize_mode(text), mode, "{text:?}");
        }
        for (tier, changes) in [
            ("read", false),
            ("write", true),
            ("interactive", true),
            ("zzz", true),
            ("", true),
            // What a tier that is not text reads as.
            ("{'x': 1}", true),
            ("12345", true),
        ] {
            assert_eq!(is_state_change(tier), changes, "{tier:?}");
        }
        for (tainted, tier, sensitive, count) in [
            (true, "write", true, 3),
            (true, "12345", true, 3),
            (true, "read", true, 2),
            (true, "write", false, 2),
            (false, "write", true, 2),
            (false, "read", false, 0),
        ] {
            for (mode, violated) in [("off", "proceed"), ("audit", "audit"), ("enforce", "gate")] {
                let verdict = evaluate(tainted, tier, sensitive, normalize_mode(mode));
                let action = if count == 3 { violated } else { "proceed" };
                assert_eq!(
                    (verdict.count(), verdict.all_three(), verdict.action()),
                    (count, count == 3, action),
                    "{mode} {verdict:?}"
                );
            }
        }
        assert_eq!(
            evaluate(true, "write", true, Mode::Audit)
                .to_dict()
                .to_string(),
            r#"{"properties":{"untrusted_input":true,"sensitive_access":true,"state_change":true},"count":3,"all_three":true,"mode":"audit","action":"audit"}"#
        );
        let observing = Gates {
            ro2_block: true,
            in_tier_scope: true,
            ai_mode: "audit",
            ..Gates::default()
        };
        assert_eq!(hitl::decide(observing), Verdict::Block);
    }

    #[tokio::test]
    async fn a_dispatch_is_held_recorded_or_let_through() {
        const TOML: &str = r#"
            [ai]
            hitl_arbiter_fail = "open"
            hitl_arbiter_url = "http://127.0.0.1:1"
            [verbs]
            _defaults.section = "Test"
            both = {cmd = "both", permission = "write", sensitive = true}
            sees = {cmd = "sees", permission = "read", sensitive = true}
            writes = {cmd = "writes", permission = "write"}
        "#;
        let written = Arc::new(Mutex::new(String::new()));
        let log = written.clone();
        let sql = move |body: String| async move {
            let dirty = body.contains("tainted = true") && body.contains("session = dirty");
            log.lock().unwrap().push_str(&body);
            let rows = if dirty {
                json!([{"tool": "crawl"}])
            } else {
                json!([])
            };
            axum::Json(json!([{ "result": rows }]))
        };
        let database = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", database.local_addr().unwrap());
        let routes = axum::Router::new().route("/sql", axum::routing::post(sql));
        tokio::spawn(async move { axum::serve(database, routes).await });
        let down = "http://127.0.0.1:1";
        let pads = tempfile::tempdir().unwrap();
        let name = format!("mios-session-{:x}.sqlite", Sha256::digest("pad"));
        std::fs::write(pads.path().join(name), "").unwrap();
        // (case, mode, verb, session, database, approved, event)
        for (case, mode, verb, session, url, approved, event) in [
            (
                "all three",
                "enforce",
                "both",
                "dirty",
                &*url,
                false,
                "rule_of_two_block",
            ),
            ("approved", "enforce", "both", "dirty", &url, true, ""),
            (
                "no state change",
                "enforce",
                "sees",
                "dirty",
                &url,
                false,
                "",
            ),
            (
                "not sensitive",
                "enforce",
                "writes",
                "dirty",
                &url,
                false,
                "",
            ),
            ("untainted", "enforce", "both", "clean", &url, false, ""),
            // Untrusted text in the session's own scratchpad counts here too, with the other gate off.
            (
                "scratchpad",
                "enforce",
                "both",
                "pad",
                &url,
                false,
                "rule_of_two_block",
            ),
            ("scratchpad", "enforce", "sees", "pad", &url, false, ""),
            (
                "taint store down",
                "enforce",
                "both",
                "dirty",
                down,
                false,
                "",
            ),
            (
                "audit",
                "audit",
                "both",
                "dirty",
                &url,
                false,
                "rule_of_two_audit",
            ),
            ("off", "off", "both", "dirty", &url, false, ""),
        ] {
            written.lock().unwrap().clear();
            let env = [
                ("MIOS_SECURITY_RULE_OF_TWO_MODE", mode),
                ("MIOS_LAUNCHER_SOCK", "/nonexistent/launcher.sock"),
                ("MIOS_DB_URL", url),
                ("MIOS_SECURITY_QUARANTINE_MODE", "off"),
                ("MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE", "on"),
                (
                    "MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR",
                    pads.path().to_str().unwrap(),
                ),
                ("MIOS_PGVECTOR_ENABLE", "false"),
            ];
            let app = app_with_every_field(TOML, &env);
            let args = json!({"k": "v"});
            let result = ctx::scope(async {
                if approved {
                    ctx::set(HitlApproved(pending_hash(verb, &args)));
                }
                dispatch_mios_verb(&app, verb, &args, Some(session)).await
            });
            let result = result.await.unwrap();
            assert_eq!(result["success"], false, "{case}");
            if event == "rule_of_two_block" {
                assert_eq!(result["rule_of_two_blocked"], true, "{case}");
                assert_eq!(result["hitl_pending"], true, "{case}");
            } else {
                assert_eq!(result.get("rule_of_two_blocked"), None, "{case}");
                let reached = "broker socket missing at /nonexistent/launcher.sock";
                assert_eq!(result["stderr"], reached, "{case}");
            }
            for _ in 0..500 {
                if written.lock().unwrap().contains(event) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            if url != down {
                let verdict = if event == "rule_of_two_block" {
                    "hitl"
                } else {
                    "allow"
                };
                let decided = format!("{verb} -> {verdict}");
                for _ in 0..500 {
                    if written.lock().unwrap().contains(&decided) {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                assert!(
                    written.lock().unwrap().contains(&decided),
                    "{case}: {decided}"
                );
            }
            let written = written.lock().unwrap();
            for kind in ["rule_of_two_block", "rule_of_two_audit"] {
                assert_eq!(written.contains(kind), kind == event, "{case}: {written}");
            }
            // Switched off, the gate does not even ask where the session has been.
            let asked = mode != "off" && url != down;
            assert_eq!(written.contains("tainted = true"), asked, "{case}");
        }
    }
}
