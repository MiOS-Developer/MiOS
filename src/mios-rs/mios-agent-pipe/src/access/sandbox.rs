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
    use std::{
        collections::BTreeMap,
        io::Write,
        os::{fd::AsRawFd, unix::process::CommandExt},
        path::Path,
        process::{Command, Output},
    };

    #[test]
    fn a_verb_is_confined_by_its_tier_and_secrets_stay_out() {
        const FREE: (&str, bool, bool, bool) = ("none", false, false, true);
        const WORKSPACE: (&str, bool, bool, bool) = ("workspace", true, true, true);
        const STRICT: (&str, bool, bool, bool) = ("strict", true, true, false);
        for (tier, explicit, named, want) in [
            ("read", None, "read", FREE),
            (" WRITE\u{1f}", None, "write", WORKSPACE),
            ("interactive", None, "interactive", STRICT),
            ("", None, "(none)", STRICT),
            ("supervisor", None, "supervisor", STRICT),
            ("READ-ish", None, "read-ish", STRICT),
            ("interactive", Some("none"), "read", FREE),
            ("read", Some("Strict "), "interactive", STRICT),
            ("read", Some("write"), "write", WORKSPACE),
            ("read", Some("yolo"), "explicit:yolo", STRICT),
            ("read", Some(" "), "explicit:", STRICT),
            ("read", Some(""), "read", FREE),
        ] {
            let (mechanism, workspace, read_only_root, network) = want;
            assert_eq!(
                resolve_profile(tier, explicit).to_dict(),
                json!({"tier": named, "mechanism": mechanism, "workspace": workspace,
                    "read_only_root": read_only_root, "network": network,
                    "confined": mechanism != "none"}),
                "{tier:?} {explicit:?}"
            );
        }

        let long = "a".repeat(99);
        for (verb, uniq, name) in [
            ("powershell_run", "abc123", "042f6791e14d-abc123"),
            ("../x", "../../etc", "d6b96a97d147-etc"),
            ("", "./", "e3b0c44298fc-0"),
            ("", &long, &format!("e3b0c44298fc-{}", &long[..36])),
        ] {
            let path = format!("/var/lib/mios/ai/dispatch/{name}");
            assert_eq!(workspace_path(verb, uniq), path, "{verb:?} {uniq:?}");
        }

        for (tier, workspace, prefix) in [
            ("read", Some("/ws"), ""),
            (
                "write",
                Some("/ws/x-1"),
                "mios-sandbox-exec --level enforce --net --workspace /ws/x-1 --",
            ),
            (
                "interactive",
                Some("/ws"),
                "mios-sandbox-exec --level enforce --workspace /ws --",
            ),
            (
                "bogus",
                Some("/ws"),
                "mios-sandbox-exec --level enforce --workspace /ws --",
            ),
            (
                "interactive",
                Some(""),
                "mios-sandbox-exec --level enforce --",
            ),
            ("interactive", None, "mios-sandbox-exec --level enforce --"),
        ] {
            let got = sandbox_exec_prefix(&resolve_profile(tier, None), workspace).join(" ");
            assert_eq!(got, prefix, "{tier} {workspace:?}");
        }

        for (key, value, kept) in [
            ("PATH", "/usr/bin", true),
            ("MIOS_AI_ENDPOINT", "http://127.0.0.1:8700/v1", true),
            ("MIOS_PORTS_MCP", "8770", true),
            ("MIOS_CREDENTIAL_FD", "7", true),
            ("MIOS_SANDBOX_PASS_FDS", "7,8", true),
            ("TOKENIZER", "x", true),
            ("MONKEY", "Basic short", true),
            ("GIT_URL", "ssh://git@host/repo", true),
            ("MIOS_PORTAL_PASSWORD", "x", false),
            ("GH_TOKEN", "x", false),
            ("gh_token_file", "x", false),
            ("LEAKED_TOKEN", "x", false),
            ("INJECTED_API_KEY", "x", false),
            ("TOKEN\u{1c}", "x", false),
            ("APIKEY", "", false),
            ("MIOS_AI_KEY", "x", false),
            ("PGPASSWORD", "x", false),
            (
                "DATABASE_URL",
                "postgresql://mios:pw@127.0.0.1:5432/mios",
                false,
            ),
            ("CUSTOM_HDR", "bearer abc", false),
            ("MARKED", "e\u{301}Bearer abc", false),
            ("HDR", "Basic dXNlcjpwdw==", false),
            ("PEM", "-----BEGIN RSA PRIVATE KEY-----", false),
        ] {
            let env = Env::from_iter([(key.to_string(), value.to_string())]);
            let want = if kept { env.clone() } else { Env::default() };
            assert_eq!(sanitize_child_env(&env), want, "{key}={value}");
        }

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
            assert_eq!(redact_secret_text(text), clean, "{text:?}");
        }
    }

    /// Runs a script of this tree with `env` alone.
    fn bash(script: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
        let mut command = Command::new("bash");
        command.arg(script).args(args).env_clear();
        command
            .env("PATH", "/usr/bin:/bin")
            .envs(env.iter().copied());
        command
    }

    fn texts(output: &Output) -> (String, String) {
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (text(&output.stdout), text(&output.stderr))
    }

    /// The two programs that commands are put behind, run as they are in the tree.
    #[test]
    fn the_wrappers_pass_on_neither_secrets_nor_descriptors_nor_forbidden_paths() {
        let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/libexec/mios");
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name).to_str().unwrap().to_owned();

        let log = at("sandbox.log");
        let mut passed = tempfile::tempfile().unwrap();
        passed.write_all(b"ok-pass-fd").unwrap();
        std::io::Seek::rewind(&mut passed).unwrap();
        let probe = "[ -e /proc/self/fd/957 ] && echo leaked; cat <&958; echo; env";
        let args = [
            "--level",
            "observe",
            "--workspace",
            &at(""),
            "--",
            "bash",
            "-c",
            probe,
            "bash",
            "--token=cred-secret",
            "https://u:url-secret@127.0.0.1/x",
        ];
        let env = [
            ("MIOS_SANDBOX_LOG", &*log),
            ("MIOS_SANDBOX_PASS_FDS", "958"),
            ("MIOS_AI_ENDPOINT", "http://127.0.0.1:8700/v1"),
            ("MIOS_PORTAL_PASSWORD", "env-secret"),
            ("GH_TOKEN", "env-secret"),
            ("DATABASE_URL", "postgresql://u:url-secret@127.0.0.1/db"),
        ];
        let mut command = bash(&tree.join("mios-sandbox-exec"), &args, &env);
        // High numbers: the test program itself has many low ones open, and overwriting one of those breaks the start.
        let from = passed.as_raw_fd();
        // SAFETY: dup2 may be called between fork and exec, and only the child's descriptors change.
        unsafe {
            command.pre_exec(move || {
                for to in [957, 958] {
                    if libc::dup2(from, to) < 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            })
        };
        let output = command.output().unwrap();
        let (out, err) = texts(&output);
        assert!(output.status.success(), "{err}");
        let (first, rest) = out.split_once('\n').unwrap();
        assert_eq!(first, "ok-pass-fd", "957 is closed and 958 is not");
        let kept: BTreeMap<_, _> = rest
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        assert_eq!(kept["MIOS_AI_ENDPOINT"], "http://127.0.0.1:8700/v1");
        for name in ["MIOS_PORTAL_PASSWORD", "GH_TOKEN", "DATABASE_URL"] {
            assert!(!kept.contains_key(name), "{name}");
        }
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(
            logged.contains("--token=[REDACTED] https://u:[REDACTED]@127.0.0.1/x"),
            "{logged}"
        );
        assert!(!format!("{logged}{rest}").contains("-secret"), "{out}");

        // The gatekeeper of the MCP servers, away from any installed file.
        let runner = std::fs::read_to_string(tree.join("mcp-server-runner")).unwrap();
        std::fs::write(at("paths.sh"), ":\n").unwrap();
        let place = |name: &str, paths: &str| {
            let text = runner
                .replace("/usr/lib/mios/paths.sh", paths)
                .replace("/usr/libexec/mios/mios-resolver", "/nonexistent/resolver");
            let script = folder.path().join(name).join("a/runner");
            std::fs::create_dir_all(script.parent().unwrap()).unwrap();
            std::fs::write(&script, text).unwrap();
            script
        };
        let whole = place("whole", &at("paths.sh"));
        let bare = place("bare", &at("absent/paths.sh"));
        let blocked = "directory traversal blocked by MCP gatekeeper";
        for (script, port, arg, why) in [
            (&whole, "8770", "/var/lib/mios/ai/data.json", ""),
            (&whole, "8770", "../../etc/passwd", blocked),
            (&whole, "8770", "/etc/shadow", blocked),
            (&whole, "", "x", "MIOS_PORTS_MCP is unset"),
            (&bare, "8770", "x", "paths.sh not found"),
        ] {
            let logs = at("logs");
            let env = [
                ("MIOS_AI_ENDPOINT", "http://localhost:1/v1"),
                ("MIOS_MCP_LOG_DIR", &*logs),
                ("MIOS_PORTS_MCP", port),
            ];
            let say = "echo $MIOS_PORTS_MCP $0";
            let output = bash(script, &["sh", "-c", say, arg], &env)
                .output()
                .unwrap();
            let (out, err) = texts(&output);
            let runs = why.is_empty();
            let want = if runs {
                format!("8770 {arg}\n")
            } else {
                String::new()
            };
            assert_eq!(
                (output.status.success(), out),
                (runs, want),
                "{port:?} {arg}: {err}"
            );
            assert!(err.contains(why), "{port:?} {arg}: {err}");
        }
    }
}
