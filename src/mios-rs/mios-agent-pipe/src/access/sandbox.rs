// AI-hint: Chooses how far a dispatched verb is confined from its permission tier, and keeps secrets out of child environments and error text.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/sandbox.py, usr/libexec/mios/mios-sandbox-exec
use crate::app::Env;
use serde_json::{json, Value};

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

/// `explicit` is the verb's `sandbox_profile`; an unknown tier or override gives the strict profile.
pub fn resolve_profile(permission_tier: &str, explicit: Option<&str>) -> SandboxProfile {
    todo!("port")
}

/// The writable directory of one dispatch, named by the verb's hash and `uniq`; it is not created.
pub fn workspace_path(verb: &str, uniq: &str) -> String {
    todo!("port")
}

/// The enforcing `mios-sandbox-exec ... --` arguments to put before a command; empty when unconfined.
pub fn sandbox_exec_prefix(profile: &SandboxProfile, workspace: Option<&str>) -> Vec<String> {
    todo!("port")
}

/// `base` (normally `app.env()`) without its secrets. A caller's explicit settings (Python's `extra`
/// with `scrub_extra=False`) are inserted into the result by that caller.
pub fn sanitize_child_env(base: &Env) -> Env {
    todo!("port")
}

/// `text` with URL passwords, authorization values and secret flags replaced by "[REDACTED]".
pub fn redact_secret_text(text: &str) -> String {
    todo!("port")
}
