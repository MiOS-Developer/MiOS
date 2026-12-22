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

fn normal(tier: &str) -> String {
    tier.trim().to_lowercase()
}

fn known(tiers: &[String]) -> impl Iterator<Item = String> + Clone + '_ {
    tiers
        .iter()
        .map(|tier| normal(tier))
        .filter(|tier| !tier.is_empty())
}

/// Position of `perm` in `tiers` (safest first); an unknown tier ranks above them all.
pub fn permission_rank(perm: &str, tiers: &[String]) -> usize {
    let mut tiers = known(tiers);
    let count = tiers.clone().count();
    tiers.position(|tier| tier == normal(perm)).unwrap_or(count)
}

/// None when no ceiling is set; an unknown one restricts to the safest tier.
pub fn resolve_ceiling(max_perm: &str, tiers: &[String]) -> Option<usize> {
    let ceiling = normal(max_perm);
    if ceiling.is_empty() {
        return None;
    }
    Some(known(tiers).position(|tier| tier == ceiling).unwrap_or(0))
}

pub fn decide(check: Check<'_>) -> Decision {
    let name = check.name;
    let refuse = |rule, reason| Decision {
        allow: false,
        rule,
        reason,
    };
    let permit = |rule| Decision {
        allow: true,
        rule,
        reason: String::new(),
    };
    if check.denied.contains(name) {
        return refuse(
            "denied_verbs",
            format!("'{name}' is in the caller's denied_verbs"),
        );
    }
    if !check.in_catalog {
        if check.catalog_only {
            return refuse(
                "catalog_only",
                format!("'{name}' is no verb of the catalogue, and the caller may use only those"),
            );
        }
        return permit("non_verb");
    }
    if !check.allowed.is_empty() && !check.allowed.contains(name) {
        return refuse(
            "allowed_verbs",
            format!("'{name}' is not in the caller's allowed_verbs"),
        );
    }
    let perm = check.verb_perm;
    match check.ceiling_rank {
        Some(ceiling) if permission_rank(perm, check.tiers) > ceiling => refuse(
            "max_permission",
            format!("'{name}' ({perm}-tier) exceeds the caller's max_permission ceiling"),
        ),
        _ => permit("ok"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiers() -> Vec<String> {
        ["Read ", "", "write", "interactive"]
            .map(String::from)
            .into()
    }

    #[test]
    fn an_unknown_tier_is_the_riskiest_and_an_unknown_ceiling_the_safest() {
        let rank = |perm| permission_rank(perm, &tiers());
        assert_eq!(
            ["read", "  WRITE ", "interactive", "nuke", ""].map(rank),
            [0, 1, 2, 3, 3]
        );
        let ceiling = |perm| resolve_ceiling(perm, &tiers());
        assert_eq!(
            [" ", "write", "writ"].map(ceiling),
            [None, Some(1), Some(0)]
        );
    }

    #[test]
    fn the_first_clause_that_applies_decides() {
        let (tiers, none) = (tiers(), BTreeSet::new());
        let one = |name: &str| BTreeSet::from([name.to_owned()]);
        let (tool, other) = (one("tool"), one("other"));
        let open = Check {
            name: "tool",
            in_catalog: true,
            verb_perm: "write",
            denied: &none,
            allowed: &none,
            ceiling_rank: None,
            tiers: &tiers,
            catalog_only: false,
        };
        let foreign = Check {
            in_catalog: false,
            allowed: &other,
            ceiling_rank: Some(0),
            ..open
        };
        for (check, allow, rule, reason) in [
            (open, true, "ok", ""),
            (
                Check {
                    allowed: &tool,
                    ceiling_rank: Some(1),
                    ..open
                },
                true,
                "ok",
                "",
            ),
            (foreign, true, "non_verb", ""),
            (
                Check {
                    denied: &tool,
                    ..foreign
                },
                false,
                "denied_verbs",
                "'tool' is in the caller's denied_verbs",
            ),
            (
                Check {
                    catalog_only: true,
                    ..foreign
                },
                false,
                "catalog_only",
                "'tool' is no verb of the catalogue, and the caller may use only those",
            ),
            (
                Check {
                    allowed: &other,
                    ..open
                },
                false,
                "allowed_verbs",
                "'tool' is not in the caller's allowed_verbs",
            ),
            (
                Check {
                    ceiling_rank: Some(0),
                    ..open
                },
                false,
                "max_permission",
                "'tool' (write-tier) exceeds the caller's max_permission ceiling",
            ),
        ] {
            let reason = reason.to_owned();
            assert_eq!(
                decide(check),
                Decision {
                    allow,
                    rule,
                    reason
                }
            );
        }
    }
}
