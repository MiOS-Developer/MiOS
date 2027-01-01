// AI-hint: Canonical pure-Rust dispatch table for mios-launch verbs (terminal, ai, agents, mon, dash, mini, btop) with deterministic alias normalization and collision rejection.
// AI-related: tools/native/mios-launch/src/main.rs, src/mios-rs/mios-gate/src/dispatch.rs
#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Canonical dispatch targets supported by `mios-launch --dispatch`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DispatchTarget {
    Terminal,
    Ai,
    Agents,
    Mon,
    Dash,
    Mini,
    Btop,
}

impl DispatchTarget {
    /// Returns the single canonical lowercase verb for this dispatch target.
    pub const fn canonical_name(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Ai => "ai",
            Self::Agents => "agents",
            Self::Mon => "mon",
            Self::Dash => "dash",
            Self::Mini => "mini",
            Self::Btop => "btop",
        }
    }
}

impl fmt::Display for DispatchTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.canonical_name())
    }
}

/// Static specification of one canonical dispatch target and its accepted aliases.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchEntry {
    pub target: DispatchTarget,
    pub canonical: &'static str,
    pub aliases: &'static [&'static str],
    pub program: &'static str,
    pub fixed_args: &'static [&'static str],
    pub interactive_terminal: bool,
}

impl DispatchEntry {
    /// Builds the full guest command argv (`[program, fixed_args..., extra_args...]`).
    pub fn build_command(&self, extra_args: &[String]) -> Vec<String> {
        let mut command = Vec::with_capacity(1 + self.fixed_args.len() + extra_args.len());
        command.push(self.program.to_owned());
        command.extend(self.fixed_args.iter().map(|arg| (*arg).to_owned()));
        command.extend(extra_args.iter().cloned());
        command
    }
}

/// Errors produced while validating a dispatch table or resolving a verb alias.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DispatchError {
    EmptyAlias {
        target: DispatchTarget,
    },
    DuplicateTarget {
        target: DispatchTarget,
    },
    DuplicateAlias {
        alias: String,
        existing: DispatchTarget,
        conflicting: DispatchTarget,
    },
    UnknownAlias {
        input: String,
    },
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAlias { target } => {
                write!(f, "dispatch target '{target}' defines an empty alias")
            }
            Self::DuplicateTarget { target } => {
                write!(f, "duplicate dispatch target '{target}' in table")
            }
            Self::DuplicateAlias {
                alias,
                existing,
                conflicting,
            } => write!(
                f,
                "duplicate dispatch alias '{alias}': already bound to '{existing}', cannot bind to '{conflicting}'"
            ),
            Self::UnknownAlias { input } => {
                write!(f, "unknown dispatch alias '{input}'")
            }
        }
    }
}

impl std::error::Error for DispatchError {}

/// Single canonical dispatch table for `terminal`, `ai`, `agents`, `mon`, `dash`, `mini`, and `btop`.
///
/// Alias conflict resolution policy:
/// - `ai` (along with `ai-terminal` and `ai-workspace`) resolves deterministically to
///   [`DispatchTarget::Ai`] (`/usr/bin/mios ai`).
/// - `terminal` (`term`, `tty`) owns plain interactive terminal launch (`/usr/libexec/mios/mios-terminal`)
///   and never claims `ai`.
/// - `agents` (`agent`) owns agent management (`/usr/bin/mios agents`) and never claims `ai`.
pub const CANONICAL_ENTRIES: [DispatchEntry; 7] = [
    DispatchEntry {
        target: DispatchTarget::Terminal,
        canonical: "terminal",
        aliases: &["term", "tty"],
        program: "/usr/libexec/mios/mios-terminal",
        fixed_args: &[],
        interactive_terminal: true,
    },
    DispatchEntry {
        target: DispatchTarget::Ai,
        canonical: "ai",
        aliases: &["ai-terminal", "ai-workspace"],
        program: "/usr/bin/mios",
        fixed_args: &["ai"],
        interactive_terminal: false,
    },
    DispatchEntry {
        target: DispatchTarget::Agents,
        canonical: "agents",
        aliases: &["agent"],
        program: "/usr/bin/mios",
        fixed_args: &["agents"],
        interactive_terminal: false,
    },
    DispatchEntry {
        target: DispatchTarget::Mon,
        canonical: "mon",
        aliases: &["monitor"],
        program: "/usr/bin/mios",
        fixed_args: &["mon"],
        interactive_terminal: false,
    },
    DispatchEntry {
        target: DispatchTarget::Dash,
        canonical: "dash",
        aliases: &["dashboard"],
        program: "/usr/bin/mios",
        fixed_args: &["dash"],
        interactive_terminal: false,
    },
    DispatchEntry {
        target: DispatchTarget::Mini,
        canonical: "mini",
        aliases: &["minimon", "mini-mon"],
        program: "/usr/bin/mios",
        fixed_args: &["mini"],
        interactive_terminal: false,
    },
    DispatchEntry {
        target: DispatchTarget::Btop,
        canonical: "btop",
        aliases: &["top"],
        program: "/usr/bin/btop",
        fixed_args: &[],
        interactive_terminal: false,
    },
];

/// Normalizes a dispatch verb or alias by trimming surrounding whitespace and folding ASCII case.
pub fn normalize_alias(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Validated, deterministic lookup table mapping normalized aliases to canonical dispatch entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchTable {
    entries: Vec<DispatchEntry>,
    index: BTreeMap<String, usize>,
}

impl DispatchTable {
    /// Constructs the validated canonical dispatch table.
    pub fn canonical() -> Self {
        Self::from_entries(&CANONICAL_ENTRIES)
            .expect("CANONICAL_ENTRIES must be collision-free and valid")
    }

    /// Validates and builds a dispatch table from `entries`, rejecting empty aliases,
    /// duplicate canonical targets, and case-insensitive alias collisions.
    pub fn from_entries(entries: &[DispatchEntry]) -> Result<Self, DispatchError> {
        let mut seen_targets = BTreeSet::new();
        let mut index: BTreeMap<String, usize> = BTreeMap::new();
        let mut stored = Vec::with_capacity(entries.len());

        for entry in entries {
            if !seen_targets.insert(entry.target) {
                return Err(DispatchError::DuplicateTarget {
                    target: entry.target,
                });
            }

            let entry_idx = stored.len();
            stored.push(*entry);

            let canonical = normalize_alias(entry.canonical);
            if canonical.is_empty() {
                return Err(DispatchError::EmptyAlias {
                    target: entry.target,
                });
            }
            if let Some(&existing_idx) = index.get(&canonical) {
                return Err(DispatchError::DuplicateAlias {
                    alias: canonical,
                    existing: stored[existing_idx].target,
                    conflicting: entry.target,
                });
            }
            index.insert(canonical, entry_idx);

            for &raw_alias in entry.aliases {
                let alias = normalize_alias(raw_alias);
                if alias.is_empty() {
                    return Err(DispatchError::EmptyAlias {
                        target: entry.target,
                    });
                }
                if let Some(&existing_idx) = index.get(&alias) {
                    return Err(DispatchError::DuplicateAlias {
                        alias,
                        existing: stored[existing_idx].target,
                        conflicting: entry.target,
                    });
                }
                index.insert(alias, entry_idx);
            }
        }

        Ok(Self {
            entries: stored,
            index,
        })
    }

    /// Returns all canonical entries registered in this table.
    pub fn entries(&self) -> &[DispatchEntry] {
        &self.entries
    }

    /// Resolves a raw verb or alias after whitespace trimming and ASCII case normalization.
    pub fn resolve(&self, raw: &str) -> Result<&DispatchEntry, DispatchError> {
        let normalized = normalize_alias(raw);
        if normalized.is_empty() {
            return Err(DispatchError::UnknownAlias {
                input: raw.to_owned(),
            });
        }
        self.index
            .get(&normalized)
            .map(|&idx| &self.entries[idx])
            .ok_or_else(|| DispatchError::UnknownAlias {
                input: raw.to_owned(),
            })
    }

    /// Returns all normalized names (canonical + aliases) bound to `target` in sorted order.
    pub fn aliases_for(&self, target: DispatchTarget) -> Vec<&str> {
        self.index
            .iter()
            .filter_map(|(alias, &idx)| {
                (self.entries[idx].target == target).then_some(alias.as_str())
            })
            .collect()
    }
}

/// Resolves a verb or alias against the canonical dispatch table.
pub fn resolve(raw: &str) -> Result<DispatchEntry, DispatchError> {
    DispatchTable::canonical().resolve(raw).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_table_validates_and_covers_all_seven_targets() {
        let table = DispatchTable::from_entries(&CANONICAL_ENTRIES)
            .expect("canonical dispatch table must be valid");
        assert_eq!(table.entries().len(), 7);

        let expected = [
            (
                "terminal",
                DispatchTarget::Terminal,
                "/usr/libexec/mios/mios-terminal",
                &[][..],
                true,
            ),
            (
                "ai",
                DispatchTarget::Ai,
                "/usr/bin/mios",
                &["ai"][..],
                false,
            ),
            (
                "agents",
                DispatchTarget::Agents,
                "/usr/bin/mios",
                &["agents"][..],
                false,
            ),
            (
                "mon",
                DispatchTarget::Mon,
                "/usr/bin/mios",
                &["mon"][..],
                false,
            ),
            (
                "dash",
                DispatchTarget::Dash,
                "/usr/bin/mios",
                &["dash"][..],
                false,
            ),
            (
                "mini",
                DispatchTarget::Mini,
                "/usr/bin/mios",
                &["mini"][..],
                false,
            ),
            (
                "btop",
                DispatchTarget::Btop,
                "/usr/bin/btop",
                &[][..],
                false,
            ),
        ];

        for (verb, target, program, fixed_args, interactive_terminal) in expected {
            let entry = table.resolve(verb).expect("canonical verb must resolve");
            assert_eq!(entry.target, target);
            assert_eq!(entry.canonical, target.canonical_name());
            assert_eq!(entry.canonical, verb);
            assert_eq!(entry.program, program);
            assert_eq!(entry.fixed_args, fixed_args);
            assert_eq!(entry.interactive_terminal, interactive_terminal);
        }
    }

    #[test]
    fn canonical_aliases_resolve_and_build_commands() {
        let table = DispatchTable::canonical();

        assert_eq!(
            table.resolve("term").unwrap().target,
            DispatchTarget::Terminal
        );
        assert_eq!(
            table.resolve("tty").unwrap().target,
            DispatchTarget::Terminal
        );
        assert_eq!(
            table.resolve("agent").unwrap().target,
            DispatchTarget::Agents
        );
        assert_eq!(
            table.resolve("monitor").unwrap().target,
            DispatchTarget::Mon
        );
        assert_eq!(
            table.resolve("dashboard").unwrap().target,
            DispatchTarget::Dash
        );
        assert_eq!(
            table.resolve("minimon").unwrap().target,
            DispatchTarget::Mini
        );
        assert_eq!(
            table.resolve("mini-mon").unwrap().target,
            DispatchTarget::Mini
        );
        assert_eq!(table.resolve("top").unwrap().target, DispatchTarget::Btop);

        let extra = vec!["--compact".to_owned()];
        assert_eq!(
            resolve("term").unwrap().build_command(&extra),
            vec!["/usr/libexec/mios/mios-terminal", "--compact"]
        );
        assert_eq!(
            resolve("agent")
                .unwrap()
                .build_command(&["list".to_owned()]),
            vec!["/usr/bin/mios", "agents", "list"]
        );
        assert_eq!(
            resolve("btop")
                .unwrap()
                .build_command(&["-p".to_owned(), "1".to_owned()]),
            vec!["/usr/bin/btop", "-p", "1"]
        );
    }

    #[test]
    fn ai_alias_conflict_resolves_deterministically_to_ai() {
        let first = DispatchTable::canonical();
        let second = DispatchTable::canonical();

        for alias in ["ai", "ai-terminal", "ai-workspace"] {
            let a = first.resolve(alias).expect("ai alias must resolve");
            let b = second.resolve(alias).expect("ai alias must resolve");
            assert_eq!(a, b);
            assert_eq!(a.target, DispatchTarget::Ai);
            assert_eq!(a.canonical, "ai");
            assert_eq!(
                a.build_command(&["status".to_owned()]),
                vec!["/usr/bin/mios", "ai", "status"]
            );
        }

        // Terminal and Agents remain cleanly separated from Ai.
        assert_eq!(
            first.resolve("terminal").unwrap().target,
            DispatchTarget::Terminal
        );
        assert_eq!(
            first.resolve("agent").unwrap().target,
            DispatchTarget::Agents
        );
        assert_eq!(
            first.resolve("agents").unwrap().target,
            DispatchTarget::Agents
        );
        assert_eq!(
            first.aliases_for(DispatchTarget::Ai),
            vec!["ai", "ai-terminal", "ai-workspace"]
        );
        assert!(!first.aliases_for(DispatchTarget::Terminal).contains(&"ai"));
        assert!(!first.aliases_for(DispatchTarget::Agents).contains(&"ai"));
    }

    #[test]
    fn case_normalization_and_whitespace_trimming() {
        let table = DispatchTable::canonical();

        let cases = [
            ("TERMINAL", DispatchTarget::Terminal),
            ("  TeRm  ", DispatchTarget::Terminal),
            ("\tTTY\n", DispatchTarget::Terminal),
            ("AI", DispatchTarget::Ai),
            ("  Ai-TeRmInAl\t", DispatchTarget::Ai),
            ("AGENTS", DispatchTarget::Agents),
            ("Agent", DispatchTarget::Agents),
            ("MON", DispatchTarget::Mon),
            ("MoNiToR", DispatchTarget::Mon),
            ("DASH", DispatchTarget::Dash),
            ("DashBoard", DispatchTarget::Dash),
            ("MINI", DispatchTarget::Mini),
            ("  Mini-Mon  ", DispatchTarget::Mini),
            ("BTOP", DispatchTarget::Btop),
            ("Top", DispatchTarget::Btop),
        ];

        for (raw, expected) in cases {
            let entry = table
                .resolve(raw)
                .unwrap_or_else(|err| panic!("expected '{raw}' to resolve, got {err}"));
            assert_eq!(entry.target, expected, "mismatch for raw input '{raw}'");
        }
    }

    #[test]
    fn unknown_alias_is_rejected() {
        let table = DispatchTable::canonical();

        for raw in [
            "",
            "   \t\n ",
            "unknown",
            "float",
            "chrome",
            "htop",
            "ai-agents",
        ] {
            let err = table
                .resolve(raw)
                .expect_err("unknown or blank alias must be rejected");
            assert_eq!(
                err,
                DispatchError::UnknownAlias {
                    input: raw.to_owned()
                }
            );
            assert!(err.to_string().contains("unknown dispatch alias"));
        }
    }

    #[test]
    fn duplicate_alias_collision_is_rejected_across_targets() {
        let conflicting_with_agents = [
            DispatchEntry {
                target: DispatchTarget::Ai,
                canonical: "ai",
                aliases: &[],
                program: "/usr/bin/mios",
                fixed_args: &["ai"],
                interactive_terminal: false,
            },
            DispatchEntry {
                target: DispatchTarget::Agents,
                canonical: "agents",
                aliases: &["agent", "AI"],
                program: "/usr/bin/mios",
                fixed_args: &["agents"],
                interactive_terminal: false,
            },
        ];

        let err = DispatchTable::from_entries(&conflicting_with_agents)
            .expect_err("case-folded duplicate 'ai' alias across Ai and Agents must fail");
        assert_eq!(
            err,
            DispatchError::DuplicateAlias {
                alias: "ai".to_owned(),
                existing: DispatchTarget::Ai,
                conflicting: DispatchTarget::Agents,
            }
        );
        assert!(err.to_string().contains("duplicate dispatch alias 'ai'"));

        let conflicting_with_terminal = [
            DispatchEntry {
                target: DispatchTarget::Terminal,
                canonical: "terminal",
                aliases: &["ai"],
                program: "/usr/libexec/mios/mios-terminal",
                fixed_args: &[],
                interactive_terminal: true,
            },
            DispatchEntry {
                target: DispatchTarget::Ai,
                canonical: "ai",
                aliases: &[],
                program: "/usr/bin/mios",
                fixed_args: &["ai"],
                interactive_terminal: false,
            },
        ];

        let err = DispatchTable::from_entries(&conflicting_with_terminal)
            .expect_err("duplicate 'ai' alias across Terminal and Ai must fail");
        assert_eq!(
            err,
            DispatchError::DuplicateAlias {
                alias: "ai".to_owned(),
                existing: DispatchTarget::Terminal,
                conflicting: DispatchTarget::Ai,
            }
        );
    }

    #[test]
    fn duplicate_alias_within_same_entry_is_rejected() {
        let self_collision = [DispatchEntry {
            target: DispatchTarget::Mon,
            canonical: "mon",
            aliases: &["monitor", "MON"],
            program: "/usr/bin/mios",
            fixed_args: &["mon"],
            interactive_terminal: false,
        }];

        let err = DispatchTable::from_entries(&self_collision)
            .expect_err("alias colliding with own canonical name must fail");
        assert_eq!(
            err,
            DispatchError::DuplicateAlias {
                alias: "mon".to_owned(),
                existing: DispatchTarget::Mon,
                conflicting: DispatchTarget::Mon,
            }
        );
    }

    #[test]
    fn duplicate_target_and_empty_alias_are_rejected() {
        let duplicate_target = [
            DispatchEntry {
                target: DispatchTarget::Dash,
                canonical: "dash",
                aliases: &[],
                program: "/usr/bin/mios",
                fixed_args: &["dash"],
                interactive_terminal: false,
            },
            DispatchEntry {
                target: DispatchTarget::Dash,
                canonical: "dashboard",
                aliases: &[],
                program: "/usr/bin/mios",
                fixed_args: &["dash"],
                interactive_terminal: false,
            },
        ];
        assert_eq!(
            DispatchTable::from_entries(&duplicate_target),
            Err(DispatchError::DuplicateTarget {
                target: DispatchTarget::Dash
            })
        );

        let empty_canonical = [DispatchEntry {
            target: DispatchTarget::Mini,
            canonical: "   ",
            aliases: &["minimon"],
            program: "/usr/bin/mios",
            fixed_args: &["mini"],
            interactive_terminal: false,
        }];
        assert_eq!(
            DispatchTable::from_entries(&empty_canonical),
            Err(DispatchError::EmptyAlias {
                target: DispatchTarget::Mini
            })
        );

        let empty_alias = [DispatchEntry {
            target: DispatchTarget::Btop,
            canonical: "btop",
            aliases: &[""],
            program: "/usr/bin/btop",
            fixed_args: &[],
            interactive_terminal: false,
        }];
        assert_eq!(
            DispatchTable::from_entries(&empty_alias),
            Err(DispatchError::EmptyAlias {
                target: DispatchTarget::Btop
            })
        );
    }
}
