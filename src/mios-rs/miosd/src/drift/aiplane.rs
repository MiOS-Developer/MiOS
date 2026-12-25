// AI-hint: AI-plane lint, hint coverage, and manifest integrity checks for miosd drift runner.
// AI-related: tools/native/mios-aiplane-lint, usr/lib/mios/agent-pipe/, src/mios-rs/mios-runtime/src/port/ai_tag.rs, usr/share/mios/ai/v1/, usr/share/mios/skills/, usr/share/containers/systemd/

use super::{audit, Check, DriftCtx, Verdict};
use regex::Regex;
use serde_json::Value as Json;
use std::collections::{BTreeMap, BTreeSet};

const SSOT: &str = "usr/share/mios/mios.toml";

pub struct AgentPipeBudgetsCheck;
impl Check for AgentPipeBudgetsCheck {
    fn id(&self) -> &'static str {
        "check_agent_pipe_budgets"
    }
    fn describe(&self) -> &'static str {
        "Assert agent pipe context token budgets are within bounds"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        super::audit::native(ctx, "mios-aiplane-lint", &[])
    }
}

pub struct VLLMNameCanonicalCheck;
impl Check for VLLMNameCanonicalCheck {
    fn id(&self) -> &'static str {
        "check_vllm_name_canonical"
    }
    fn describe(&self) -> &'static str {
        "Assert canonical MIOS_AI_VLLM_* environment variable naming"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict((|| {
            let pattern = Regex::new(r"MIOS_AI_(?:VLLM|SGLANG)_").map_err(|e| e.to_string())?;
            audit::scan(
                ctx,
                &["automation", "usr/lib/mios"],
                |path| path == "automation/98-drift-checks.sh",
                |line| pattern.is_match(line),
                "legacy long-form inference variable",
                "canonical inference variable scan",
            )
        })())
    }
}

pub struct HintCoverageCheck;
impl Check for HintCoverageCheck {
    fn id(&self) -> &'static str {
        "check_hint_coverage"
    }
    fn describe(&self) -> &'static str {
        "Assert AI-hint comment header coverage meets ratchet baseline"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(coverage(ctx))
    }
}

/// `path:line` of a `[table]` header, or of `key =` inside it, in mios.toml text.
fn ssot_at(text: &str, table: &str, key: Option<&str>) -> String {
    let mut active = false;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            active = header.split(']').next() == Some(table);
            if active && key.is_none() {
                return format!("{SSOT}:{}", index + 1);
            }
        } else if active && key.is_some() && line.split('=').next().map(str::trim) == key {
            return format!("{SSOT}:{}", index + 1);
        }
    }
    SSOT.to_owned()
}

/// The tagger that writes the headers also says here which files need one, so this check and
/// that tool cannot disagree.
#[cfg(unix)]
mod hints {
    use super::super::{audit, DriftCtx};
    use mios_runtime::port::ai_tag::Tagger;
    use std::collections::BTreeMap;
    use std::io::{ErrorKind, Read};
    use std::path::Path;

    /// The tagger looks for a header in this many characters, and for a NUL in the first bytes.
    const HEAD_CHARS: usize = 8192;
    const BINARY_PROBE: usize = 2048;

    /// The start of a file; None when there is no regular file at `path`.
    fn start(path: &Path, rel: &str) -> Result<Option<Vec<u8>>, String> {
        let mut bytes = Vec::new();
        match std::fs::metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{rel}: {e}")),
        }
        // A character is at most four bytes.
        std::fs::File::open(path)
            .and_then(|file| file.take(4 * HEAD_CHARS as u64).read_to_end(&mut bytes))
            .map_err(|e| format!("{rel}: {e}"))?;
        Ok(Some(bytes))
    }

    fn binary(bytes: &[u8]) -> bool {
        bytes.iter().take(BINARY_PROBE).any(|byte| *byte == 0)
    }

    /// Every file of a tree without git. A symlinked directory is listed, never entered.
    fn walk(
        root: &Path,
        under: &str,
        tagger: &Tagger,
        out: &mut Vec<String>,
    ) -> Result<(), String> {
        let at = |e: std::io::Error| format!("{under}: {e}");
        for entry in std::fs::read_dir(root.join(under)).map_err(at)? {
            let entry = entry.map_err(at)?;
            let name = entry.file_name();
            let rel = Path::new(under).join(name).to_string_lossy().into_owned();
            if !entry.file_type().map_err(at)?.is_dir() {
                out.push(rel);
            } else if !tagger.skip_dir.is_match(&rel) {
                walk(root, &rel, tagger, out)?;
            }
        }
        Ok(())
    }

    /// Every taggable file, and whether it carries a hint: its own, or for a compiled program
    /// the one `[aihints.<tool>]` holds. Paths are matched relative to the root, so the name of
    /// a parent directory cannot hide the tree.
    pub fn census(ctx: &DriftCtx, config: &toml::Value) -> Result<BTreeMap<String, bool>, String> {
        let tagger = Tagger::new(config).map_err(|e| e.to_string())?;
        let sidecars = tagger.sidecars(&ctx.root.to_string_lossy());
        let mut candidates = Vec::new();
        if ctx.git_ok {
            candidates = audit::tracked(ctx)?;
            candidates.retain(|rel| !tagger.skip_dir.is_match(rel));
        } else {
            walk(&ctx.root, "", &tagger, &mut candidates)?;
        }
        let mut found = BTreeMap::new();
        for rel in candidates {
            let path = ctx.root.join(&rel);
            let Some(bytes) = start(&path, &rel)?.filter(|bytes| !binary(bytes)) else {
                continue;
            };
            if tagger.indexable(&path.to_string_lossy()) {
                let text = String::from_utf8_lossy(&bytes);
                let head: String = text.chars().take(HEAD_CHARS).collect();
                let hinted = !tagger.existing_hint(&head).is_empty() || sidecars.contains_key(&rel);
                found.insert(rel, hinted);
            }
        }
        for rel in sidecars.into_keys() {
            if start(&ctx.root.join(&rel), &rel)?.is_some_and(|bytes| binary(&bytes)) {
                found.insert(rel, true);
            }
        }
        Ok(found)
    }
}

/// The tagger is part of the Unix runtime tools only.
#[cfg(not(unix))]
mod hints {
    use super::super::DriftCtx;
    use std::collections::BTreeMap;

    pub fn census(_: &DriftCtx, _: &toml::Value) -> Result<BTreeMap<String, bool>, String> {
        Err("AI-hint coverage cannot be measured on this system: run it on Linux".into())
    }
}

fn coverage(ctx: &DriftCtx) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let ceiling = audit::at(&config, "ai_tag.max_untagged")?
        .as_integer()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or("SSOT ai_tag.max_untagged must be a non-negative integer")?;
    let files = hints::census(ctx, &config)?;
    let missing: Vec<&String> = files
        .iter()
        .filter(|(_, hinted)| !**hinted)
        .map(|(rel, _)| rel)
        .collect();
    let untagged = missing.len();
    let at = || {
        audit::read(&ctx.root, SSOT)
            .map(|text| ssot_at(&text, "ai_tag", Some("max_untagged")))
            .unwrap_or_else(|_| SSOT.to_owned())
    };
    let mut errors = Vec::new();
    if untagged > ceiling {
        errors.extend(missing.iter().map(|rel| {
            format!("{rel}:1: taggable file has no AI-hint header in its first 40 lines")
        }));
        errors.push(format!("{}: {untagged} untagged > [ai_tag].max_untagged {ceiling}; tag them with mios-ai-tag, or raise the ceiling only for prompt/data files that must stay header-free", at()));
    } else if untagged < ceiling && ctx.git_ok && !ctx.in_image && !ctx.incomplete_tree {
        // The SSOT comment's own defect: "shrink-only, set to the measured count";
        // slack lets that many new untagged files land unseen. Only a complete
        // tracked tree measures the true count (an image context holds a subset).
        errors.push(format!("{}: [ai_tag].max_untagged {ceiling} leaves {} file(s) of slack over the measured {untagged} untagged; lower it to {untagged}", at(), ceiling - untagged));
    }
    audit::finish(files.len(), errors, &format!("AI-hint coverage: {} of {} taggable file(s) tagged, {untagged} untagged, ceiling [ai_tag].max_untagged {ceiling}", files.len() - untagged, files.len()))
}

pub struct StructuredAIManifestCheck;
impl Check for StructuredAIManifestCheck {
    fn id(&self) -> &'static str {
        "check_structured"
    }
    fn describe(&self) -> &'static str {
        "Assert structured AI manifest reference integrity"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(structured(ctx))
    }
}

const UNIT_DIRS: [&str; 3] = [
    "usr/share/containers/systemd",
    "usr/lib/systemd/system",
    "etc/containers/systemd",
];
const AI_V1: &str = "usr/share/mios/ai/v1";

/// Shell-style expansion against the SSOT port exports (`MIOS_PORTS_<KEY>` =
/// [ports].<key>); an unknown variable takes its `:-default`, as it would unset.
/// Endpoints and units float their ports, so a literal-port match alone would
/// compare no lane at all.
fn expand(text: &str, ports: &BTreeMap<String, String>, placeholder: &Regex) -> String {
    placeholder
        .replace_all(text, |c: &regex::Captures| {
            let name = c.get(1).or_else(|| c.get(3)).map_or("", |m| m.as_str());
            ports
                .get(name)
                .cloned()
                .or_else(|| c.get(2).map(|m| m.as_str().to_owned()))
                .unwrap_or_else(|| c.get(0).map_or("", |m| m.as_str()).to_owned())
        })
        .into_owned()
}

fn tool_references(ctx: &DriftCtx, rel: &str, doc: &Json, errors: &mut Vec<String>) -> usize {
    let Some(entries) = doc.get("data").and_then(Json::as_array) else {
        errors.push(format!("{rel}: data must be an array of tool entries"));
        return 0;
    };
    let mut count = 0;
    for entry in entries.iter().filter_map(Json::as_object) {
        for key in ["chat_completions", "responses", "schema_output"] {
            let Some(target) = entry
                .get(key)
                .and_then(Json::as_str)
                .filter(|t| t.starts_with("/usr/"))
            else {
                continue;
            };
            count += 1;
            let name = entry
                .get("name")
                .map_or_else(|| "null".to_owned(), Json::to_string);
            let relative = target.trim_start_matches('/');
            if relative.split('/').any(|part| part == "..") {
                errors.push(format!("{rel}: {name} {key} -> {target} escapes /usr"));
            } else if !ctx.root.join(relative).exists() {
                errors.push(format!("{rel}: {name} {key} -> {target} is missing from the tree; ship it or drop the reference"));
            }
        }
    }
    count
}

fn unit_text(sections: &toml::Table, out: &mut String) {
    for directives in sections.values().filter_map(toml::Value::as_table) {
        for (key, value) in directives {
            let values = value
                .as_array()
                .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
            for value in values {
                let value = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                out.push_str(&format!("{key}={value}\n"));
            }
        }
    }
}

/// Units the SSOT declares, as (file name, directives). Most Quadlets are
/// rendered from `[containers.*]` at build time and are absent from a source
/// checkout, where the declaration is the shipped unit. Of a multi-engine
/// container only the selected engine's directives ship.
fn declared_units(config: &toml::Value) -> Vec<(String, String)> {
    let table = |key: &str| config.get(key).and_then(toml::Value::as_table);
    let mut out = Vec::new();
    for (name, spec) in table("containers").into_iter().flatten() {
        let Some(spec) = spec.as_table().filter(|s| s.contains_key("Container")) else {
            continue;
        };
        let mut sections = spec.clone();
        let engine = sections.remove("engine");
        let mut text = String::new();
        unit_text(&sections, &mut text);
        if let Some(engine) = &engine {
            let variant = engine
                .get("select")
                .and_then(toml::Value::as_str)
                .and_then(|key| audit::at(config, key).ok()?.as_str())
                .and_then(|selected| engine.get(selected)?.as_table());
            if let Some(variant) = variant {
                unit_text(variant, &mut text);
            }
        }
        out.push((format!("{name}.container"), text));
    }
    for (name, spec) in table("units").into_iter().flatten() {
        let spec = spec.as_table().filter(|s| s.contains_key("Service"));
        if let Some(spec) = spec.filter(|_| name.ends_with(".service")) {
            let mut text = String::new();
            unit_text(spec, &mut text);
            out.push((name.clone(), text));
        }
    }
    out
}

fn structured(ctx: &DriftCtx) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let text = audit::read(&ctx.root, SSOT)?;
    let ports: BTreeMap<String, String> = audit::at(&config, "ports")?
        .as_table()
        .ok_or("SSOT ports must be a table")?
        .iter()
        .filter_map(|(key, value)| {
            value.as_integer().map(|port| {
                (
                    format!("MIOS_PORTS_{}", key.to_uppercase()),
                    port.to_string(),
                )
            })
        })
        .collect();
    let compile = |source: &str| Regex::new(source).map_err(|e| e.to_string());
    let placeholder =
        compile(r"\$(?:\{([A-Za-z_][A-Za-z0-9_]*)(?::-([^}]*))?\}|([A-Za-z_][A-Za-z0-9_]*))")?;
    let listeners = [
        compile(r":(\d{4,5})\b")?,
        compile(r"(?:--port[= ]|PublishPort[= ])(\d{4,5})")?,
    ];
    let local = compile(r"://(?:localhost|127\.0\.0\.1|host\.containers\.internal):(\d{4,5})")?;
    let unresolved = compile(r"://(?:localhost|127\.0\.0\.1|host\.containers\.internal):\$")?;
    let floated = compile(
        r"://(?:localhost|127\.0\.0\.1|host\.containers\.internal):\$\{?MIOS_PORTS_([A-Z0-9_]+)",
    )?;
    let mut errors = Vec::new();

    let mut units = declared_units(&config);
    for dir in UNIT_DIRS {
        match super::security::present(ctx, dir) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                errors.push(e);
                continue;
            }
        }
        for path in super::security::walk(ctx, dir, false)? {
            if !path.ends_with(".container") && !path.ends_with(".service") {
                continue;
            }
            let bytes = std::fs::read(ctx.root.join(&path)).map_err(|e| format!("{path}: {e}"))?;
            let name = path.rsplit('/').next().unwrap_or_default().to_owned();
            units.push((name, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
    let mut served = BTreeSet::new();
    // Services that name no port: their program reads it from [ports] itself, so
    // the one named for a port key (mios-<key>) is what serves that key's lane.
    let mut portless = BTreeSet::new();
    for (name, unit) in &units {
        let unit = expand(unit, &ports, &placeholder);
        let found: Vec<String> = listeners
            .iter()
            .flat_map(|listener| listener.captures_iter(&unit))
            .filter_map(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
            .collect();
        if let Some(stem) = name.strip_suffix(".service").filter(|_| found.is_empty()) {
            portless.insert(stem);
        }
        served.extend(found);
    }
    let units = units
        .iter()
        .map(|(name, _)| name)
        .collect::<BTreeSet<_>>()
        .len();
    if units == 0 {
        errors.push(format!(
            "{}: no .container/.service unit found, so no lane can be shown served",
            UNIT_DIRS.join(", ")
        ));
    }

    let mut lanes = 0;
    for (name, node) in config
        .get("nodes")
        .and_then(toml::Value::as_table)
        .into_iter()
        .flatten()
    {
        let Some(node) = node.as_table() else {
            continue;
        };
        let at = ssot_at(&text, &format!("nodes.{name}"), None);
        let endpoint = match node.get("endpoint").map(toml::Value::as_str) {
            None => "",
            Some(Some(endpoint)) => endpoint.trim(),
            Some(None) => {
                errors.push(format!("{at}: [nodes.{name}] endpoint must be a string"));
                continue;
            }
        };
        if endpoint.is_empty() {
            continue;
        } // inert node, skipped by the loader
        let resolved = expand(endpoint, &ports, &placeholder);
        if let Some(port) = local.captures(&resolved).and_then(|c| c.get(1)) {
            lanes += 1;
            // A lane served on the Windows host (WSL loopback) names the host
            // server config that serves it; that config must exist and listen on
            // the lane's resolved port, or the lane is as dangling as before.
            let host_served = match node.get("host_served").map(toml::Value::as_str) {
                None => None,
                Some(Some(path)) => Some(path.trim()),
                Some(None) => {
                    errors.push(format!(
                        "{at}: [nodes.{name}] host_served must be a repo path"
                    ));
                    continue;
                }
            };
            if let Some(path) = host_served {
                match std::fs::read_to_string(ctx.root.join(path)) {
                    Ok(body)
                        if body
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .windows(2)
                            .any(|w| {
                                w[0].eq_ignore_ascii_case("-Port") && w[1] == port.as_str()
                            })
                            || body.contains(&format!(":{}", port.as_str())) => {}
                    Ok(_) => errors.push(format!(
                        "{at}: [nodes.{name}] host_served {path} does not listen on localhost:{}",
                        port.as_str()
                    )),
                    Err(e) => errors.push(format!("{at}: [nodes.{name}] host_served {path}: {e}")),
                }
            } else if !served.contains(port.as_str())
                && !floated
                    .captures(endpoint)
                    .and_then(|c| c.get(1))
                    .is_some_and(|key| {
                        let unit =
                            format!("mios-{}", key.as_str().to_lowercase().replace('_', "-"));
                        portless.contains(unit.as_str())
                    })
            {
                errors.push(format!("{at}: [nodes.{name}] endpoint {endpoint} -> localhost:{} is served by no shipped unit (dangling lane); ship a unit that listens on it, declare the host server config that serves it (host_served), or move the lane to an operator overlay", port.as_str()));
            }
        } else if unresolved.is_match(&resolved) {
            errors.push(format!("{at}: [nodes.{name}] endpoint {endpoint} names a port variable that is not an SSOT [ports] key"));
        } // a remote endpoint is an operator overlay, unverifiable from the tree
    }
    if lanes == 0 {
        errors.push(format!(
            "{SSOT}: no [nodes.*] endpoint resolves to a localhost lane, so no lane was checked"
        ));
    }

    let table = |key: &str| config.get(key).and_then(toml::Value::as_table);
    let observability = table("observability");
    match observability.and_then(|o| o.get("surface_default")) {
        None => errors.push(format!(
            "{}: [observability] surface_default is missing",
            ssot_at(&text, "observability", None)
        )),
        Some(value) if !matches!(value.as_str(), Some("clean" | "inline")) => errors.push(format!(
            "{}: [observability] surface_default {value} must be 'clean' or 'inline'",
            ssot_at(&text, "observability", Some("surface_default"))
        )),
        Some(_) => {}
    }
    let channels = observability
        .and_then(|o| o.get("channels"))
        .and_then(toml::Value::as_table);
    for key in [
        "thinking",
        "plan",
        "tool_call",
        "tool_result",
        "source",
        "content",
    ] {
        if !channels.is_some_and(|c| c.contains_key(key)) {
            errors.push(format!(
                "{}: [observability.channels] key '{key}' is missing",
                ssot_at(&text, "observability.channels", None)
            ));
        }
    }
    for lane in ["light", "sglang", "vllm"] {
        let Some(spec) = table("lanes").and_then(|l| l.get(lane)) else {
            errors.push(format!("{SSOT}: [lanes.{lane}] section is missing"));
            continue;
        };
        for key in [
            "stream_thinking",
            "tool_call_parser",
            "reasoning_parser",
            "constrained_tools",
        ] {
            if !spec.as_table().is_some_and(|t| t.contains_key(key)) {
                errors.push(format!(
                    "{}: [lanes.{lane}].{key} is missing",
                    ssot_at(&text, &format!("lanes.{lane}"), None)
                ));
            }
        }
    }
    for key in ["tool_loop_limit", "reflexion_limit", "reflexion_enable"] {
        if !table("agent_pipe").is_some_and(|t| t.contains_key(key)) {
            errors.push(format!(
                "{}: [agent_pipe].{key} is missing",
                ssot_at(&text, "agent_pipe", None)
            ));
        }
    }

    let mut names = Vec::new();
    for entry in std::fs::read_dir(ctx.root.join(AI_V1))
        .map_err(|e| format!("{AI_V1}: {e}; the ai/v1 manifest directory is required"))?
    {
        names.push(
            entry
                .map_err(|e| format!("{AI_V1}: {e}"))?
                .file_name()
                .to_string_lossy()
                .into_owned(),
        );
    }
    names.sort();
    let (mut manifests, mut references, mut tools) = (0, 0, false);
    for name in names.iter().filter(|name| name.ends_with(".json")) {
        manifests += 1;
        let rel = format!("{AI_V1}/{name}");
        let doc: Json = match std::fs::read(ctx.root.join(&rel)) {
            Err(e) => {
                errors.push(format!("{rel}: unreadable: {e}"));
                continue;
            }
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(doc) => doc,
                Err(e) => {
                    errors.push(format!("{rel}:{}: does not parse as JSON: {e}", e.line()));
                    continue;
                }
            },
        };
        if name == "tools.json" {
            tools = true;
            references += tool_references(ctx, &rel, &doc, &mut errors);
        }
    }
    if manifests == 0 {
        errors.push(format!("{AI_V1}: no *.json manifest found"));
    }
    if !tools {
        errors.push(format!(
            "{AI_V1}/tools.json: missing, so no tool reference was resolved"
        ));
    } else if references == 0 {
        errors.push(format!(
            "{AI_V1}/tools.json: declares no /usr/ reference, so none was resolved"
        ));
    }
    audit::finish(lanes + units + manifests + references, errors, &format!(
        "structured AI plane: {lanes} localhost lane(s) served by {units} shipped unit(s), SSOT observability/lanes/agent_pipe keys present, {manifests} ai/v1 manifest(s) parsed, {references} tools.json reference(s) resolved"))
}

pub struct CapabilityManifestCheck;
impl Check for CapabilityManifestCheck {
    fn id(&self) -> &'static str {
        "check_capability_manifest"
    }
    fn describe(&self) -> &'static str {
        "Assert capability manifest matches SSOT definitions"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(capabilities(ctx))
    }
}

// Ported from mios_pipe/lifecycle/capreg.py (project_from_toml + diff_capabilities),
// the core of mios-ai-capabilities-gen. No native generator renders this file.
const CAPS: &str = "usr/share/mios/ai/v1/capabilities.generated.json";
const SKILLS: &str = "usr/share/mios/skills";

type Key = (String, String);

struct Capability {
    tier: String,
    platforms: Vec<String>,
}

/// SSOT [ai].permission_tiers, safest first. The committed artifact is projected
/// at the top of the lattice (the generator's ceiling=interactive, "every
/// known-tier capability"), so a tier is admitted iff it is a known one.
struct Tiers {
    raw: Vec<String>,
    known: Vec<String>,
}

impl Tiers {
    fn rank(&self, tier: &str) -> usize {
        let tier = tier.trim().to_lowercase();
        self.known
            .iter()
            .position(|known| *known == tier)
            .unwrap_or(self.known.len())
    }
    fn allowed(&self, tier: &str) -> bool {
        self.rank(tier) < self.known.len()
    }
}

fn toml_truthy(value: &toml::Value) -> bool {
    match value {
        toml::Value::String(s) => !s.is_empty(),
        toml::Value::Integer(n) => *n != 0,
        toml::Value::Float(f) => f.classify() != std::num::FpCategory::Zero,
        toml::Value::Boolean(b) => *b,
        toml::Value::Array(a) => !a.is_empty(),
        toml::Value::Table(t) => !t.is_empty(),
        toml::Value::Datetime(_) => true,
    }
}

fn json_truthy(value: &Json) -> bool {
    match value {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Number(n) => n
            .as_f64()
            .is_some_and(|f| f.classify() != std::num::FpCategory::Zero),
        Json::String(s) => !s.is_empty(),
        Json::Array(a) => !a.is_empty(),
        Json::Object(o) => !o.is_empty(),
    }
}

fn json_text(value: &Json) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn permission(spec: &toml::Table) -> String {
    match spec.get("permission") {
        None => "read".to_owned(),
        Some(toml::Value::String(tier)) => tier.clone(),
        Some(other) => other.to_string(),
    }
}

/// capreg skill_steps(): body.steps[].verb, the DAG edges out of a skill.
fn skill_steps(spec: &Json) -> Result<Vec<String>, String> {
    let body = spec.get("body").filter(|b| json_truthy(b)).unwrap_or(spec);
    if !body.is_object() {
        return Err("body must be a JSON object".into());
    }
    let steps = match body.get("steps") {
        Some(Json::Array(steps)) => steps.as_slice(),
        Some(other) if json_truthy(other) => return Err("body.steps must be an array".into()),
        _ => return Ok(Vec::new()),
    };
    let mut verbs = Vec::new();
    for verb in steps
        .iter()
        .filter_map(|step| step.as_object()?.get("verb"))
        .filter(|v| json_truthy(v))
    {
        verbs.push(
            verb.as_str()
                .ok_or_else(|| format!("step verb {verb} must be a string"))?
                .to_owned(),
        );
    }
    Ok(verbs)
}

fn skills(ctx: &DriftCtx) -> Result<BTreeMap<String, Vec<String>>, String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(ctx.root.join(SKILLS))
        .map_err(|e| format!("{SKILLS}: {e}; the structured skills directory is required"))?
    {
        let name = entry
            .map_err(|e| format!("{SKILLS}: {e}"))?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.ends_with(".json") && !name.starts_with('.') {
            files.push(name);
        }
    }
    files.sort();
    let mut skills = BTreeMap::new();
    for file in files {
        let rel = format!("{SKILLS}/{file}");
        let bytes = std::fs::read(ctx.root.join(&rel)).map_err(|e| format!("{rel}: {e}"))?;
        let spec: Json = serde_json::from_slice(&bytes)
            .map_err(|e| format!("{rel}:{}: does not parse as JSON: {e}", e.line()))?;
        if !spec.is_object() {
            return Err(format!("{rel}: a skill must be a JSON object"));
        }
        let name = match spec.get("name").filter(|n| json_truthy(n)) {
            None => file.trim_end_matches(".json").to_owned(),
            Some(Json::String(name)) => name.clone(),
            Some(other) => return Err(format!("{rel}: name {other} must be a string")),
        };
        let steps = skill_steps(&spec).map_err(|e| format!("{rel}: {e}"))?;
        // Python's dict kept the last file silently, so one skill vanished from the
        // projection and the committed manifest could not show it.
        if skills.insert(name.clone(), steps).is_some() {
            return Err(format!(
                "{rel}: skill {name} is declared by more than one file"
            ));
        }
    }
    Ok(skills)
}

/// capreg skill_effective_tier(): a skill is no safer than the most privileged
/// capability it reaches; a dangling component is unknown (never admitted) and a
/// skill cycle takes the strictest known tier.
fn skill_tier(
    name: &str,
    skills: &BTreeMap<String, Vec<String>>,
    verbs: &BTreeMap<&str, String>,
    tiers: &Tiers,
    seen: &BTreeSet<String>,
) -> String {
    if seen.contains(name) {
        return tiers.raw.last().cloned().unwrap_or_default();
    }
    let mut seen = seen.clone();
    seen.insert(name.to_owned());
    let (mut best, mut best_rank) = ("read".to_owned(), None);
    for component in skills.get(name).into_iter().flatten() {
        let tier = if let Some(tier) = verbs.get(component.as_str()) {
            tier.clone()
        } else if skills.contains_key(component) {
            skill_tier(component, skills, verbs, tiers, &seen)
        } else {
            return "(unknown)".to_owned();
        };
        let rank = tiers.rank(&tier);
        if best_rank.is_none_or(|previous| rank > previous) {
            best_rank = Some(rank);
            best = tier;
        }
    }
    best
}

fn projection(ctx: &DriftCtx, config: &toml::Value) -> Result<BTreeMap<Key, Capability>, String> {
    let raw = audit::strings(config, "ai.permission_tiers")?;
    let known: Vec<String> = raw.iter().map(|tier| tier.trim().to_lowercase()).collect();
    if known.is_empty() || known.iter().any(String::is_empty) {
        return Err("SSOT ai.permission_tiers must be a non-empty lattice of named tiers".into());
    }
    let tiers = Tiers { raw, known };
    let empty = toml::Table::new();
    let section = |key: &str| {
        config
            .get(key)
            .and_then(toml::Value::as_table)
            .unwrap_or(&empty)
    };
    // Agent verbs carry `section`; entries without one are configurator buttons.
    let verbs: BTreeMap<&str, String> = section("verbs")
        .iter()
        .filter_map(|(name, spec)| {
            spec.as_table()
                .filter(|t| t.contains_key("section"))
                .map(|t| (name.as_str(), permission(t)))
        })
        .collect();
    let mut out = BTreeMap::new();
    for (name, tier) in &verbs {
        if tiers.allowed(tier) {
            out.insert(
                ("verb".to_owned(), (*name).to_owned()),
                Capability {
                    tier: tier.clone(),
                    platforms: Vec::new(),
                },
            );
        }
    }
    for (name, spec) in section("recipes")
        .iter()
        .filter_map(|(name, spec)| spec.as_table().map(|t| (name, t)))
    {
        let tier = permission(spec);
        if !tiers.allowed(&tier) {
            continue;
        }
        let platforms = ["linux", "windows"]
            .into_iter()
            .filter(|p| spec.get(*p).is_some_and(toml_truthy))
            .map(str::to_owned)
            .collect();
        out.insert(
            ("recipe".to_owned(), name.clone()),
            Capability { tier, platforms },
        );
    }
    let skills = skills(ctx)?;
    for (name, uses) in &skills {
        let tier = skill_tier(name, &skills, &verbs, &tiers, &BTreeSet::new());
        if !tiers.allowed(&tier)
            || !uses
                .iter()
                .filter_map(|verb| verbs.get(verb.as_str()))
                .all(|t| tiers.allowed(t))
        {
            continue;
        }
        out.insert(
            ("skill".to_owned(), name.clone()),
            Capability {
                tier,
                platforms: Vec::new(),
            },
        );
    }
    Ok(out)
}

fn capabilities(ctx: &DriftCtx) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let generated = projection(ctx, &config)?;
    let bytes = std::fs::read(ctx.root.join(CAPS))
        .map_err(|e| format!("{CAPS}: {e}; regenerate it with mios-ai-capabilities-gen"))?;
    let doc: Json = serde_json::from_slice(&bytes)
        .map_err(|e| format!("{CAPS}:{}: does not parse as JSON: {e}", e.line()))?;
    let none: &[Json] = &[];
    let data = match doc
        .as_object()
        .ok_or_else(|| format!("{CAPS}: must be a JSON object"))?
        .get("data")
    {
        None | Some(Json::Null) => none,
        Some(Json::Array(data)) => data.as_slice(),
        Some(_) => return Err(format!("{CAPS}: data must be an array")),
    };
    let mut errors = Vec::new();
    let mut committed: BTreeMap<Key, (Option<&Json>, Vec<String>)> = BTreeMap::new();
    for entry in data {
        let entry = entry
            .as_object()
            .ok_or_else(|| format!("{CAPS}: data entry {entry} is not an object"))?;
        let field = |key: &str| entry.get(key).map_or_else(String::new, json_text);
        let key = (field("kind"), field("name"));
        let mut platforms = match entry.get("platforms") {
            Some(Json::Array(list)) => list.iter().map(json_text).collect(),
            Some(other) if json_truthy(other) => vec![json_text(other)],
            _ => Vec::new(),
        };
        platforms.sort();
        if committed
            .insert(key.clone(), (entry.get("tier"), platforms))
            .is_some()
        {
            errors.push(format!("{CAPS}: duplicate entry {}:{}", key.0, key.1));
        }
    }
    for (kind, name) in generated.keys().filter(|key| !committed.contains_key(*key)) {
        errors.push(format!(
            "{CAPS}: + {kind}:{name} (in SSOT, missing from committed)"
        ));
    }
    for (kind, name) in committed.keys().filter(|key| !generated.contains_key(*key)) {
        errors.push(format!(
            "{CAPS}: - {kind}:{name} (committed, no longer in SSOT)"
        ));
    }
    for ((kind, name), capability) in &generated {
        let Some((tier, platforms)) = committed.get(&(kind.clone(), name.clone())) else {
            continue;
        };
        if tier.and_then(Json::as_str) != Some(capability.tier.as_str()) {
            errors.push(format!(
                "{CAPS}: ~ {kind}:{name} tier {} -> \"{}\"",
                tier.map_or_else(|| "None".to_owned(), Json::to_string),
                capability.tier
            ));
        }
        if *platforms != capability.platforms {
            errors.push(format!(
                "{CAPS}: ~ {kind}:{name} platforms {platforms:?} -> {:?}",
                capability.platforms
            ));
        }
    }
    if !errors.is_empty() {
        errors.push(format!("{CAPS}: stale against {SSOT} [verbs.*]+[recipes.*] and {SKILLS}/*.json; regenerate with mios-ai-capabilities-gen"));
    }
    let subjects = generated
        .keys()
        .chain(committed.keys())
        .collect::<BTreeSet<_>>()
        .len();
    audit::finish(subjects, errors, &format!("capability manifest: {} SSOT capabilities match {CAPS} by kind, name, tier and platforms", generated.len()))
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::super::audit::table::{self, Plant::*};
    use super::*;

    const HINTS: &[(&str, &str)] = &[
        (SSOT, "# AI-hint: settings\n[ai_tag]\nmax_untagged = 1\n"),
        ("a.sh", "#!/bin/sh\n# AI-hint: tagged script\n"),
        ("doc.md", "<!-- AI-hint: tagged doc -->\n"),
        (
            "wrapped.sh",
            "# AI-hint: \"\n#     the wrapped continuation carries it\n",
        ),
        (
            "tool",
            "#!/usr/bin/env python3\n# AI-hint: tool without an extension\n",
        ),
        ("prompt.md", "header-free prompt\n"),
        ("LICENSE", "no shebang\n"),
        ("data.json", "{}\n"),
        ("target/build.sh", "echo\n"),
        ("image.png", "x"),
        ("blob.sh", "\0binary"),
    ];
    const UNTAGGED: &str = ":1: taggable file has no AI-hint header in its first 40 lines";

    const NAMES: &[(&str, &str)] = &[
        ("automation/10-a.sh", "echo ok\n"),
        ("usr/lib/mios/b.sh", "MIOS_VLLM_X=1\n"),
    ];

    #[test]
    fn source_checks_report_exactly_what_each_tree_deserves() {
        let late = format!("{}# AI-hint: past the window\n", "\n".repeat(40));
        let mut wrong = table::run(
            &HintCoverageCheck,
            HINTS,
            &[
                ("at the ceiling", &[], Ok("5 of 6 taggable file(s) tagged, 1 untagged, ceiling [ai_tag].max_untagged 1")),
                (
                    "a file over the ceiling",
                    &[Put("planted.md", "another header-free doc\n")],
                    Err(&[
                        &format!("planted.md{UNTAGGED}"),
                        &format!("prompt.md{UNTAGGED}"),
                        "mios.toml:3: 2 untagged > [ai_tag].max_untagged 1; tag them with mios-ai-tag",
                    ]),
                ),
                (
                    "the ceiling is the SSOT's",
                    &[Swap(SSOT, "= 1", "= 0")],
                    Err(&["prompt.md:1:", "1 untagged > [ai_tag].max_untagged 0"]),
                ),
                (
                    "an empty hint is none",
                    &[Put("empty.sh", "# AI-hint: \"\"\n")],
                    Err(&["empty.sh:1:", "prompt.md:1:", "2 untagged >"]),
                ),
                (
                    "a hint after 40 lines is none",
                    &[Put("late.sh", &late)],
                    Err(&["late.sh:1:", "prompt.md:1:", "2 untagged >"]),
                ),
                (
                    "a compiled program with a registered hint",
                    &[
                        Put("usr/bin/tool", "\x7fELF\0"),
                        Add(SSOT, "[aihints.tool]\npath = '/usr/bin/tool'\nhint = 'Compiled.'\n"),
                    ],
                    Ok("6 of 7 taggable"),
                ),
                ("a compiled program without one", &[Put("usr/bin/tool", "\x7fELF\0")], Ok("5 of 6 taggable")),
                (
                    "a compiled program registered with an empty hint",
                    &[
                        Put("usr/bin/tool", "\x7fELF\0"),
                        Add(SSOT, "[aihints.tool]\npath = 'usr/bin/tool'\nhint = ''\n"),
                    ],
                    Ok("5 of 6 taggable"),
                ),
                (
                    "a registered program that is not in the tree",
                    &[Add(SSOT, "[aihints.tool]\npath = 'usr/bin/tool'\nhint = 'x'\n")],
                    Ok("5 of 6 taggable"),
                ),
                (
                    "a registered hint covers a text file",
                    &[Add(SSOT, "[aihints.prompt]\npath = 'prompt.md'\nhint = 'x'\n")],
                    Ok("6 of 6 taggable"),
                ),
                (
                    "slack in a repository, where untracked files do not count",
                    &[Swap(SSOT, "= 1", "= 3"), Git("."), Put("scratch.md", "untracked\n")],
                    Err(&["mios.toml:3: [ai_tag].max_untagged 3 leaves 2 file(s) of slack over the measured 1 untagged; lower it to 1"]),
                ),
                ("a repository at its ceiling", &[Git("."), Put("scratch.md", "untracked\n")], Ok("5 of 6 taggable")),
                ("slack is not measured without a repository", &[Swap(SSOT, "= 1", "= 3")], Ok("5 of 6")),
                ("nor in an incomplete tree", &[Git("."), Drop("prompt.md")], Ok("5 of 5 taggable")),
                ("no taggable file", &[Git("data.json")], Err(&["no subjects examined"])),
                ("an unreadable file", &[Link("x.sh", "/proc/self/mem")], Err(&["x.sh: Input/output error"])),
                ("a link to nothing", &[Link("x.sh", "gone")], Ok("5 of 6 taggable")),
                (
                    "no ceiling",
                    &[Swap(SSOT, "max_untagged", "other")],
                    Err(&["SSOT ai_tag.max_untagged is missing"]),
                ),
                (
                    "a ceiling that is no count",
                    &[Swap(SSOT, "= 1", "= -1")],
                    Err(&["SSOT ai_tag.max_untagged must be a non-negative integer"]),
                ),
                ("no SSOT", &[Drop(SSOT)], Err(&["usr/share/mios/mios.toml: No such file"])),
            ],
        );
        wrong.extend(table::run(
            &VLLMNameCanonicalCheck,
            NAMES,
            &[
                ("short names", &[], Ok("scan: 2 subject(s) examined")),
                (
                    "both long names, also inside a longer one",
                    &[
                        Add(
                            "automation/10-a.sh",
                            "MIOS_AI_VLLM_NAME=1\nMIOS_AI_SGLANG_NAME=1\n",
                        ),
                        Put("usr/lib/mios/deep/c.py", "OLD_MIOS_AI_VLLM_NAME = 1\n"),
                    ],
                    Err(&[
                        "automation/10-a.sh:2: legacy long-form inference variable",
                        "automation/10-a.sh:3: legacy long-form inference variable",
                        "usr/lib/mios/deep/c.py:1: legacy long-form inference variable",
                    ]),
                ),
                (
                    "the gate script names them to forbid them",
                    &[Put("automation/98-drift-checks.sh", "MIOS_AI_VLLM_\n")],
                    Ok("2 subject"),
                ),
                (
                    "text that is not UTF-8 is still read",
                    &[Raw("usr/lib/mios/b.sh", b"\xe9 MIOS_AI_VLLM_X\n")],
                    Err(&["usr/lib/mios/b.sh:1: "]),
                ),
                (
                    "a binary is no subject",
                    &[Put("usr/lib/mios/b.sh", "\0MIOS_AI_VLLM_X")],
                    Ok("1 subject"),
                ),
                (
                    "zero-byte files are no subjects",
                    &[Put("automation/10-a.sh", ""), Put("usr/lib/mios/b.sh", "")],
                    Err(&["no subjects examined"]),
                ),
                (
                    "a directory is gone",
                    &[Drop("usr/lib/mios")],
                    Err(&["required source directory usr/lib/mios is missing"]),
                ),
            ],
        ));
        let tool = "tools/mios-aiplane-lint";
        wrong.extend(table::run(
            &AgentPipeBudgetsCheck,
            &[],
            &[
                (
                    "the tool passes",
                    &[Link(tool, "/bin/echo")],
                    Ok("mios-aiplane-lint [] exit 0: --root /"),
                ),
                (
                    "the tool fails",
                    &[Link(tool, "/bin/false")],
                    Err(&["mios-aiplane-lint [] exit status: 1"]),
                ),
                (
                    "the tool is absent",
                    &[],
                    Err(&["required native mios-aiplane-lint unavailable"]),
                ),
            ],
        ));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const LIGHT: &str = "usr/share/containers/systemd/light.container";
    const CPU: &str = "usr/lib/systemd/system/cpu.service";
    const HOST: &str = "usr/share/mios/windows/host.cfg";
    const TOOLS: &str = "usr/share/mios/ai/v1/tools.json";
    const TOOL: &str = "usr/lib/mios/tools/t.json";
    /// Nodes only: every other key the check asks for is absent.
    const LANES: &str = "[ports]
llm_light = 8500
cpu_node = 8510
llm_pool = 8530
[nodes.local-light]
endpoint = 'http://localhost:${MIOS_PORTS_LLM_LIGHT}/v1'
[nodes.remote]
endpoint = 'http://peer.tailnet:9000/v1'
[nodes.inert]
endpoint = ''
";
    const SURFACE: &str = "[observability]
surface_default = 'clean'
[observability.channels]
thinking = true
plan = true
tool_call = true
tool_result = true
source = true
content = true
[agent_pipe]
tool_loop_limit = 8
reflexion_limit = 2
reflexion_enable = true
";
    const ENGINES: &str = "[lanes.light]
stream_thinking = true
tool_call_parser = 'a'
reasoning_parser = 'b'
constrained_tools = true
[lanes.sglang]
stream_thinking = true
tool_call_parser = 'a'
reasoning_parser = 'c'
constrained_tools = true
[lanes.vllm]
stream_thinking = true
tool_call_parser = 'a'
reasoning_parser = 'c'
constrained_tools = true
";
    /// Units the SSOT declares: an engine container, and a program that reads its own port.
    const ENGINE: &str = "[ai]
engine = 'gpu'
[containers.mios-llm-light.Container]
Image = 'x'
[containers.mios-llm-light.engine]
select = 'ai.engine'
[containers.mios-llm-light.engine.gpu.Container]
Exec = ['--port ${MIOS_PORTS_LLM_LIGHT}']
";
    const POOL_NODE: &str =
        "[nodes.pool]\nendpoint = 'http://127.0.0.1:${MIOS_PORTS_LLM_POOL}/v1'\n";
    const POOL: &str = "[units.'mios-llm-pool.service'.Service]\nExecStart = '/usr/bin/serve'\n";
    const CPU_NODE: &str =
        "[nodes.local-cpu]\nendpoint = 'http://127.0.0.1:${MIOS_PORTS_CPU_NODE}/v1'\n";
    const CPU_UNIT: &str =
        "[Service]\nExecStart=/usr/bin/server --port ${MIOS_PORTS_CPU_NODE:-1}\n";
    const HOSTED: &str = "host_served = 'usr/share/mios/windows/host.cfg'\n";

    const CAPS_SSOT: &str = "[ai]
permission_tiers = ['read', 'write', 'interactive']
[verbs.alpha]
section = 'Core'
permission = 'write'
[verbs.button]
desc = 'configurator button, not an agent verb'
[verbs.root]
section = 'Core'
permission = 'admin'
[recipes.list]
linux = 'ls'
windows = ''
";
    const COMMITTED: &str = r#"{"object":"mios.capability.manifest","data":[
{"name":"list","kind":"recipe","tier":"read","platforms":["linux"]},
{"name":"flow","kind":"skill","tier":"write","uses":["alpha"]},
{"name":"alpha","kind":"verb","tier":"write"}]}"#;
    const FLOW: &str = "usr/share/mios/skills/flow.json";
    const DANGLING: &str = "usr/share/mios/skills/dangling.json";
    const STALE: &str = "stale against usr/share/mios/mios.toml [verbs.*]+[recipes.*] and usr/share/mios/skills/*.json; regenerate with mios-ai-capabilities-gen";

    #[test]
    fn manifest_checks_report_exactly_what_each_tree_deserves() {
        let ssot = [LANES, SURFACE, ENGINES].concat();
        let tree = [
            (SSOT, &*ssot),
            (
                LIGHT,
                "[Container]\nExec=--listen 0.0.0.0:${MIOS_PORTS_LLM_LIGHT}\n",
            ),
            (
                TOOLS,
                r#"{"data":[{"name":"t","chat_completions":"/usr/lib/mios/tools/t.json","schema_output":null}]}"#,
            ),
            (TOOL, "{}"),
        ];
        let hosted = [CPU_NODE, HOSTED].concat();
        let mut wrong = table::run(
            &StructuredAIManifestCheck,
            &tree,
            &[
                (
                    "a served lane",
                    &[],
                    Ok("1 localhost lane(s) served by 1 shipped unit(s), SSOT observability/lanes/agent_pipe keys present, 1 ai/v1 manifest(s) parsed, 1 tools.json reference(s) resolved"),
                ),
                (
                    "a lane no unit serves",
                    &[Add(SSOT, CPU_NODE)],
                    Err(&["[nodes.local-cpu] endpoint http://127.0.0.1:${MIOS_PORTS_CPU_NODE}/v1 -> localhost:8510 is served by no shipped unit (dangling lane)"]),
                ),
                ("a second lane with its service", &[Add(SSOT, CPU_NODE), Put(CPU, CPU_UNIT)], Ok("2 localhost lane(s) served by 2")),
                (
                    "a lane and a unit with plain port numbers",
                    &[
                        Add(SSOT, "[nodes.plain]\nendpoint = 'http://host.containers.internal:9100/v1'\n"),
                        Put("etc/containers/systemd/p.container", "[Container]\nPublishPort=9100\n"),
                    ],
                    Ok("2 localhost lane(s) served by 2"),
                ),
                (
                    "a host lane without its config",
                    &[Add(SSOT, &hosted)],
                    Err(&["[nodes.local-cpu] host_served usr/share/mios/windows/host.cfg: No such file"]),
                ),
                (
                    "a host config on another port",
                    &[Add(SSOT, &hosted), Put(HOST, "-File srv.ps1 -Mode Server -Port 9999\n")],
                    Err(&["host_served usr/share/mios/windows/host.cfg does not listen on localhost:8510"]),
                ),
                (
                    "a host config on the lane's port",
                    &[Add(SSOT, &hosted), Put(HOST, "-File srv.ps1 -Mode Server -Port 8510\n")],
                    Ok("2 localhost lane(s) served by 1"),
                ),
                (
                    "a host config that names an address",
                    &[Add(SSOT, &hosted), Put(HOST, "listen 0.0.0.0:8510\n")],
                    Ok("2 localhost lane(s) served by 1"),
                ),
                (
                    "node keys that are not text",
                    &[
                        Add(SSOT, "[nodes.a]\nendpoint = 1\n[nodes.b]\nendpoint = 'http://localhost:8500'\nhost_served = 1\n"),
                    ],
                    Err(&["[nodes.a] endpoint must be a string", "[nodes.b] host_served must be a repo path"]),
                ),
                (
                    "a port variable the SSOT does not have",
                    &[Add(SSOT, "[nodes.local-typo]\nendpoint = 'http://localhost:${MIOS_PORTS_NOPE}/v1'\n")],
                    Err(&["[nodes.local-typo] endpoint http://localhost:${MIOS_PORTS_NOPE}/v1 names a port variable that is not an SSOT [ports] key"]),
                ),
                (
                    "no local lane",
                    &[Swap(SSOT, "localhost:${MIOS_PORTS_LLM_LIGHT}", "peer:9001")],
                    Err(&["no [nodes.*] endpoint resolves to a localhost lane"]),
                ),
                (
                    "no unit",
                    &[Drop(LIGHT)],
                    Err(&["no .container/.service unit found", "localhost:8500 is served by no shipped unit"]),
                ),
                (
                    "a tracked unit directory is gone",
                    &[Put(CPU, CPU_UNIT), Git("."), Drop("usr/share/containers")],
                    Err(&[
                        "usr/share/containers/systemd: tracked directory is missing from the tree",
                        "localhost:8500 is served by no shipped unit",
                    ]),
                ),
                (
                    "a manifest that does not parse",
                    &[Put("usr/share/mios/ai/v1/broken.json", "{")],
                    Err(&["usr/share/mios/ai/v1/broken.json:1: does not parse as JSON"]),
                ),
                (
                    "a manifest that cannot be read",
                    &[Put("usr/share/mios/ai/v1/dir.json/x", "")],
                    Err(&["usr/share/mios/ai/v1/dir.json: unreadable: "]),
                ),
                ("other files beside the manifests", &[Put("usr/share/mios/ai/v1/note.txt", "{")], Ok("1 ai/v1 manifest(s)")),
                (
                    "a reference to a file that is gone",
                    &[Drop(TOOL)],
                    Err(&["tools.json: \"t\" chat_completions -> /usr/lib/mios/tools/t.json is missing from the tree"]),
                ),
                (
                    "each kind of reference",
                    &[Put(TOOLS, r#"{"data":["x",{"name":"a","responses":"/usr/a"},{"schema_output":"/usr/b"},{"name":"c","responses":"/usr/../c"},{"responses":"/opt/d"}]}"#)],
                    Err(&["\"a\" responses -> /usr/a is missing", "null schema_output -> /usr/b is missing", "\"c\" responses -> /usr/../c escapes /usr"]),
                ),
                (
                    "a tool list without entries",
                    &[Put(TOOLS, "{}")],
                    Err(&["tools.json: data must be an array", "tools.json: declares no /usr/ reference"]),
                ),
                (
                    "no tool list",
                    &[Drop(TOOLS), Put("usr/share/mios/ai/v1/x.json", "{}")],
                    Err(&["ai/v1/tools.json: missing, so no tool reference was resolved"]),
                ),
                (
                    "no manifest",
                    &[Drop(TOOLS), Put("usr/share/mios/ai/v1/x", "")],
                    Err(&["ai/v1: no *.json manifest found", "ai/v1/tools.json: missing"]),
                ),
                ("no manifest directory", &[Drop("usr/share/mios/ai")], Err(&["the ai/v1 manifest directory is required"])),
                (
                    "an unknown surface",
                    &[Swap(SSOT, "'clean'", "'loud'")],
                    Err(&["[observability] surface_default \"loud\" must be 'clean' or 'inline'"]),
                ),
                ("the other surface", &[Swap(SSOT, "'clean'", "'inline'")], Ok("1 localhost lane(s)")),
                (
                    "some required keys are gone",
                    &[
                        Swap(SSOT, "reflexion_enable = true\n", ""),
                        Swap(SSOT, "plan = true\n", ""),
                        Swap(SSOT, "reasoning_parser = 'b'\n", ""),
                        Swap(SSOT, "[lanes.vllm]", "[lanes.other]"),
                    ],
                    Err(&[
                        "[observability.channels] key 'plan' is missing",
                        "[lanes.light].reasoning_parser is missing",
                        "[lanes.vllm] section is missing",
                        "[agent_pipe].reflexion_enable is missing",
                    ]),
                ),
                (
                    "every required section is gone",
                    &[Put(SSOT, LANES)],
                    Err(&[
                        "[observability] surface_default is missing",
                        "[observability.channels] key 'thinking' is missing",
                        "[observability.channels] key 'plan' is missing",
                        "[observability.channels] key 'tool_call' is missing",
                        "[observability.channels] key 'tool_result' is missing",
                        "[observability.channels] key 'source' is missing",
                        "[observability.channels] key 'content' is missing",
                        "[lanes.light] section is missing",
                        "[lanes.sglang] section is missing",
                        "[lanes.vllm] section is missing",
                        "[agent_pipe].tool_loop_limit is missing",
                        "[agent_pipe].reflexion_limit is missing",
                        "[agent_pipe].reflexion_enable is missing",
                    ]),
                ),
                (
                    "a lane section without its keys",
                    &[Put(SSOT, &[LANES, SURFACE, "[lanes.light]\n[lanes.sglang]\n[lanes.vllm]\n"].concat())],
                    Err(&[
                        "[lanes.light].stream_thinking is missing",
                        "[lanes.light].tool_call_parser is missing",
                        "[lanes.light].reasoning_parser is missing",
                        "[lanes.light].constrained_tools is missing",
                        "[lanes.sglang].stream_thinking is missing",
                        "[lanes.sglang].tool_call_parser is missing",
                        "[lanes.sglang].reasoning_parser is missing",
                        "[lanes.sglang].constrained_tools is missing",
                        "[lanes.vllm].stream_thinking is missing",
                        "[lanes.vllm].tool_call_parser is missing",
                        "[lanes.vllm].reasoning_parser is missing",
                        "[lanes.vllm].constrained_tools is missing",
                    ]),
                ),
                ("no SSOT", &[Drop(SSOT)], Err(&["usr/share/mios/mios.toml: No such file"])),
                ("a tracked SSOT is gone", &[Git("."), Drop("usr")], Err(&["usr/share/mios/mios.toml: No such file"])),
            ],
        );

        let ssot = [&*ssot, ENGINE, POOL_NODE].concat();
        let tree = [(SSOT, &*ssot), tree[2], tree[3]];
        const POOL_DANGLES: &str = "localhost:8530 is served by no shipped unit";
        wrong.extend(table::run(
            &StructuredAIManifestCheck,
            &tree,
            &[
                (
                    "units the SSOT declares",
                    &[Add(SSOT, POOL)],
                    Ok("2 localhost lane(s) served by 2"),
                ),
                (
                    "an engine that is not selected ships nothing",
                    &[Add(SSOT, POOL), Swap(SSOT, "engine.gpu", "engine.cpu")],
                    Err(&["localhost:8500 is served by no shipped unit"]),
                ),
                (
                    "a declared unit on another port",
                    &[Add(SSOT, POOL), Swap(SSOT, "/serve", "/serve --port 9999")],
                    Err(&[POOL_DANGLES]),
                ),
                (
                    "a policy table declares no unit",
                    &[Add(
                        SSOT,
                        "[units.'mios-llm-pool.service']\nenable = true\n",
                    )],
                    Err(&[POOL_DANGLES]),
                ),
            ],
        ));

        let tree = [
            (SSOT, CAPS_SSOT),
            (CAPS, COMMITTED),
            (
                FLOW,
                r#"{"name":"flow","body":{"steps":[{"verb":"alpha"}]}}"#,
            ),
            (DANGLING, r#"{"body":{"steps":[{"verb":"missing"}]}}"#),
        ];
        // Tier "?" and no platforms, so every entry of the projection shows in the findings.
        let unknown = |names: &[&str]| {
            let entry = |name: &&str| {
                let (kind, name) = name.split_once(':').unwrap();
                format!(r#"{{"kind":"{kind}","name":"{name}","tier":"?"}}"#)
            };
            format!(
                r#"{{"data":[{}]}}"#,
                names.iter().map(entry).collect::<Vec<_>>().join(",")
            )
        };
        let all = unknown(&[
            "recipe:both",
            "recipe:bare",
            "recipe:win",
            "skill:deep",
            "skill:idle",
            "skill:loop1",
            "skill:loop2",
            "skill:mixed",
            "skill:peek",
            "verb:key",
            "verb:look",
            "verb:plain",
            "verb:shell",
        ]);
        let mut cases = "[ai]\npermission_tiers = ['read', 'write', 'interactive']\n".to_owned();
        for (name, body) in [
            (
                "verbs.look",
                "section = 'x'\npermission = 'READ'\ntier = 'common'",
            ),
            ("verbs.plain", "section = 'x'"),
            ("verbs.key", "section = 'x'\npermission = 'write'"),
            ("verbs.shell", "section = 'x'\npermission = 'interactive'"),
            ("verbs.weird", "section = 'x'\npermission = 'superuser'"),
            ("verbs.blank", "section = 'x'\npermission = ''"),
            (
                "recipes.both",
                "permission = 'read'\nwindows = 'explorer'\nlinux = 'xdg-open'",
            ),
            (
                "recipes.win",
                "permission = 'interactive'\nwindows = 'shutdown'",
            ),
            ("recipes.bare", ""),
            ("recipes.weird", "permission = 'superuser'\nlinux = 'x'"),
        ] {
            cases.push_str(&format!("[{name}]\n{body}\n"));
        }
        let steps = |verbs: &[&str]| {
            let steps: Vec<_> = verbs
                .iter()
                .map(|verb| serde_json::json!({"verb": verb}))
                .collect();
            serde_json::json!({"body": {"steps": steps}}).to_string()
        };
        let skill = |name: &str| format!("{SKILLS}/{name}.json");
        wrong.extend(table::run(
            &CapabilityManifestCheck,
            &tree,
            &[
                (
                    "in step",
                    &[],
                    Ok("capability manifest: 3 SSOT capabilities match"),
                ),
                (
                    "another tier",
                    &[Swap(
                        CAPS,
                        r#""verb","tier":"write""#,
                        r#""verb","tier":"read""#,
                    )],
                    Err(&["~ verb:alpha tier \"read\" -> \"write\"", STALE]),
                ),
                (
                    "another platform",
                    &[Swap(CAPS, r#"["linux"]"#, r#"["linux","windows"]"#)],
                    Err(&[
                        "~ recipe:list platforms [\"linux\", \"windows\"] -> [\"linux\"]",
                        STALE,
                    ]),
                ),
                (
                    "a verb that is not committed",
                    &[Add(SSOT, "[verbs.beta]\nsection = 'Core'\n")],
                    Err(&["+ verb:beta (in SSOT, missing from committed)", STALE]),
                ),
                (
                    "a verb the lattice no longer admits, and the skill that uses it",
                    &[Swap(SSOT, "permission = 'write'", "permission = 'admin'")],
                    Err(&[
                        "- skill:flow (committed, no longer in SSOT)",
                        "- verb:alpha (committed, no longer in SSOT)",
                        STALE,
                    ]),
                ),
                (
                    "the tier and platforms of every kind of entry",
                    &[
                        Put(SSOT, &cases),
                        Put(CAPS, &all),
                        Drop(FLOW),
                        Put(&skill("deep"), &steps(&["look", "mixed"])),
                        Put(&skill("mixed"), &steps(&["key", "look"])),
                        Put(&skill("peek"), &steps(&["look"])),
                        Put(&skill("idle"), &steps(&[])),
                        Put(&skill("loop1"), &steps(&["loop2"])),
                        Put(&skill("loop2"), &steps(&["loop1"])),
                    ],
                    Err(&[
                        "~ recipe:bare tier \"?\" -> \"read\"",
                        "~ recipe:both tier \"?\" -> \"read\"",
                        "~ recipe:both platforms [] -> [\"linux\", \"windows\"]",
                        "~ recipe:win tier \"?\" -> \"interactive\"",
                        "~ recipe:win platforms [] -> [\"windows\"]",
                        "~ skill:deep tier \"?\" -> \"write\"",
                        "~ skill:idle tier \"?\" -> \"read\"",
                        "~ skill:loop1 tier \"?\" -> \"interactive\"",
                        "~ skill:loop2 tier \"?\" -> \"interactive\"",
                        "~ skill:mixed tier \"?\" -> \"write\"",
                        "~ skill:peek tier \"?\" -> \"READ\"",
                        "~ verb:key tier \"?\" -> \"write\"",
                        "~ verb:look tier \"?\" -> \"READ\"",
                        "~ verb:plain tier \"?\" -> \"read\"",
                        "~ verb:shell tier \"?\" -> \"interactive\"",
                        STALE,
                    ]),
                ),
                (
                    "one skill in two files",
                    &[Put(&skill("again"), r#"{"name":"flow"}"#)],
                    Err(&["skills/flow.json: skill flow is declared by more than one file"]),
                ),
                (
                    "a skill that does not parse",
                    &[Put(FLOW, "{")],
                    Err(&["skills/flow.json:1: does not parse as JSON"]),
                ),
                (
                    "steps that are no list",
                    &[Put(FLOW, r#"{"body":{"steps":1}}"#)],
                    Err(&["skills/flow.json: body.steps must be an array"]),
                ),
                (
                    "no skill directory",
                    &[Drop(SKILLS)],
                    Err(&["the structured skills directory is required"]),
                ),
                (
                    "an entry committed twice",
                    &[Swap(
                        CAPS,
                        "[\n{",
                        "[{\"name\":\"flow\",\"kind\":\"skill\"},\n{",
                    )],
                    Err(&["duplicate entry skill:flow", STALE]),
                ),
                (
                    "no manifest",
                    &[Drop(CAPS)],
                    Err(&["capabilities.generated.json: No such file"]),
                ),
                (
                    "a truncated manifest",
                    &[Put(CAPS, "{")],
                    Err(&["capabilities.generated.json:1: does not parse as JSON"]),
                ),
                (
                    "a manifest without a list",
                    &[Put(CAPS, r#"{"data":1}"#)],
                    Err(&["capabilities.generated.json: data must be an array"]),
                ),
                (
                    "no lattice",
                    &[Swap(SSOT, "['read', 'write', 'interactive']", "[]")],
                    Err(&["SSOT ai.permission_tiers must be a non-empty lattice"]),
                ),
                (
                    "nothing declared and nothing committed",
                    &[
                        Put(SSOT, "[ai]\npermission_tiers = ['read']\n"),
                        Put(CAPS, r#"{"data":[]}"#),
                        Drop(FLOW),
                        Drop(DANGLING),
                    ],
                    Err(&["no subjects examined"]),
                ),
            ],
        ));
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}
