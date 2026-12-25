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
    use crate::{
        access::{
            firewall::{classify_verb_taint, is_external_url},
            hitlflow::pending_hash,
            policy::{hitl_block_reason, stub, HitlApproved},
        },
        app::App,
        context::scratchpad::has_tainted,
        ctx,
        dispatch::{dispatch_mios_verb, dispatch_mios_verb_inner},
        transport::mcp_gateway::put_test_tool,
    };
    use sha2::{Digest, Sha256};

    #[test]
    fn every_tier_mode_and_verb_has_its_verdict() {
        // What a tainted session does with a verb of this tier, sensitive or not.
        for (tier, sensitive, privileged) in [
            ("read", false, false),
            ("read", true, true),
            ("write", false, true),
            ("write", true, true),
            ("interactive", false, true),
            ("interactive", true, true),
            ("bogus", false, true),
            ("bogus", true, true),
            ("12345", false, true),
            ("", false, true),
        ] {
            for (mode, caught) in [
                ("off", "proceed"),
                ("audit", "audit"),
                ("enforce", "gate"),
                ("ENFORCE", "gate"),
                ("garbage", "proceed"),
                ("", "proceed"),
            ] {
                for tainted in [false, true] {
                    let verdict = evaluate(tainted, tier, sensitive, normalize_mode(mode));
                    let bites = tainted && privileged;
                    assert_eq!(
                        (verdict.privileged(), verdict.bites(), verdict.action()),
                        (privileged, bites, if bites { caught } else { "proceed" }),
                        "{tier:?} {sensitive} {mode:?} {tainted}"
                    );
                }
            }
        }
        for (tier, mode, text) in [
            (
                "read",
                Mode::Audit,
                r#"{"properties":{"untrusted_input":true,"sensitive_access":true,"state_change":false},"privileged":true,"bites":true,"mode":"audit","action":"audit"}"#,
            ),
            (
                "write",
                Mode::Enforce,
                r#"{"properties":{"untrusted_input":true,"sensitive_access":true,"state_change":true},"privileged":true,"bites":true,"mode":"enforce","action":"gate"}"#,
            ),
        ] {
            let verdict = evaluate(true, tier, true, mode);
            assert_eq!(verdict.to_dict().to_string(), text, "{tier} {mode:?}");
        }

        // The human gate by mode and threshold: what it holds, this one gates too, and more.
        const TIERS: [&str; 4] = ["read", "write", "interactive", "bogus"];
        let verbs: String = TIERS
            .map(|tier| format!("[verbs.v_{tier}]\nsection = 't'\npermission = '{tier}'\n"))
            .concat();
        for (mode, threshold, held) in [
            ("block", "read", &TIERS[..]),
            ("block", "write", &TIERS[1..]),
            ("block", "interactive", &TIERS[2..]),
            ("audit", "read", &[]),
            ("audit", "write", &[]),
            ("audit", "interactive", &[]),
            ("off", "read", &[]),
            ("off", "write", &[]),
            ("off", "interactive", &[]),
        ] {
            let ai = format!("[ai]\nhitl_mode = '{mode}'\nhitl_threshold = '{threshold}'\n");
            let app = App::for_test(&format!("{ai}{verbs}"), &[]);
            for tier in TIERS {
                let blocked = hitl_block_reason(&app, &format!("v_{tier}"), None).is_some();
                assert_eq!(
                    blocked,
                    held.contains(&tier),
                    "{mode} from {threshold}: {tier}"
                );
                if blocked && threshold == "interactive" {
                    let action = evaluate(true, tier, false, Mode::Enforce).action();
                    assert_eq!(action, "gate", "{tier}");
                }
            }
        }

        let app = App::for_test(
            "[security]\nprovenance_taint = true\ntaint_verbs = ['web_fetch']\n\
             allowlist_hosts = ['allow.example.com']",
            &[],
        );
        put_test_tool(&app, "mcp.tainted", json!({"taint": "web"}));
        put_test_tool(&app, "mcp.clean", json!({}));
        let reason = |tool: &str, args: Option<&Value>| {
            let (tainted, reason) = classify_verb_taint(&app, tool, args);
            assert_eq!(tainted, !reason.is_empty(), "{tool}");
            reason
        };
        for (tool, args, why) in [
            ("powershell_run", json!({}), "powershell_output"),
            (
                "text_view",
                json!({"path": "/etc/shadow"}),
                "text_view_system:/etc/",
            ),
            ("text_view", json!({"path": "/home/x"}), ""),
            ("mcp.tainted", json!({}), "mcp_web:mcp.tainted"),
            ("mcp.clean", json!({}), ""),
            ("web_fetch", json!({}), "web_fetch_external"),
            ("read_file", Value::Null, ""),
            ("open_url", Value::Null, ""),
        ] {
            assert_eq!(reason(tool, Some(&args)), why, "{tool} {args}");
        }
        assert_eq!(reason("open_url", None), "");
        for (url, external) in [
            ("", false),
            ("http://example.com/x", true),
            ("https://example.com/", true),
            ("https://a.b.c:8443/p", true),
            ("http://localhost/", false),
            ("http://127.0.0.1:8700/v1", true),
            ("http://svc.local/", false),
            ("http://nas.lan/", false),
            ("http://x.internal", false),
            ("http://[::1]/", false),
            ("file:///etc/passwd", false),
            ("not a url", false),
            ("http://", false),
            ("ftp://ftp.example.org", true),
            ("//evil.example.com", true),
            ("http://allow.example.com/", false),
            ("http://%zz", false),
            ("http://[", true),
            ("\0", false),
            ("http://a.b:99999999", true),
        ] {
            assert_eq!(is_external_url(&app, url), external, "{url:?}");
            let why = if external { "external_open_url:" } else { "" };
            let why = format!("{why}{}", if external { url } else { "" });
            assert_eq!(reason("open_url", Some(&json!({"url": url}))), why);
        }
        // No text at all makes the check fail.
        let letters: Vec<char> = "ab./:@[]%\\ \0é-_?#0123456789".chars().collect();
        let mut seed = 1768_u32;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as usize % below
        };
        for _ in 0..500 {
            let url: String = (0..random(25))
                .map(|_| letters[random(letters.len())])
                .collect();
            let _: bool = is_external_url(&app, &url);
        }
    }

    #[tokio::test]
    async fn a_caught_call_reaches_the_broker_through_neither_entry() {
        const VERBS: &str = "[verbs]\n_defaults.section = 't'\n\
            read = {cmd = 'x', permission = 'read', sensitive = true}\n\
            write = {cmd = 'x', permission = 'write'}\n\
            both = {cmd = 'x', permission = 'write', sensitive = true}\n\
            plain = {cmd = 'x', permission = 'read'}\n";
        let pads = tempfile::tempdir().unwrap();
        let pads_at = pads.path().to_str().unwrap();
        let name = format!("mios-session-{:x}.sqlite", Sha256::digest("pad"));
        std::fs::write(pads.path().join(name), "").unwrap();
        let args = json!({"k": "v"});
        // The approved verb is let through; "gone" has no database to ask about its taint.
        for (mode, tool, session, approved, held) in [
            ("enforce", "read", "dirty", "", true),
            ("enforce", "write", "dirty", "", true),
            ("enforce", "both", "dirty", "", true),
            ("enforce", "plain", "dirty", "", false),
            ("enforce", "both", "clean", "", false),
            ("enforce", "read", "clean", "", false),
            ("enforce", "both", "dirty", "both", false),
            ("enforce", "both", "dirty", "write", true),
            ("enforce", "both", "gone", "", false),
            // The session's own scratchpad holds untrusted text.
            ("enforce", "both", "pad", "", true),
            ("enforce", "plain", "pad", "", false),
            ("audit", "read", "dirty", "", false),
            ("off", "both", "dirty", "", false),
        ] {
            let (db, seen) = stub::serve(|_, body| {
                let dirty = body.contains("FROM tool_call") && body.contains("session = dirty");
                let row = r#"[{"result": [{"tool": "crawl", "taint_reason": "crawl_external"}]}]"#;
                (200, if dirty { row } else { "[]" }.into())
            })
            .await;
            let db = match session {
                "gone" => "http://127.0.0.1:1",
                _ => &db,
            };
            let app = App::for_test(
                VERBS,
                &[
                    ("MIOS_SECURITY_QUARANTINE_MODE", mode),
                    ("MIOS_SECURITY_RULE_OF_TWO_MODE", "off"),
                    ("MIOS_CONVERGE_MEMORY_SQLITE_VEC_ENABLE", "on"),
                    ("MIOS_CONVERGE_MEMORY_SCRATCHPAD_DIR", pads_at),
                    ("MIOS_LAUNCHER_SOCK", "/nonexistent/launcher.sock"),
                    ("MIOS_PGVECTOR_ENABLE", "false"),
                    ("MIOS_DB_URL", db),
                ],
            );
            assert_eq!(has_tainted(&app, session, pads_at).await, session == "pad");
            let (inner, public) = ctx::scope(async {
                if !approved.is_empty() {
                    ctx::set(HitlApproved(pending_hash(approved, &args)));
                }
                (
                    dispatch_mios_verb_inner(&app, tool, &args, Some(session)).await,
                    dispatch_mios_verb(&app, tool, &args, Some(session)).await,
                )
            })
            .await;
            for (entry, result) in [("inner", inner.unwrap()), ("public", public.unwrap())] {
                let case = format!("{mode} {tool} {session} {approved:?} {entry}: {result}");
                assert_eq!(result["success"], false, "{case}");
                let broker = result["stderr"]
                    .as_str()
                    .is_some_and(|why| why.starts_with("broker socket missing"));
                assert_eq!(broker, !held, "{case}");
                for flag in ["quarantine_blocked", "hitl_pending"] {
                    assert_eq!(result[flag] == true, held, "{flag} {case}");
                }
            }
            if session == "gone" {
                continue;
            }
            let verdict = if held { "hitl" } else { "allow" };
            let summary = format!("{tool} -> {verdict}");
            let payload = format!(r#""verdict": "{verdict}""#);
            stub::sent(&seen, &["firewall_decision", &summary, &payload]).await;
            let written = |kind: &str| seen.lock().unwrap().iter().any(|sql| sql.contains(kind));
            match (held, mode) {
                (true, _) => stub::sent(&seen, &["quarantine_block"]).await,
                (_, "audit") => stub::sent(&seen, &["quarantine_audit"]).await,
                _ => assert!(!written("quarantine_audit"), "{mode} {tool} {session}"),
            }
            assert!(held || !written("quarantine_block"), "{mode} {tool}");
            // Switched off, the gate does not even ask where the session has been.
            assert_eq!(written("tainted = true"), mode != "off", "{mode} {tool}");
        }
    }
}
