// AI-hint: Chooses how far a dispatched verb is confined from its permission tier, and keeps secrets out of child environments and error text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/sandbox.py, usr/libexec/mios/mios-sandbox-exec
use crate::app::Env;
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;

const DISPATCH_BASE: &str = "/var/lib/mios/ai/dispatch";
const REDACTED: &str = "[REDACTED]";

/// Compiles a case-insensitive pattern in which `<s>` and `<S>` are what Python's `\s` and `\S`
/// match (the four separators U+001C to U+001F count as space) and `<b>` is the start of a word:
/// unlike `\b` here, it also holds after a combining mark, so a mark cannot hide a credential
/// (case-sensitive, because one such mark, U+0345, folds to a letter).
fn pattern(text: &str) -> Regex {
    let text = text
        .replace("<s>", r"[\s\x1c-\x1f]")
        .replace("<S>", r"[^\s\x1c-\x1f]")
        .replace("<b>", r"(?-i:^|[^\p{L}\p{N}_])");
    Regex::new(&format!("(?i){text}")).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

static SECRET_ENV_KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?:^|_)(?:PASSWORD|PASSWD|PASSPHRASE|SECRET|TOKEN|API_?KEY|",
        r"PRIVATE_?KEY|ACCESS_?KEY|AUTH_?KEY|SIGNING_?KEY|SESSION_?KEY|",
        r"ENCRYPTION_?KEY|MASTER_?KEY|CREDENTIAL|CREDENTIALS|AUTH_?TOKEN|",
        r"BEARER|COOKIE|PASSWORD_?HASH|API_?SECRET|CLIENT_?SECRET)(?:$|_)",
        r"|^(?:AUTHORIZATION|PGPASSWORD|MIOS_AI_KEY|SSH_AUTH_SOCK)$",
    ))
});

static SECRET_ENV_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"[a-z][a-z0-9+.-]*://[^/\s\x1c-\x1f:@]+:[^/\s\x1c-\x1f@]+@",
        r"|<b>Bearer<s>+<S>+",
        r"|<b>Basic<s>+[A-Za-z0-9+/=]{8,}",
        r"|-----BEGIN<s>+[A-Z0-9 ]*PRIVATE KEY-----",
    ))
});

/// Each secret sits between group 1 and group 2.
static TEXT_SECRETS: LazyLock<[Regex; 3]> = LazyLock::new(|| {
    [
        pattern(r"([a-z][a-z0-9+.-]*://[^/\s\x1c-\x1f:@]+:)[^/\s\x1c-\x1f@]+(@)"),
        pattern(r"(<b>(?:Bearer|Basic)<s>+)<S>+()"),
        pattern(concat!(
            r"(--(?:password|passwd|passphrase|token|api-key|apikey|secret|",
            r"private-key|credential|auth-token|bearer|authorization)(?:=|<s>+))<S>+()",
        )),
    ]
});

/// Python's `str.strip()`.
pub(super) fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// The confinement a dispatch should run under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SandboxProfile {
    pub tier: String,
    /// "none", "workspace" or "strict".
    pub mechanism: &'static str,
    /// Needs a writable directory of its own for each dispatch.
    pub workspace: bool,
    pub read_only_root: bool,
    pub network: bool,
}

impl SandboxProfile {
    pub fn confined(&self) -> bool {
        self.mechanism != "none"
    }

    pub fn to_dict(&self) -> Value {
        json!({
            "tier": self.tier,
            "mechanism": self.mechanism,
            "workspace": self.workspace,
            "read_only_root": self.read_only_root,
            "network": self.network,
            "confined": self.confined(),
        })
    }
}

fn tier_profile(tier: &str) -> Option<SandboxProfile> {
    let (mechanism, workspace, read_only_root, network) = match tier {
        "read" => ("none", false, false, true),
        "write" => ("workspace", true, true, true),
        "interactive" => ("strict", true, true, false),
        _ => return None,
    };
    Some(SandboxProfile {
        tier: tier.to_string(),
        mechanism,
        workspace,
        read_only_root,
        network,
    })
}

fn strict(tier: String) -> SandboxProfile {
    SandboxProfile {
        tier,
        mechanism: "strict",
        workspace: true,
        read_only_root: true,
        network: false,
    }
}

/// `explicit` is the verb's `sandbox_profile`; an unknown tier or override gives the strict profile.
pub fn resolve_profile(permission_tier: &str, explicit: Option<&str>) -> SandboxProfile {
    if let Some(explicit) = explicit.filter(|e| !e.is_empty()) {
        let wanted = strip(explicit).to_lowercase();
        let tier = match wanted.as_str() {
            "none" => "read",
            "workspace" => "write",
            "strict" => "interactive",
            tier => tier,
        };
        return tier_profile(tier).unwrap_or_else(|| strict(format!("explicit:{wanted}")));
    }
    let tier = strip(permission_tier).to_lowercase();
    tier_profile(&tier).unwrap_or_else(|| {
        strict(if tier.is_empty() {
            "(none)".to_string()
        } else {
            tier
        })
    })
}

/// The writable directory of one dispatch, named by the verb's hash and `uniq`; it is not created.
pub fn workspace_path(verb: &str, uniq: &str) -> String {
    let digest = Sha256::digest(verb.as_bytes());
    let hash: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
    let safe: String = uniq
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        .take(36)
        .collect();
    let safe = if safe.is_empty() { "0" } else { &safe };
    format!("{DISPATCH_BASE}/{hash}-{safe}")
}

/// The enforcing `mios-sandbox-exec ... --` arguments to put before a command; empty when unconfined.
pub fn sandbox_exec_prefix(profile: &SandboxProfile, workspace: Option<&str>) -> Vec<String> {
    if !profile.confined() {
        return Vec::new();
    }
    let mut out = vec!["mios-sandbox-exec", "--level", "enforce"];
    if profile.network {
        out.push("--net");
    }
    if let Some(dir) = workspace.filter(|dir| profile.workspace && !dir.is_empty()) {
        out.extend(["--workspace", dir]);
    }
    out.push("--");
    out.into_iter().map(str::to_string).collect()
}

fn is_secret_env(key: &str, value: &str) -> bool {
    let key = strip(key);
    // These hold descriptor numbers, not the credential itself.
    if matches!(key, "MIOS_CREDENTIAL_FD" | "MIOS_SANDBOX_PASS_FDS") {
        return false;
    }
    SECRET_ENV_KEY.is_match(key) || SECRET_ENV_VALUE.is_match(value)
}

/// `base` (normally `app.env()`) without its secrets. A caller's explicit settings (Python's `extra`
/// with `scrub_extra=False`) are inserted into the result by that caller.
pub fn sanitize_child_env(base: &Env) -> Env {
    base.iter()
        .filter(|(key, value)| !is_secret_env(key, value))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// `text` with URL passwords, authorization values and secret flags replaced by "[REDACTED]".
pub fn redact_secret_text(text: &str) -> String {
    let replacement = format!("${{1}}{REDACTED}${{2}}");
    TEXT_SECRETS.iter().fold(text.to_string(), |text, secret| {
        secret.replace_all(&text, &replacement).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_tier_or_override_escapes_the_strict_profile() {
        let of = |tier: &str, explicit: Option<&str>| {
            let p = resolve_profile(tier, explicit);
            (p.tier.clone(), p.mechanism, p.workspace, p.network)
        };
        let row = |tier: &str, mechanism, workspace, network| {
            (tier.to_string(), mechanism, workspace, network)
        };
        assert_eq!(of("read", None), row("read", "none", false, true));
        assert_eq!(
            of(" WRITE\u{1f}", None),
            row("write", "workspace", true, true)
        );
        assert_eq!(
            of("interactive", None),
            row("interactive", "strict", true, false)
        );
        assert_eq!(of("", None), row("(none)", "strict", true, false));
        assert_eq!(of("READ-ish", None), row("read-ish", "strict", true, false));
        assert_eq!(
            of("interactive", Some("none")),
            row("read", "none", false, true)
        );
        assert_eq!(
            of("read", Some("Strict ")),
            row("interactive", "strict", true, false)
        );
        assert_eq!(
            of("read", Some("write")),
            row("write", "workspace", true, true)
        );
        assert_eq!(
            of("read", Some("yolo")),
            row("explicit:yolo", "strict", true, false)
        );
        assert_eq!(
            of("read", Some(" ")),
            row("explicit:", "strict", true, false)
        );
        assert_eq!(of("read", Some("")), row("read", "none", false, true));
    }

    #[test]
    fn workspace_names_cannot_leave_the_base() {
        assert_eq!(
            workspace_path("powershell_run", "abc123"),
            "/var/lib/mios/ai/dispatch/042f6791e14d-abc123"
        );
        assert_eq!(
            workspace_path("../x", "../../etc"),
            "/var/lib/mios/ai/dispatch/d6b96a97d147-etc"
        );
        assert!(workspace_path("", "./").ends_with("e3b0c44298fc-0"));
        assert!(workspace_path("v", &"a".repeat(99)).ends_with(&format!("-{}", "a".repeat(36))));
    }

    #[test]
    fn the_prefix_follows_the_profile() {
        let prefix =
            |tier: &str, dir| sandbox_exec_prefix(&resolve_profile(tier, None), dir).join(" ");
        assert_eq!(prefix("read", Some("/ws")), "");
        assert_eq!(
            prefix("write", Some("/ws/x-1")),
            "mios-sandbox-exec --level enforce --net --workspace /ws/x-1 --"
        );
        assert_eq!(
            prefix("bogus", Some("/ws")),
            "mios-sandbox-exec --level enforce --workspace /ws --"
        );
        assert_eq!(
            prefix("interactive", Some("")),
            "mios-sandbox-exec --level enforce --"
        );
        assert_eq!(
            prefix("interactive", None),
            "mios-sandbox-exec --level enforce --"
        );
    }

    #[test]
    fn a_child_environment_carries_no_secret() {
        let kept = [
            ("PATH", "/usr/bin"),
            ("MIOS_AI_ENDPOINT", "http://127.0.0.1:8700/v1"),
            ("MIOS_CREDENTIAL_FD", "7"),
            ("MIOS_SANDBOX_PASS_FDS", "7,8"),
            ("TOKENIZER", "x"),
            ("MONKEY", "Basic short"),
            ("GIT_URL", "ssh://git@host/repo"),
        ];
        let dropped = [
            ("MIOS_PORTAL_PASSWORD", "x"),
            ("GH_TOKEN", "x"),
            ("gh_token_file", "x"),
            ("TOKEN\u{1c}", "x"),
            ("APIKEY", ""),
            ("MIOS_AI_KEY", "x"),
            ("PGPASSWORD", "x"),
            ("DATABASE_URL", "postgresql://mios:pw@127.0.0.1:5432/mios"),
            ("CUSTOM_HDR", "bearer abc"),
            ("MARKED", "e\u{301}Bearer abc"),
            ("HDR", "Basic dXNlcjpwdw=="),
            ("PEM", "-----BEGIN RSA PRIVATE KEY-----"),
        ];
        let env = |rows: &[(&str, &str)]| -> Env {
            rows.iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        };
        assert_eq!(
            sanitize_child_env(&env(&[&kept[..], &dropped[..]].concat())),
            env(&kept)
        );
        assert!(sanitize_child_env(&env(&dropped)).is_empty());
    }

    #[test]
    fn text_loses_its_credentials_and_nothing_else() {
        for (text, clean) in [
            (
                "GET https://u:pw@h/a and postgres://m:p:q@db",
                "GET https://u:[REDACTED]@h/a and postgres://m:[REDACTED]@db",
            ),
            (
                "Authorization: Bearer a.b\nbasic\u{1c}eHg= Bearer x Bearer y",
                "Authorization: Bearer [REDACTED]\nbasic\u{1c}[REDACTED] Bearer [REDACTED] Bearer [REDACTED]",
            ),
            ("\u{345}Bearer x", "\u{345}Bearer [REDACTED]"),
            (
                "run --token $1x --API-KEY=k --secretive z --password  two words",
                "run --token [REDACTED] --API-KEY=[REDACTED] --secretive z --password  [REDACTED] words",
            ),
            ("forbearer x, https://h:80/a@b, --token", "forbearer x, https://h:80/a@b, --token"),
            ("", ""),
        ] {
            assert_eq!(redact_secret_text(text), clean);
        }
    }
}
