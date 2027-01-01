// AI-hint: One canonical variable-name convention and compatibility inventory for every SSOT consumer.
// AI-related: usr/lib/mios/mios_toml.py, usr/share/mios/referenced_names.txt
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use toml::Value;

/// The capability key determines the name; punctuation never introduces a
/// second namespace or a reader-specific abbreviation.
pub fn canonical_name(path: &str) -> String {
    let upper = path.to_uppercase();
    let body: String = upper
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if body.starts_with("MIOS_") {
        body
    } else {
        format!("MIOS_{body}")
    }
}

#[derive(Debug, Serialize)]
pub struct NameEntry {
    pub key: String,
    pub canonical: String,
    pub emitted: bool,
    pub aliases: Vec<NameAlias>,
}

#[derive(Debug, Serialize)]
pub struct NameAlias {
    pub name: String,
    pub semantics: &'static str,
}

#[derive(Debug, Serialize)]
pub struct NameRegistry {
    pub convention: &'static str,
    pub entries: Vec<NameEntry>,
    pub ambiguous_aliases: BTreeMap<String, Vec<String>>,
    /// Emitted name -> the SSOT key path whose value it carries (see
    /// `emit::export_sources`). Two names with one source are one declaration
    /// under two spellings; a name absent here is its own declaration.
    pub sources: BTreeMap<String, String>,
}

impl NameRegistry {
    /// Only interchangeable inputs with one owner may cross the compatibility boundary.
    pub fn input_aliases(&self) -> BTreeMap<String, Vec<String>> {
        self.entries
            .iter()
            .filter(|entry| entry.emitted)
            .map(|entry| {
                let aliases: Vec<_> = entry
                    .aliases
                    .iter()
                    .filter(|alias| {
                        matches!(alias.semantics, "same-value" | "input-only")
                            && !self.ambiguous_aliases.contains_key(&alias.name)
                    })
                    .map(|alias| alias.name.clone())
                    .collect();
                (entry.canonical.clone(), aliases)
            })
            .collect()
    }
}

/// Metadata only: never serialize values, credentials, or process environment.
/// Distinct keys that collapse lexically are an error before any output writes.
pub fn registry(merged: &Value) -> Result<NameRegistry, String> {
    let offset = crate::stack_offset_of(merged);
    let exports = crate::emit::build_exports_map(merged, offset);
    let mut canonical_owners = BTreeMap::new();
    let mut alias_owners: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut alias_names = BTreeSet::new();
    let mut entries = Vec::new();
    for (key, _) in crate::walk::walk(merged) {
        let canonical = canonical_name(&key);
        if let Some(previous) = canonical_owners.insert(canonical.clone(), key.clone()) {
            return Err(format!(
                "canonical variable collision {canonical}: {previous} and {key}"
            ));
        }
        let input_only = input_only_aliases(&key);
        let aliases = get_aliases(&key)
            .into_iter()
            .chain(input_only.iter().cloned())
            .filter(|name| name != &canonical)
            .map(|name| {
                alias_names.insert(name.clone());
                alias_owners
                    .entry(name.clone())
                    .or_default()
                    .insert(key.clone());
                let semantics = if input_only.contains(&name) {
                    "input-only"
                } else if key.starts_with("image.sidecars.") && name.ends_with("_VERSION") {
                    "image-tag"
                } else {
                    "same-value"
                };
                NameAlias { name, semantics }
            })
            .collect();
        entries.push(NameEntry {
            emitted: exports.contains_key(&canonical),
            key,
            canonical,
            aliases,
        });
    }
    for (name, key) in canonical_owners {
        alias_owners.entry(name).or_default().insert(key);
    }
    let ambiguous_aliases = alias_owners
        .into_iter()
        .filter(|(name, owners)| alias_names.contains(name) && owners.len() > 1)
        .map(|(name, owners)| (name, owners.into_iter().collect()))
        .collect();
    Ok(NameRegistry {
        convention: "section.key -> MIOS_SECTION_KEY",
        entries,
        ambiguous_aliases,
        sources: crate::emit::export_sources(merged, offset),
    })
}

/// Accept old environment inputs at the process boundary while consumers move
/// to canonical names. A canonical input wins; disagreeing synonyms fail with
/// names only. Never put these process-local values into generated source.
pub fn overlay_inputs(
    merged: &mut Value,
    environment: impl Fn(&str) -> Option<String>,
) -> Result<(), String> {
    let registry = registry(merged)?;
    let input_only: BTreeSet<_> = registry
        .entries
        .iter()
        .flat_map(|entry| entry.aliases.iter())
        .filter(|alias| alias.semantics == "input-only")
        .map(|alias| alias.name.clone())
        .collect();
    let mut overrides = BTreeMap::new();
    for (canonical, aliases) in registry.input_aliases() {
        let canonical_input = environment(&canonical).filter(|v| !v.is_empty());
        let value = if canonical_input.is_some() {
            canonical_input
        } else {
            let mut selected: Option<(String, String)> = None;
            for alias in &aliases {
                if let Some(value) = environment(alias).filter(|v| !v.is_empty()) {
                    if let Some((name, previous)) = &selected {
                        if previous != &value {
                            return Err(format!(
                                "conflicting legacy inputs {name} and {alias}; set {canonical}"
                            ));
                        }
                    } else {
                        selected = Some((alias.clone(), value));
                    }
                }
            }
            selected.map(|(_, value)| value)
        };
        if let Some(value) = value {
            overrides.insert(canonical, Value::String(value.clone()));
            for alias in aliases {
                if !input_only.contains(&alias) {
                    overrides.insert(alias, Value::String(value.clone()));
                }
            }
        }
    }
    if overrides.is_empty() {
        return Ok(());
    }
    let table = merged.as_table_mut().ok_or("SSOT root must be a table")?;
    let env = table
        .entry("env")
        .or_insert_with(|| Value::Table(Default::default()))
        .as_table_mut()
        .ok_or("SSOT env must be a table")?;
    env.extend(overrides);
    Ok(())
}

/// The existing category fields were exported before the game rename. Accept
/// those historical process inputs without projecting their old names again.
/// The game section remains excluded by the walk; no new game input is added.
fn input_only_aliases(dotted_path: &str) -> Vec<String> {
    dotted_path
        .strip_prefix("rust.categories.mons.")
        .map(|rest| {
            vec![canonical_name(&format!(
                "rust.categories.tamagotchi.{rest}"
            ))]
        })
        .unwrap_or_default()
}

/// `[ports]` key -> alias stem from `reference/alias-derivation.tsv`, the same
/// table `mios_toml.py` reads; a key without a row emits only `MIOS_PORTS_<KEY>`.
fn port_alias_stem(key: &str) -> Option<&'static str> {
    include_str!("../../../../usr/share/mios/reference/alias-derivation.tsv")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .find_map(|l| {
            let mut cols = l.split('\t');
            match (cols.next(), cols.next()) {
                (Some(k), Some(stem)) if k == key => Some(stem),
                _ => None,
            }
        })
}

/// Declarative prefix-family derivation rule for `get_aliases` (task_2047).
struct PrefixAliasRule {
    prefix: &'static str,
    out_prefix: &'static str,
    overrides: &'static [(&'static str, &'static str)],
}

const PREFIX_ALIAS_RULES: &[PrefixAliasRule] = &[
    PrefixAliasRule {
        prefix: "converge.",
        out_prefix: "MIOS_CONV_",
        overrides: &[],
    },
    PrefixAliasRule {
        prefix: "ai.vllm.",
        out_prefix: "MIOS_VLLM_",
        overrides: &[("V1_ENGINE", "MIOS_VLLM_USE_V1")],
    },
    PrefixAliasRule {
        prefix: "ai.sglang.",
        out_prefix: "MIOS_SGLANG_",
        overrides: &[
            (
                "UNIFIED_RADIX_TREE",
                "MIOS_SGLANG_ENABLE_UNIFIED_RADIX_TREE",
            ),
            (
                "HIERARCHICAL_CACHE",
                "MIOS_SGLANG_ENABLE_HIERARCHICAL_CACHE",
            ),
        ],
    },
    PrefixAliasRule {
        prefix: "portal.",
        out_prefix: "MIOS_PORTAL_",
        overrides: &[("PUBLIC_HOST", "MIOS_PUBLIC_HOST")],
    },
    PrefixAliasRule {
        prefix: "a2a.",
        out_prefix: "MIOS_A2A_",
        overrides: &[
            ("DISCOVER_PORT", "MIOS_A2A_DISCOVER_PORT"),
            ("PUBLIC_DOMAIN", "MIOS_PUBLIC_DOMAIN"),
        ],
    },
    PrefixAliasRule {
        prefix: "llamacpp.",
        out_prefix: "MIOS_LLAMACPP_",
        overrides: &[("CPU_NODE_THREADS", "MIOS_CPU_NODE_THREADS")],
    },
];

/// Declarative per-key exact alias derivation table for `get_aliases` (task_2047 / task_2071).
/// Kept 1:1 with `usr/lib/mios/mios_toml.py::COMPAT_ALIAS_EXACT`.
const EXACT_ALIAS_RULES: &[(&str, &[&str])] = &[
    ("identity.username", &["MIOS_USER", "MIOS_DEFAULT_USER"]),
    ("identity.uid", &["MIOS_UID", "MIOS_USER_UID"]),
    ("identity.fullname", &["MIOS_USER_FULLNAME"]),
    ("identity.hostname", &["MIOS_HOSTNAME", "MIOS_DEFAULT_HOST"]),
    ("identity.shell", &["MIOS_USER_SHELL", "MIOS_DEFAULT_SHELL"]),
    (
        "identity.groups",
        &["MIOS_USER_GROUPS", "MIOS_DEFAULT_GROUPS"],
    ),
    ("identity.default_password", &["MIOS_DEFAULT_PASSWORD"]),
    ("accounts.db_backed", &["MIOS_ACCOUNTS_DB_BACKED"]),
    (
        "locale.timezone",
        &["MIOS_TIMEZONE", "MIOS_DEFAULT_TIMEZONE"],
    ),
    (
        "locale.keyboard_layout",
        &["MIOS_KEYBOARD", "MIOS_DEFAULT_KEYBOARD"],
    ),
    ("locale.language", &["MIOS_LOCALE", "MIOS_DEFAULT_LOCALE"]),
    ("auth.ssh_key_action", &["MIOS_SSH_KEY_ACTION"]),
    ("auth.password_policy", &["MIOS_PASSWORD_POLICY"]),
    ("network.firewalld_default_zone", &["MIOS_FIREWALLD_ZONE"]),
    ("agents.hermes.endpoint", &["MIOS_HERMES_WORKER_ENDPOINT"]),
    ("polish.timeout_seconds", &["MIOS_POLISH_TIMEOUT_S"]),
    ("refine.timeout_seconds", &["MIOS_REFINE_TIMEOUT_S"]),
    (
        "security.fapolicyd_observe.enable",
        &["MIOS_FAPOLICYD_OBSERVE_ENABLE"],
    ),
    ("uki.verity_uki_build", &["MIOS_UKI_VERITY_BUILD"]),
    ("user.hostname", &["MIOS_HOSTNAME"]),
    ("user.name", &["MIOS_USER_FULLNAME"]),
    ("flatpaks.install", &["MIOS_FLATPAKS"]),
    ("meta.mios_version", &["MIOS_VERSION"]),
    ("fs_watcher.watch_dirs", &["MIOS_FS_WATCHER_DIRS"]),
];

/// Expose the canonical exact-alias table for parity gates (task_2071).
pub fn exact_alias_rules() -> &'static [(&'static str, &'static [&'static str])] {
    EXACT_ALIAS_RULES
}

fn eval_declarative_aliases(dotted_path: &str) -> Option<Vec<String>> {
    for &(exact, targets) in EXACT_ALIAS_RULES {
        if dotted_path == exact {
            return Some(targets.iter().map(|s| (*s).to_string()).collect());
        }
    }
    for rule in PREFIX_ALIAS_RULES {
        if let Some(rest) = dotted_path.strip_prefix(rule.prefix) {
            let suffix = if rule.prefix == "converge." {
                py_key(rest)
            } else {
                rest.to_uppercase().replace(['.', '-', '/'], "_")
            };
            if let Some((_, mapped)) = rule.overrides.iter().find(|&&(k, _)| k == suffix) {
                return Some(vec![(*mapped).to_string()]);
            }
            return Some(vec![format!("{}{}", rule.out_prefix, suffix)]);
        }
    }
    None
}

pub fn get_aliases(dotted_path: &str) -> Vec<String> {
    if let Some(found) = eval_declarative_aliases(dotted_path) {
        return found;
    }
    let mut aliases = Vec::new();

    if dotted_path.starts_with("ai.")
        && !dotted_path.starts_with("ai.vllm.")
        && !dotted_path.starts_with("ai.sglang.")
    {
        let suffix = dotted_path["ai.".len()..]
            .to_uppercase()
            .replace(['.', '-', '/'], "_");
        if suffix == "API_KEY" || suffix == "KEY" {
            aliases.push("MIOS_AI_KEY".into());
        } else if suffix == "EMBED_MODEL" {
            aliases.push("MIOS_VERB_EMBED_MODEL".into());
        } else if suffix == "STACK_MODEL" {
            aliases.push("MIOS_STACK_MODEL".into());
        } else if suffix == "CHAT_VISION_MODEL" {
            aliases.push("MIOS_AGENT_PIPE_VISION_MODEL".into());
        } else if suffix == "AGENT_VENV" {
            aliases.push("MIOS_HERMES_VENV".into());
        } else if suffix == "AGENT_INSTALL_DIR" {
            aliases.push("MIOS_HERMES_DIR".into());
        } else if suffix == "MICRO_MODEL" {
            aliases.push("MIOS_MICRO_MODEL".into());
        } else if suffix == "MICRO_ENDPOINT" {
            aliases.push("MIOS_MICRO_ENDPOINT".into());
        } else if suffix == "OPENCODE_GATEWAY_WORKDIR" {
            aliases.push("MIOS_OPENCODE_WORKDIR".into());
        } else if suffix == "OPENCODE_GATEWAY_TIMEOUT_S" {
            aliases.push("MIOS_OPENCODE_TIMEOUT_S".into());
        } else if suffix.starts_with("OPENCODE_") {
            aliases.push(format!("MIOS_{}", suffix));
        } else if suffix == "ENDPOINT" || suffix == "MODEL" {
            aliases.push(format!("MIOS_AI_{}", suffix));
            aliases.push(format!("MIOS_{}", suffix));
        } else if matches!(
            suffix.as_str(),
            "SYSTEM_PROMPT_FILE"
                | "TOKENIZER_BACKEND"
                | "TOKENIZER_ENCODING"
                | "TOKENIZER_CACHE_DIR"
                | "TOKENIZER_PATH"
                | "HERMES_AGENT_REPO"
                | "HERMES_AGENT_REF"
                | "HERMES_BACKEND_URL"
                | "MCP_REGISTRY"
        ) {
            aliases.push(format!("MIOS_{}", suffix));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("build.") {
        let name = rest.to_uppercase().replace(['.', '-', '/'], "_");
        // AI_RAM_FLOOR_GB is deliberately absent: [ai].ram_floor_gb owns that
        // name already, with a different value (task_964).
        if matches!(name.as_str(), "LOCAL_TAG" | "RECHUNK_MAX_LAYERS") {
            aliases.push(format!("MIOS_{}", name));
        } else {
            aliases.push(format!("MIOS_BUILD_{}", name));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("code_mode.") {
        let name = rest.to_uppercase();
        aliases.push(format!("MIOS_CODEMODE_{}", name));
    } else if let Some(rest) = dotted_path.strip_prefix("colors.") {
        let name = rest.to_uppercase();
        if name.starts_with("ANSI_") {
            aliases.push(format!("MIOS_{}", name));
        } else {
            aliases.push(format!("MIOS_COLOR_{}", name));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("frontier.") {
        let name = rest.to_uppercase();
        if name == "STREAM_TO_REASONING" {
            aliases.push("MIOS_A2O_STREAM_REASONING".into());
        } else {
            aliases.push(format!("MIOS_A2O_{}", name));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("paths.") {
        let name = rest.to_uppercase();
        if name == "MIOS_TOML" {
            aliases.push("MIOS_TOML".into());
        } else if name == "WSL_FIRSTBOOT_DONE" {
            aliases.push("MIOS_WSLBOOT_DONE".into());
        } else if name == "LAUNCHER_SOCKET" || name == "MIOS_LAUNCHER_SOCKET" {
            aliases.push("MIOS_LAUNCHER_SOCKET".into());
        } else {
            aliases.push(format!("MIOS_{}", name));
        }
    } else if dotted_path.starts_with("pgvector.") || dotted_path.starts_with("pg.") {
        let prefix_len = if dotted_path.starts_with("pgvector.") {
            "pgvector.".len()
        } else {
            "pg.".len()
        };
        let name = dotted_path[prefix_len..].to_uppercase();
        if name == "DB_BACKEND" {
            aliases.push("MIOS_DB_BACKEND".into());
        } else if name == "RLS_ENABLE" {
            aliases.push("MIOS_DB_RLS_ENABLE".into());
        } else {
            aliases.push(format!("MIOS_PG_{}", name));
            aliases.push(format!("MIOS_PGVECTOR_{}", name));
        }
    } else if dotted_path.starts_with("routing.") && !dotted_path.starts_with("routing.domains.") {
        let name = dotted_path["routing.".len()..]
            .to_uppercase()
            .replace(['.', '-', '/'], "_");
        aliases.push(format!("MIOS_{}", name));
    } else if let Some(rest) = dotted_path.strip_prefix("verity.") {
        let name = rest.to_uppercase();
        aliases.push(format!("MIOS_{}", name));
    } else if let Some(rest) = dotted_path.strip_prefix("network.quadlet.") {
        let name = rest.to_uppercase();
        if name == "CORE_GATEWAY" {
            aliases.push("MIOS_CORE_NET_GATEWAY".into());
        } else if name == "CORE_SUBNET" {
            aliases.push("MIOS_CORE_NET_SUBNET".into());
        } else if name == "NETWORK" {
            aliases.push("MIOS_QUADLET_NETWORK".into());
        } else if name == "SUBNET" {
            aliases.push("MIOS_QUADLET_SUBNET".into());
        }
    } else if dotted_path.starts_with("ports.categories.") {
        // Allocation schema, not a port
    } else if let Some(rest) = dotted_path.strip_prefix("ports.") {
        if let Some(stem) = port_alias_stem(rest) {
            aliases.push(format!("MIOS_PORT_{}", stem));
            aliases.push(format!("MIOS_{}_PORT", stem));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("image.sidecars.") {
        let name = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if name.ends_with("_VERSION") {
            let base = &name[..name.len() - "_VERSION".len()];
            aliases.push(format!("MIOS_{}_VERSION", base));
        } else {
            aliases.push(format!("MIOS_{}_IMAGE", name));
            aliases.push(format!("MIOS_{}_VERSION", name));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("services.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if parts.len() >= 2 {
            let service = parts[0].to_uppercase().replace('-', "_");
            let key = parts[1..].join("_").to_uppercase().replace('-', "_");
            if service == "WEBTOOLS" {
                if matches!(key.as_str(), "USER" | "UID" | "GID") {
                    aliases.push(format!("MIOS_WEBTOOLS_{}", key));
                } else if key == "CDP_URL" {
                    aliases.push("MIOS_CRAWL_CDP_URL".into());
                } else if key == "CAMOUFOX" {
                    aliases.push("MIOS_CRAWL_CAMOUFOX".into());
                } else if key == "MIN_CHARS" {
                    aliases.push("MIOS_CRAWL_MIN_CHARS".into());
                } else if key.starts_with("FIRECRAWL_") || key.starts_with("CRAWL4AI_") {
                    aliases.push(format!("MIOS_{}", key));
                }
            } else if service == "FORGE" && key == "IMAGE" {
                // [image.sidecars].forge (`${MIOS_SERVICES_FORGE_IMAGE}`) is the one writer of
                // MIOS_FORGE_IMAGE; a second writer made it an alias of nothing in particular.
            } else {
                aliases.push(format!("MIOS_{}_{}", service, key));
            }
        }
    } else if let Some(rest) = dotted_path.strip_prefix("storage.cephfs.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if key == "XDG_CACHE_HOME_OVERRIDE" {
            aliases.push("MIOS_XDG_CACHE_LOCAL_PATH".into());
        } else {
            aliases.push(format!("MIOS_CEPHFS_{}", key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("wsl2.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if key == "DESKTOP_COMPAT_GDK_BACKEND" {
            aliases.push("MIOS_WSLG_GDK_BACKEND".into());
        } else if key == "DESKTOP_COMPAT_MOZ_WAYLAND" {
            aliases.push("MIOS_WSLG_MOZ_WAYLAND".into());
        } else if key == "DESKTOP_COMPAT_QT_PLATFORM" {
            aliases.push("MIOS_WSLG_QT_PLATFORM".into());
        } else if key == "DEV_VM_QUADLET_NETWORK_MODE" {
            aliases.push("MIOS_QUADLET_DEV_NETWORK_MODE".into());
        } else {
            aliases.push(format!("MIOS_WSL2_{}", key));
        }
    } else if dotted_path.starts_with("converge.") {
        // No legacy alias
    } else if dotted_path.starts_with("image.") && !dotted_path.starts_with("image.sidecars.") {
        let key = dotted_path["image.".len()..]
            .to_uppercase()
            .replace(['.', '-', '/'], "_");
        if key == "BRANCH" {
            aliases.push("MIOS_BRANCH".into());
        } else if key == "BASE" {
            aliases.push("MIOS_BASE_IMAGE".into());
        } else if key == "BIB" {
            aliases.push("MIOS_BIB_IMAGE".into());
        } else if key == "LOCAL_TAG" {
            aliases.push("MIOS_LOCAL_TAG".into());
        } else if matches!(key.as_str(), "REF" | "NAME" | "TAG") {
            aliases.push(format!("MIOS_IMAGE_{}", key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("versions.") {
        // Mirrors mios_toml.py: the legacy singular beside the plural. Absent
        // here, Quadlets floating `${MIOS_VERSION_*}` resolved to nothing in
        // every Rust consumer (task_994).
        let key = rest.to_uppercase().replace(['.', '-'], "_");
        aliases.push(format!("MIOS_VERSION_{}", key));
    } else if let Some(rest) = dotted_path.strip_prefix("desktop.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if key == "COLOR_SCHEME" {
            aliases.push("MIOS_COLOR_SCHEME".into());
        } else if key == "FLATPAKS" {
            aliases.push("MIOS_FLATPAKS".into());
        } else if key == "SESSION" {
            aliases.push(format!("MIOS_DESKTOP_{}", key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("bootstrap.dev_vm.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if key == "MACHINE_NAME" {
            aliases.push("MIOS_BUILDER_DISTRO".into());
        } else if key == "WSL_DISTRO" {
            aliases.push("MIOS_WSL_DISTRO".into());
        } else if key == "DISK_SIZE_GB" {
            aliases.push("MIOS_DEV_VM_DISK_GB".into());
        } else if key == "GPU_PASSTHROUGH" {
            aliases.push("MIOS_DEV_VM_GPU".into());
        } else if key == "HOST_RESERVE_CPU_PCT" {
            aliases.push("MIOS_DEV_VM_CPU_RESERVE_PCT".into());
        } else if key == "HOST_RESERVE_CPU_MIN" {
            aliases.push("MIOS_DEV_VM_CPU_RESERVE_MIN".into());
        } else if key == "HOST_RESERVE_MEMORY_PCT" {
            aliases.push("MIOS_DEV_VM_MEMORY_RESERVE_PCT".into());
        } else if key == "HOST_RESERVE_MEMORY_GB" {
            aliases.push("MIOS_DEV_VM_MEMORY_RESERVE_GB".into());
        } else if key == "HOST_RESERVE_DISK_GB" {
            aliases.push("MIOS_DEV_VM_DISK_RESERVE_GB".into());
        } else if matches!(key.as_str(), "BASE_IMAGE" | "CPUS" | "MEMORY_MB") {
            aliases.push(format!("MIOS_DEV_VM_{}", key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("bootstrap.host_storage.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        if key == "SHRINK_MB" {
            aliases.push("MIOS_DATA_DISK_MB".into());
        } else if key == "DRIVE_LETTER" {
            aliases.push("MIOS_DATA_DISK_LETTER".into());
        }
    } else if dotted_path.starts_with("bootstrap.")
        && !dotted_path.starts_with("bootstrap.dev_vm.")
        && !dotted_path.starts_with("bootstrap.host_storage.")
    {
        let key = dotted_path["bootstrap.".len()..]
            .to_uppercase()
            .replace(['.', '-', '/'], "_");
        if key == "MIOS_REPO" {
            aliases.push("MIOS_REPO_URL".into());
        } else if key == "BOOTSTRAP_REPO" {
            aliases.push("MIOS_BOOTSTRAP_REPO_URL".into());
        } else if key == "MODE" {
            aliases.push(format!("MIOS_BOOTSTRAP_{}", key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("reliability.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        aliases.push(format!("MIOS_RELIABILITY_{}", key));
    } else if let Some(rest) = dotted_path.strip_prefix("routing.") {
        let key = rest.to_uppercase().replace(['.', '-', '/'], "_");
        aliases.push(format!("MIOS_ROUTING_{}", key));
        if key.starts_with("LAUNCH_") {
            aliases.push(format!("MIOS_{}", key));
        }
    } else if dotted_path.starts_with("mios-find.") || dotted_path.starts_with("mios_find.") {
        let prefix_len = if dotted_path.starts_with("mios-find.") {
            "mios-find.".len()
        } else {
            "mios_find.".len()
        };
        let key = dotted_path[prefix_len..]
            .to_uppercase()
            .replace(['.', '-', '/'], "_");
        aliases.push(format!("MIOS_FIND_{}", key));
    } else if let Some(rest) = dotted_path.strip_prefix("code_server.") {
        aliases.push(format!("MIOS_CODE_SERVER_{}", py_key(rest)));
    } else if let Some(rest) = dotted_path
        .strip_prefix("postgres.")
        .or_else(|| dotted_path.strip_prefix("db."))
    {
        let key = py_key(rest);
        for family in ["DB", "POSTGRES", "PG", "PGVECTOR"] {
            aliases.push(format!("MIOS_{}_{}", family, key));
        }
    } else if let Some(rest) = dotted_path.strip_prefix("mios.") {
        aliases.push(format!("MIOS_{}", py_key(rest)));
    } else if let Some(rest) = dotted_path
        .strip_prefix("offline.backup_")
        .or_else(|| dotted_path.strip_prefix("offline.backup."))
    {
        let key = py_key(rest.trim_start_matches(['_', '.']));
        aliases.push(format!("MIOS_PG_BACKUP_{}", key));
        aliases.push(format!("MIOS_OFFLINE_BACKUP_{}", key));
    } else if let Some(rest) = dotted_path.strip_prefix("units.") {
        // Unit names carry '-' and '.', neither legal in a shell identifier.
        let tail: String = rest
            .to_uppercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        aliases.push(format!("MIOS_UNIT_{}", tail));
    } else if let Some(rest) = dotted_path.strip_prefix("urls.") {
        // [urls].forge -> MIOS_FORGE_URL; non_addressable lists port KEYS, not a URL.
        let name = rest.to_uppercase();
        if name == "LOCAL_FORGE_REPO" {
            aliases.push("MIOS_LOCAL_FORGE_REPO".into());
        } else if name == "BOOTSTRAP_REPO" {
            // [bootstrap].bootstrap_repo writes MIOS_BOOTSTRAP_REPO_URL; this key names it.
        } else if name != "NON_ADDRESSABLE" {
            aliases.push(format!("MIOS_{}_URL", name));
        }
    }

    // Compatibility names obey the same identifier grammar as canonical leaves.
    // Nested tables must not introduce dotted shell/PowerShell identifiers.
    let mut seen = BTreeSet::new();
    aliases
        .into_iter()
        .map(|name| canonical_name(&name))
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

/// (dotted paths, env names) that `[security.secret_keys].keys` of `merged`
/// covers: every listed name, plus every walked leaf whose canonical name or an
/// alias is listed, with ALL of that leaf's spellings (identity.default_password
/// -> MIOS_IDENTITY_DEFAULT_PASSWORD and MIOS_DEFAULT_PASSWORD). The list is read
/// from the tree only -- no second copy. Twin of mios_toml.secret_projection.
pub fn secret_projection(merged: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let keys: BTreeSet<String> = merged
        .get("security")
        .and_then(|s| s.get("secret_keys"))
        .and_then(|s| s.get("keys"))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let (mut paths, mut names) = (BTreeSet::new(), keys.clone());
    for (path, _) in crate::walk::walk(merged) {
        let mut projected = get_aliases(&path);
        projected.push(canonical_name(&path));
        if projected.iter().any(|name| keys.contains(name)) {
            names.extend(projected);
            paths.insert(path);
        }
    }
    (paths, names)
}

/// Every dotted path whose value is a secret: those of `secret_projection`, and `[security.secret_keys].paths`.
pub fn secret_paths(merged: &Value) -> BTreeSet<String> {
    let mut paths = secret_projection(merged).0;
    let list = ["security", "secret_keys", "paths"];
    let list = list.iter().try_fold(merged, |at, key| at.get(key));
    let list = list.and_then(Value::as_array).into_iter().flatten();
    paths.extend(list.filter_map(Value::as_str).map(str::to_owned));
    paths
}

/// Takes the value of every path in `secret` out of `value`, which is at `prefix` ("" or "a.b.").
/// A path that goes through a list means every table in that list.
pub fn withhold(value: &mut Value, prefix: &str, secret: &BTreeSet<String>) {
    match value {
        Value::Table(table) => table.retain(|key, value| {
            let path = format!("{prefix}{key}");
            withhold(value, &format!("{path}."), secret);
            !secret.contains(&path)
        }),
        Value::Array(rows) => rows
            .iter_mut()
            .for_each(|row| withhold(row, prefix, secret)),
        _ => {}
    }
}

/// mios_toml.py's key transform for these families: upper-case, '.' and '-' to '_'.
fn py_key(rest: &str) -> String {
    rest.to_uppercase().replace(['.', '-'], "_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_projection_reads_the_list_from_the_tree() {
        let tree = |keys: &str| -> Value {
            format!("[identity]\ndefault_password = \"x\"\nusername = \"u\"\n[ttyd]\nauth_pass = \"\"\n[security.secret_keys]\nkeys = [{keys}]\n")
                .parse()
                .unwrap()
        };
        let (paths, names) = secret_projection(&tree(
            "\"MIOS_IDENTITY_DEFAULT_PASSWORD\", \"MIOS_TTYD_AUTH_PASS\"",
        ));
        assert!(paths.contains("identity.default_password") && paths.contains("ttyd.auth_pass"));
        for name in [
            "MIOS_IDENTITY_DEFAULT_PASSWORD",
            "MIOS_DEFAULT_PASSWORD",
            "MIOS_TTYD_AUTH_PASS",
        ] {
            assert!(names.contains(name), "{name} not projected");
        }
        assert!(!names.contains("MIOS_IDENTITY_USERNAME"));
        // Off the list, ttyd's login is no longer filtered: nothing is hardcoded.
        let (paths, names) = secret_projection(&tree("\"MIOS_IDENTITY_DEFAULT_PASSWORD\""));
        assert!(!paths.contains("ttyd.auth_pass") && !names.contains("MIOS_TTYD_AUTH_PASS"));
    }

    #[test]
    fn a_secret_is_withheld_also_from_every_row_of_a_list() {
        let read = |text: &str| -> Value { text.parse().unwrap() };
        let mut tree = read("a.b = 1\na.c = 2\nb = 3\n[[rows]]\np = 1\nn = 2\n[[rows]]\np.q = 1\n");
        let secret = ["a.b", "rows.p", "b.absent", "absent.x"].map(str::to_owned);
        withhold(&mut tree, "", &secret.into());
        assert_eq!(tree, read("a.c = 2\nb = 3\nrows = [{ n = 2 }, {}]\n"));
    }

    #[test]
    fn historical_game_category_inputs_are_input_only_and_canonical_values_win() {
        let original: Value = "[rust.categories.mons]\nbinary='mios-mons'\ndescription='game'\n"
            .parse()
            .unwrap();
        let metadata = registry(&original).unwrap();
        let entry = metadata
            .entries
            .iter()
            .find(|entry| entry.key == "rust.categories.mons.binary")
            .unwrap();
        assert!(entry.aliases.iter().any(|alias| alias.name
            == "MIOS_RUST_CATEGORIES_TAMAGOTCHI_BINARY"
            && alias.semantics == "input-only"));
        let mut legacy = original.clone();
        overlay_inputs(&mut legacy, |name| {
            (name == "MIOS_RUST_CATEGORIES_TAMAGOTCHI_BINARY").then(|| "custom-bin".into())
        })
        .unwrap();
        let exports = crate::emit::build_exports_map(&legacy, 0);
        assert_eq!(exports["MIOS_RUST_CATEGORIES_MONS_BINARY"], "custom-bin");
        assert!(!exports.contains_key("MIOS_RUST_CATEGORIES_TAMAGOTCHI_BINARY"));
        let mut canonical = original.clone();
        overlay_inputs(&mut canonical, |name| match name {
            "MIOS_RUST_CATEGORIES_MONS_BINARY" => Some("canonical-bin".into()),
            "MIOS_RUST_CATEGORIES_TAMAGOTCHI_BINARY" => Some("legacy-bin".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(
            crate::emit::build_exports_map(&canonical, 0)["MIOS_RUST_CATEGORIES_MONS_BINARY"],
            "canonical-bin"
        );
        assert!(get_aliases("mons.zoom_percent").is_empty());
        assert!(input_only_aliases("mons.zoom_percent").is_empty());
    }

    #[test]
    fn canonical_names_follow_capabilities_without_reader_abbreviations() {
        for (key, expected) in [
            ("identity.username", "MIOS_IDENTITY_USERNAME"),
            ("ports.agent_pipe", "MIOS_PORTS_AGENT_PIPE"),
            ("converge.timeout_s", "MIOS_CONVERGE_TIMEOUT_S"),
            ("units.worker@.service", "MIOS_UNITS_WORKER__SERVICE"),
        ] {
            assert_eq!(canonical_name(key), expected);
        }
    }

    #[test]
    fn registry_rejects_lexical_collisions_and_does_not_expose_values() {
        let good: Value = toml::from_str("[identity]\nusername='secret-canary'\n").unwrap();
        let output = serde_json::to_string(&registry(&good).unwrap()).unwrap();
        assert!(output.contains("MIOS_IDENTITY_USERNAME"));
        assert!(!output.contains("secret-canary"));
        let bad: Value = toml::from_str("[a]\nx_y=1\n[a.x]\ny=2\n").unwrap();
        let error = registry(&bad).unwrap_err();
        assert!(error.contains("MIOS_A_X_Y") && error.contains("a.x_y") && error.contains("a.x.y"));
    }

    #[test]
    fn ambiguous_aliases_and_tag_semantics_are_not_silently_folded() {
        let input: Value = toml::from_str("[identity]\nfullname='one'\n[user]\nname='two'\n[image.sidecars]\nk3s='docker.io/rancher/k3s:v1'\n").unwrap();
        let registry = registry(&input).unwrap();
        assert_eq!(
            registry.ambiguous_aliases["MIOS_USER_FULLNAME"],
            ["identity.fullname", "user.name"]
        );
        let image = registry
            .entries
            .iter()
            .find(|e| e.key == "image.sidecars.k3s")
            .unwrap();
        assert!(image
            .aliases
            .iter()
            .any(|a| a.name == "MIOS_K3S_VERSION" && a.semantics == "image-tag"));
    }

    #[test]
    fn forge_image_has_one_alias_writer() {
        let input: Value = toml::from_str(
            "[services.forge]\nimage='localhost/mios-forge:latest'\nport=1\n[image.sidecars]\nforge='${MIOS_SERVICES_FORGE_IMAGE}'\n",
        )
        .unwrap();
        let registry = registry(&input).unwrap();
        assert!(!registry.ambiguous_aliases.contains_key("MIOS_FORGE_IMAGE"));
        let writers: Vec<&str> = registry
            .entries
            .iter()
            .filter(|e| e.aliases.iter().any(|a| a.name == "MIOS_FORGE_IMAGE"))
            .map(|e| e.key.as_str())
            .collect();
        assert_eq!(writers, ["image.sidecars.forge"]);
        // Other [services.*] keys keep their MIOS_<SERVICE>_<KEY> alias.
        assert!(get_aliases("services.forge.port").contains(&"MIOS_FORGE_PORT".to_string()));
    }

    #[test]
    fn old_inputs_survive_and_canonical_inputs_win_without_secret_diagnostics() {
        let original: Value =
            toml::from_str("[ports]\nagent_pipe=8700\n[identity]\nusername='mios'\n").unwrap();
        let mut input = original.clone();
        overlay_inputs(&mut input, |key| {
            (key == "MIOS_PORT_AGENT_PIPE").then(|| "9100".into())
        })
        .unwrap();
        let exports = crate::emit::build_exports_map(&input, 0);
        assert_eq!(exports["MIOS_PORTS_AGENT_PIPE"], "9100");
        assert_eq!(exports["MIOS_AGENT_PIPE_PORT"], "9100");
        let env = BTreeMap::from([
            ("MIOS_USER", "secret-one"),
            ("MIOS_DEFAULT_USER", "secret-two"),
        ]);
        let mut conflict = original.clone();
        let error = overlay_inputs(&mut conflict, |key| env.get(key).map(|v| (*v).to_string()))
            .unwrap_err();
        assert!(error.contains("MIOS_USER") && error.contains("MIOS_DEFAULT_USER"));
        assert!(!error.contains("secret-one") && !error.contains("secret-two"));
        assert_eq!(
            conflict, original,
            "failed validation must not partially overlay input"
        );
        overlay_inputs(&mut conflict, |key| {
            if key == "MIOS_IDENTITY_USERNAME" {
                Some("canonical".into())
            } else {
                env.get(key).map(|v| (*v).to_string())
            }
        })
        .unwrap();
        assert_eq!(
            crate::emit::build_exports_map(&conflict, 0)["MIOS_IDENTITY_USERNAME"],
            "canonical"
        );
    }

    #[test]
    fn test_identity_aliases() {
        assert_eq!(
            get_aliases("identity.username"),
            vec!["MIOS_USER", "MIOS_DEFAULT_USER"]
        );
        assert_eq!(
            get_aliases("identity.hostname"),
            vec!["MIOS_HOSTNAME", "MIOS_DEFAULT_HOST"]
        );
    }

    #[test]
    fn test_ports_dual_alias() {
        assert_eq!(
            get_aliases("ports.llm_light"),
            vec!["MIOS_PORT_LLM_LIGHT", "MIOS_LLM_LIGHT_PORT"]
        );
        assert_eq!(
            get_aliases("ports.guacamole_web"),
            vec!["MIOS_PORT_GUACAMOLE", "MIOS_GUACAMOLE_PORT"]
        );
        assert!(get_aliases("ports.vnc").is_empty());
        assert!(get_aliases("ports.categories.agent.base").is_empty());
        assert!(get_aliases("ports.categories.edge.members").is_empty());
    }

    #[test]
    fn test_families_ported_from_mios_toml_py() {
        assert_eq!(
            get_aliases("urls.code_server"),
            vec!["MIOS_CODE_SERVER_URL"]
        );
        assert_eq!(
            get_aliases("urls.local_forge_repo"),
            vec!["MIOS_LOCAL_FORGE_REPO"]
        );
        assert!(get_aliases("urls.non_addressable").is_empty());
        assert!(get_aliases("urls.bootstrap_repo").is_empty());
        assert_eq!(
            get_aliases("bootstrap.bootstrap_repo"),
            vec!["MIOS_BOOTSTRAP_REPO_URL"]
        );
        assert_eq!(
            get_aliases("units.var-lib-nfs.mount"),
            vec!["MIOS_UNIT_VAR_LIB_NFS_MOUNT"]
        );
        assert_eq!(
            get_aliases("offline.backup_keep"),
            vec!["MIOS_PG_BACKUP_KEEP", "MIOS_OFFLINE_BACKUP_KEEP"]
        );
        assert_eq!(
            get_aliases("db.host"),
            vec![
                "MIOS_DB_HOST",
                "MIOS_POSTGRES_HOST",
                "MIOS_PG_HOST",
                "MIOS_PGVECTOR_HOST"
            ]
        );
        assert_eq!(
            get_aliases("code_server.bind"),
            vec!["MIOS_CODE_SERVER_BIND"]
        );
        assert_eq!(get_aliases("mios.repo-root"), vec!["MIOS_REPO_ROOT"]);
    }

    #[test]
    fn test_image_sidecars_aliases() {
        assert_eq!(
            get_aliases("image.sidecars.vllm"),
            vec!["MIOS_VLLM_IMAGE", "MIOS_VLLM_VERSION"]
        );
        assert_eq!(
            get_aliases("image.sidecars.k3s_version"),
            vec!["MIOS_K3S_VERSION"]
        );
    }
}
