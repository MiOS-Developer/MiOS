// AI-hint: The pure decision whether a caller's rules permit one tool: denied and allowed names, and a ceiling on the permission tier.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/pdp.py, src/mios-rs/mios-agent-pipe/src/access/policy.rs
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub allow: bool,
    /// The clause that decided.
    pub rule: &'static str,
    /// Why it was refused; "" when allowed.
    pub reason: String,
}

/// One tool and the rules of one caller.
#[derive(Clone, Copy, Debug)]
pub struct Check<'a> {
    pub name: &'a str,
    pub in_catalog: bool,
    pub verb_perm: &'a str,
    pub denied: &'a BTreeSet<String>,
    /// Empty permits every name.
    pub allowed: &'a BTreeSet<String>,
    /// From `resolve_ceiling`.
    pub ceiling_rank: Option<usize>,
    pub tiers: &'a [String],
    /// Refuse a tool outside the catalogue instead of letting it pass.
    pub catalog_only: bool,
}

/// Position of `perm` in `tiers` (safest first); an unknown tier ranks above them all.
pub fn permission_rank(perm: &str, tiers: &[String]) -> usize {
    todo!("port")
}

/// None when no ceiling is set; an unknown one restricts to the safest tier.
pub fn resolve_ceiling(max_perm: &str, tiers: &[String]) -> Option<usize> {
    todo!("port")
}

pub fn decide(check: Check<'_>) -> Decision {
    todo!("port")
}
