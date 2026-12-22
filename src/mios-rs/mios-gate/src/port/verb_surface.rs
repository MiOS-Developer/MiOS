// AI-hint: Checks of the verb and agent tables in mios.toml: backend scripts exist and do something, agents are fully declared, the committed verb catalog is current, and the smoke manifest names only real things.
// AI-related: src/mios-rs/mios-gate/src/port/support.rs, usr/share/mios/mios.toml, usr/share/mios/ai/v1/tools.generated.json, usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py
use super::support::{at, present, repr, repr_list, repr_str, ssot, strings, toml_file, under};
use super::support::{tool_present, Check, Ctx, SSOT};
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

pub const CHECKS: &[super::Named] = &[
    ("verb-stub-backends", |ctx: &Ctx| {
        or_cannot_run(verb_stub_backends(&ctx.root))
    }),
    ("agent-schema", |ctx: &Ctx| {
        or_cannot_run(agent_schema(&ctx.root))
    }),
    ("ai-manifest", |ctx: &Ctx| {
        or_cannot_run(ai_manifest(&ctx.root))
    }),
    ("smoke-manifest", |ctx: &Ctx| {
        or_cannot_run(smoke_manifest(&ctx.root))
    }),
];
pub const TOOLS: &[super::Tool] = &[];

fn or_cannot_run(outcome: Result<Check, String>) -> Check {
    outcome.unwrap_or_else(Check::cannot_run)
}

/// The value at `dotted`; a parent that is not a table is an error, not an absent value.
fn entry<'a>(data: &'a Value, dotted: &str) -> Result<Option<&'a Value>, String> {
    let mut found = data;
    for key in dotted.split('.') {
        let parent = found
            .as_table()
            .ok_or_else(|| format!("{SSOT}: a parent of {dotted} is not a table"))?;
        match parent.get(key) {
            None => return Ok(None),
            Some(value) => found = value,
        }
    }
    Ok(Some(found))
}

/// The table at `dotted`; one of another type is an error, not an empty table.
fn table<'a>(data: &'a Value, dotted: &str) -> Result<Option<&'a Table>, String> {
    match entry(data, dotted)? {
        None => Ok(None),
        Some(Value::Table(t)) => Ok(Some(t)),
        Some(_) => Err(format!("{SSOT}: [{dotted}] is not a table")),
    }
}

/// The list at `dotted`, empty when absent; another type is an error, not an empty list.
fn list<'a>(data: &'a Value, dotted: &str) -> Result<&'a [Value], String> {
    match entry(data, dotted)? {
        None => Ok(&[]),
        Some(Value::Array(a)) => Ok(a),
        Some(_) => Err(format!("{SSOT}: {dotted} is not a list")),
    }
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::String(s) => !s.is_empty(),
        Value::Integer(i) => *i != 0,
        Value::Float(f) => *f != 0.0,
        Value::Boolean(b) => *b,
        Value::Datetime(_) => true,
        Value::Array(a) => !a.is_empty(),
        Value::Table(t) => !t.is_empty(),
    }
}

/// Python's `str()`.
fn py_str(value: &Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
}

/// Python's `int(value or 0)`; None where it raises.
fn py_int(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Integer(i)) => Some(*i),
        Some(Value::Float(f)) => f.is_finite().then_some(*f as i64),
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse().ok(),
        Some(v) if truthy(v) => v.as_bool().map(i64::from),
        _ => Some(0),
    }
}

/// An I/O error as Python words it.
fn os_error(e: &std::io::Error, path: &Path) -> String {
    let text = e.to_string();
    let message = text.split(" (os error").next().unwrap_or(&text);
    let path = repr_str(&path.to_string_lossy());
    match e.raw_os_error() {
        Some(code) => format!("[Errno {code}] {message}: {path}"),
        None => format!("{message}: {path}"),
    }
}

/// Every file below `dir` that no dot-name hides, through links; none when there is no `dir`.
fn visible_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let unlisted = |e: std::io::Error| format!("{}: {e}", dir.display());
    let entries = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        entries => entries.map_err(unlisted)?,
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(unlisted)?;
        if !entry.file_name().to_string_lossy().starts_with('.') {
            paths.push(entry.path());
        }
    }
    paths.sort();
    for path in paths {
        if path.is_dir() {
            visible_files(&path, out)?;
        } else if path.is_file() {
            out.push(path);
        }
    }
    Ok(())
}

/// Absolute paths the native catalog installs a binary at, for binaries a workspace crate builds.
fn native_installed(root: &Path, data: &Value) -> Result<HashSet<String>, String> {
    let mut built = HashSet::new();
    let workspaces = list(data, "build.native.workspaces")?;
    for workspace in workspaces.iter().filter_map(Value::as_str) {
        let dir = root.join(workspace);
        let Ok(manifest) = toml_file(&dir.join("Cargo.toml")) else {
            continue;
        };
        for member in strings(&manifest, "workspace.members") {
            let Ok(member) = toml_file(&dir.join(member).join("Cargo.toml")) else {
                continue;
            };
            let bins = member.get("bin").and_then(Value::as_array);
            let names = bins.into_iter().flatten().filter_map(|b| b.get("name"));
            let names = names.chain(at(&member, "package.name"));
            built.extend(names.filter_map(Value::as_str).map(str::to_owned));
        }
    }
    let mut installed = HashSet::new();
    let categories = table(data, "build.native.categories")?;
    let categories = categories.into_iter().flatten().map(|(_, c)| c);
    for category in categories.filter(|c| c.is_table()) {
        let compat_dirs = list(category, "compat_dirs")?.iter();
        let dirs = compat_dirs.chain(category.get("install_dir"));
        let dirs = dirs.filter_map(Value::as_str).filter(|d| !d.is_empty());
        let binaries = list(category, "binaries")?.iter();
        for binary in binaries
            .filter_map(Value::as_str)
            .filter(|b| built.contains(*b))
        {
            let dirs = dirs.clone();
            installed.extend(dirs.map(|d| format!("{}/{binary}", d.trim_end_matches('/'))));
        }
    }
    Ok(installed)
}

fn missing_backends(
    root: &Path,
    installed: &HashSet<String>,
    prefix: &str,
    verbs: &Table,
    findings: &mut Vec<String>,
) -> Result<(), String> {
    for (key, verb) in verbs.iter().filter(|(k, _)| *k != "_defaults") {
        let Some(verb) = verb.as_table() else {
            continue;
        };
        let name = format!("{prefix}{key}");
        let command = ["cmd", "exec"]
            .iter()
            .filter_map(|k| verb.get(*k))
            .find(|c| truthy(c));
        let Some(command) = command else {
            missing_backends(root, installed, &format!("{name}."), verb, findings)?;
            continue;
        };
        let command = command
            .as_str()
            .ok_or_else(|| format!("{SSOT}: the command of verb {name} is not a string"))?;
        let program = command.split_whitespace().next().unwrap_or("");
        let ours = ["/usr/libexec/mios/", "/installation/"]
            .iter()
            .any(|d| program.starts_with(d));
        let rel = program.trim_start_matches('/');
        if ours && !root.join(rel).exists() && !installed.contains(program) {
            findings.push(format!(
                "Verb {name} backend script missing: {rel} \
                 (neither tracked nor a buildable [build.native] catalog binary installed there)"
            ));
        }
    }
    Ok(())
}

fn verb_stub_backends(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err("SSOT mios.toml missing".into());
    }
    let data = ssot(root)?;
    let inert = Regex::new(
        r"^(echo|printf|set\s+-|exit\s+[0-9]+|true|return\s+[0-9]+|export\s+[A-Z_]+=|usage\(\)\s*\{|:\s*;\s*|\}\s*;\s*)$",
    )
    .map_err(|e| e.to_string())?;
    let mut scripts = Vec::new();
    for dir in ["usr/libexec/mios", "installation"] {
        visible_files(&root.join(dir), &mut scripts)?;
    }
    if scripts.is_empty() {
        return Err("no backend script under usr/libexec/mios or installation".into());
    }
    let mut findings = Vec::new();
    for path in scripts {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.contains('.') && !name.ends_with(".sh") && !name.ends_with(".ps1") {
            continue;
        }
        let rel = under(&path, root);
        match std::fs::read(&path) {
            Err(e) => findings.push(format!(
                "{rel}: Cannot read file {}: {}",
                path.display(),
                os_error(&e, &path)
            )),
            Ok(bytes) => {
                // Undecodable bytes are dropped: they do not make a line code.
                let body: String = bytes.utf8_chunks().map(|c| c.valid()).collect();
                let does_something = body
                    .split(['\n', '\r'])
                    .map(str::trim)
                    .any(|l| !l.is_empty() && !l.starts_with('#') && !inert.is_match(l));
                if !does_something {
                    findings.push(format!(
                        "{rel}: Script body is a stub (produces no side effects)"
                    ));
                }
            }
        }
    }
    let installed = native_installed(root, &data)?;
    if let Some(verbs) = table(&data, "verbs")? {
        missing_backends(root, &installed, "", verbs, &mut findings)?;
    }
    Ok(Check::of(
        findings,
        "every backend script has a body and every verb a backend",
    ))
}

const AGENT_KEYS: [&str; 31] = [
    "kind",
    "endpoint",
    "model",
    "role",
    "job",
    "default",
    "fanout",
    "enabled",
    "lane",
    "sub_lane",
    "health_gate",
    "transport",
    "timeout_s",
    "strengths",
    "cpu_endpoint",
    "cpu_model",
    "failover_agents",
    "denied_verbs",
    "allowed_verbs",
    "max_permission",
    "api",
    "vram_mb",
    "ram_mb",
    "tool_capable",
    "research_only",
    "auth",
    "trust",
    "engines",
    "nodes",
    "backend",
    "privilege_group",
];

fn agent_schema(root: &Path) -> Result<Check, String> {
    if !present(root, &root.join(SSOT))? {
        return Ok(Check::pass("skipped: this tree has no mios.toml"));
    }
    let data = ssot(root)?;
    let scheme = Regex::new("^[a-z]+://").map_err(|e| e.to_string())?;
    let bare_port = Regex::new(r":\d{2,5}(/|$)").map_err(|e| e.to_string())?;
    let defaults = table(&data, "agents")?.and_then(|a| a.get("_defaults"));
    let (mut findings, mut notes, mut default_agents) = (Vec::new(), Vec::new(), 0);
    for (name, agent) in table(&data, "agents")?.into_iter().flatten() {
        let Some(agent) = agent.as_table().filter(|_| !name.starts_with('_')) else {
            continue;
        };
        let at = format!("[agents.{name}]");
        if agent.is_empty() {
            findings.push(format!("{at} agent table is empty"));
            continue;
        }
        for key in ["role", "job", "lane", "health_gate"] {
            if !agent.contains_key(key) {
                findings.push(format!("{at} missing required field '{key}' in block"));
            }
        }
        if !agent.contains_key("model") && !agent.contains_key("endpoint") {
            findings.push(format!("{at} must declare 'model' or 'endpoint' in block"));
        }
        let field = |key: &str| agent.get(key).or_else(|| defaults?.get(key));
        let words = |key| field(key).map(py_str).unwrap_or_default().trim().to_owned();
        let flag = |key| field(key).is_some_and(truthy);
        let kind = words("kind").to_lowercase();
        let endpoint = words("endpoint");
        let gated = flag("health_gate");
        let enabled = field("enabled").is_none_or(truthy);
        let is_default = flag("default");
        default_agents += usize::from(is_default);
        let host = scheme.replace(&endpoint, "");
        let host = host.split('/').next().unwrap_or("");
        let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
        let local = ["localhost", "127.0.0.1", "::1", "0.0.0.0", ""].contains(&host);
        if local && !is_default && enabled && ["", "local-http"].contains(&&*kind) && !gated {
            findings.push(format!("{at} LOCAL + non-default + enabled but no health_gate=true (or enabled=false): a dead endpoint is treated as live -> DAG sink -> merged_chars=0"));
        }
        if kind == "cli" {
            if !gated && enabled {
                findings.push(format!(
                    "{at} kind=cli must set health_gate=true OR enabled=false"
                ));
            }
            let timeout = py_int(field("timeout_s"))
                .ok_or_else(|| format!("{SSOT}: {at}.timeout_s is not a number"))?;
            if timeout <= 0 {
                findings.push(format!(
                    "{at} kind=cli must set timeout_s>0 (fail-fast budget)"
                ));
            }
        }
        if kind == "node" && (words("api").is_empty() || words("lane").is_empty()) {
            findings.push(format!("{at} kind=node must set api + lane"));
        }
        if ["remote-http", "edge", "mobile"].contains(&&*kind) && !gated {
            findings.push(format!("{at} kind={kind} must set health_gate=true"));
        }
        if bare_port.is_match(&endpoint) && !endpoint.contains("${MIOS_PORT") {
            notes.push(format!(
                "(advisory)    {at}.endpoint bare :PORT literal (use ${{MIOS_PORT_*}}): {endpoint}"
            ));
        }
        for key in agent.keys().filter(|k| !AGENT_KEYS.contains(&k.as_str())) {
            let key = repr_str(key);
            notes.push(format!(
                "(advisory)    {at} unknown key {key} (not in the canonical agent schema)"
            ));
        }
    }
    if default_agents > 1 {
        findings.push(format!(
            "{default_agents} [agents.*] set default=true; at most one is allowed"
        ));
    }
    let mut check = Check::of(
        findings,
        "every [agents.*] entry satisfies the agent schema",
    );
    check.notes = notes;
    Ok(check)
}

/// The verb catalog as `mios-ai-manifest-gen` projects it, by verb. A verb without a section is a
/// configurator button, not a verb.
fn verb_catalog(data: &Value) -> Result<BTreeMap<String, serde_json::Value>, String> {
    let verbs = table(data, "verbs")?.into_iter().flatten();
    let catalog = verbs
        .filter(|(_, spec)| spec.get("section").is_some())
        .map(|(name, spec)| {
            let text = |key, default: &str| spec.get(key).map_or(default.to_owned(), py_str);
            let word = |key| {
                let value = spec.get(key).filter(|v| truthy(v));
                value.map(py_str).unwrap_or_default().trim().to_owned()
            };
            let mut entry = json!({
                "name": name,
                "model_name": word("model_name"),
                "section": text("section", ""),
                "sig": text("sig", ""),
                "description": text("desc", ""),
                "tier": text("tier", "common"),
                "permission": text("permission", "read"),
                "hidden": spec.get("hidden").is_some_and(truthy),
            });
            let group = word("conflict_group");
            if !group.is_empty() {
                entry["conflict_group"] = json!(group);
            }
            if let Some(limit) = py_int(spec.get("parallel_limit")).filter(|l| *l >= 1) {
                entry["parallel_limit"] = json!(limit);
            }
            (name.clone(), entry)
        })
        .collect();
    Ok(catalog)
}

fn ai_manifest(root: &Path) -> Result<Check, String> {
    if !present(root, &root.join("usr/lib/mios/agent-pipe/mios_manifest.py"))? {
        return Ok(Check::pass(
            "skipped: this tree has no verb-catalog projection",
        ));
    }
    // mios_manifest.py only re-exports this module, which the generator and the server project with.
    let projection = "usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py";
    if !root.join(projection).is_file() {
        return Err(format!(
            "mios_manifest is present but {projection} is not, so the verb catalogue was never projected"
        ));
    }
    let data = ssot(root).map_err(|e| format!("verb-catalog projection failed: {e}"))?;
    let generated = verb_catalog(&data)?;
    let golden = root.join("usr/share/mios/ai/v1/tools.generated.json");
    let unreadable =
        |e: String| format!("committed manifest unreadable ({}): {e}", golden.display());
    let bytes = std::fs::read(&golden).map_err(|e| unreadable(os_error(&e, &golden)))?;
    let committed: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|e| unreadable(e.to_string()))?;
    let summary = "the committed verb catalog matches mios.toml [verbs.*]";
    if !committed.is_object() {
        let finding = "committed manifest missing or unparseable".to_owned();
        return Ok(Check::of(vec![finding], summary));
    }
    if !committed["data"].is_array() && !committed["data"].is_null() {
        return Err(unreadable("data is not a list".into()));
    }
    let entries = committed["data"].as_array().into_iter().flatten();
    let committed_verbs: BTreeMap<String, &serde_json::Value> = entries
        .filter_map(|entry| match entry.get("name")? {
            serde_json::Value::String(name) => Some((name.clone(), entry)),
            serde_json::Value::Null => None,
            other => Some((other.to_string(), entry)),
        })
        .filter(|(name, _)| !name.is_empty())
        .collect();
    let mut findings = Vec::new();
    for name in generated
        .keys()
        .filter(|n| !committed_verbs.contains_key(*n))
    {
        findings.push(format!(
            "+ verb '{name}' in SSOT but not in committed manifest"
        ));
    }
    for name in committed_verbs
        .keys()
        .filter(|n| !generated.contains_key(*n))
    {
        findings.push(format!(
            "- verb '{name}' in committed manifest but not in SSOT"
        ));
    }
    for (name, entry) in &generated {
        if committed_verbs.get(name).is_some_and(|c| *c != entry) {
            findings.push(format!("~ verb '{name}' changed (regenerate the manifest)"));
        }
    }
    if committed["registry_kind"] != "verb-catalog" {
        findings.push("committed manifest registry_kind != 'verb-catalog'".into());
    }
    findings.truncate(30);
    Ok(Check::of(findings, summary))
}

const FILE_KINDS: [&str; 3] = ["shims", "units", "python_entries"];
const PROBE_KINDS: [&str; 7] = [
    "shims",
    "units",
    "python_entries",
    "paths",
    "commands",
    "rpm_sections",
    "manpages",
];
const OVERLAYS: [&str; 3] = ["sections", "phases", "profiles"];

struct Smoke<'a> {
    root: &'a Path,
    packages: BTreeMap<&'a str, &'a Value>,
    manpages: BTreeSet<String>,
    findings: Vec<String>,
    missing: Vec<String>,
}

impl Smoke<'_> {
    /// Validates the probes of one table, named `[testing.smoke_components{at}]`, and counts them.
    fn probes<'t>(
        &mut self,
        probes: impl Iterator<Item = (&'t String, &'t Value)>,
        at: &str,
    ) -> Result<usize, String> {
        let mut count = 0;
        for (kind, value) in probes {
            let at = format!("[testing.smoke_components{at}].{kind}");
            if !PROBE_KINDS.contains(&kind.as_str()) {
                let kinds = PROBE_KINDS.join(", ");
                self.findings
                    .push(format!("{at} is not a probe kind (one of {kinds})"));
                continue;
            }
            let items: Option<Vec<&str>> = value
                .as_array()
                .and_then(|a| a.iter().map(Value::as_str).collect());
            let Some(items) = items else {
                self.findings.push(format!("{at} is not a list of strings"));
                continue;
            };
            for item in items {
                if FILE_KINDS.contains(&kind.as_str())
                    && !tool_present(self.root, &self.root.join(item))
                {
                    self.missing.push(item.to_owned());
                } else if kind == "manpages" && !self.manpages.contains(item) {
                    self.missing
                        .push(format!("{item} (not a declared or core manpage)"));
                }
                if kind != "rpm_sections" {
                    count += 1;
                } else if let Some(section) = self.packages.get(item) {
                    count += list(section, "pkgs")
                        .map_err(|e| format!("{e} in [packages.{item}]"))?
                        .len();
                } else {
                    let item = repr_str(item);
                    self.findings
                        .push(format!("{at} names {item}, no [packages] section"));
                }
            }
        }
        Ok(count)
    }
}

fn smoke_manifest(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err(
            "check_smoke_manifest: a required SSOT file is missing, so nothing was compared".into(),
        );
    }
    let data = ssot(root)?;
    let summary = "every smoke component exists and every overlay names a real owner";
    let components = table(&data, "testing.smoke_components")?.filter(|t| !t.is_empty());
    let Some(components) = components else {
        let finding = "Missing [testing.smoke_components] table in mios.toml".to_owned();
        return Ok(Check::of(vec![finding], summary));
    };
    let tables = |dotted| -> Result<BTreeMap<&str, &Value>, String> {
        let entries = table(&data, dotted)?.into_iter().flatten();
        Ok(entries
            .filter(|(_, v)| v.is_table())
            .map(|(k, v)| (k.as_str(), v))
            .collect())
    };
    let phases = list(&data, "build.phases.list")?;
    if !phases.iter().all(Value::is_table) {
        return Err(format!(
            "{SSOT}: build.phases.list holds an entry that is not a table"
        ));
    }
    let phases = phases.iter().filter_map(|p| p.get("name")?.as_str());
    let phases: Vec<&str> = phases.collect();
    let profiles = tables("profiles")?;
    let verbs = table(&data, "verbs")?.into_iter().flatten();
    let mut manpages: BTreeSet<String> = verbs
        .map(|(verb, _)| format!("usr/share/man/man1/mios-{verb}.1"))
        .collect();
    manpages.extend(
        ["man1/mios.1", "man5/mios.toml.5", "man7/mios.7"].map(|p| format!("usr/share/man/{p}")),
    );
    if entry(&data, "variants.entries")?.is_some_and(truthy) {
        manpages.insert("usr/share/man/man7/mios-variants.7".into());
    }
    let mut smoke = Smoke {
        root,
        packages: tables("packages")?,
        manpages,
        findings: Vec::new(),
        missing: Vec::new(),
    };

    let floor = components
        .iter()
        .filter(|(k, _)| !OVERLAYS.contains(&k.as_str()));
    let floor = smoke.probes(floor, "")?;
    for group in OVERLAYS {
        let overlays = match components.get(group) {
            None => continue,
            Some(Value::Table(t)) => t,
            Some(_) => {
                let finding = format!("[testing.smoke_components].{group} is not a table");
                smoke.findings.push(finding);
                continue;
            }
        };
        for (name, overlay) in overlays {
            let (what, known) = match group {
                "sections" => (
                    "[packages] section",
                    smoke.packages.contains_key(name.as_str()),
                ),
                "phases" => (
                    "registered phase in [build.phases].list",
                    phases.contains(&name.as_str()),
                ),
                _ => (
                    "declared profile in [profiles]",
                    profiles.contains_key(name.as_str()),
                ),
            };
            let at = format!("[testing.smoke_components.{group}.{name}]");
            if !known {
                let name = repr_str(name);
                smoke.findings.push(format!("{at} names {name}, no {what}"));
            }
            match overlay.as_table() {
                Some(overlay) => {
                    smoke.probes(overlay.iter(), &format!(".{group}.{name}"))?;
                }
                None => smoke.findings.push(format!("{at} is not a table")),
            }
        }
    }

    let Smoke {
        mut findings,
        missing,
        ..
    } = smoke;
    let minimum = at(&data, "testing.min_smoke_components");
    // A boolean is an int to Python.
    match minimum.and_then(|m| m.as_integer().or(m.as_bool().map(i64::from))) {
        None => findings
            .push("[testing].min_smoke_components is absent; the floor has no minimum".into()),
        Some(minimum) if (floor as i64) < minimum => findings.push(format!(
            "the floor asserts {floor} component(s), below [testing].min_smoke_components {minimum} (grow-only)"
        )),
        Some(_) => {}
    }
    if !missing.is_empty() {
        let missing = repr_list(&missing);
        findings.push(format!(
            "Paths listed in [testing.smoke_components] missing from repo: {missing}"
        ));
    }
    Ok(Check::of(findings, summary))
}

#[cfg(test)]
mod tests {
    use super::super::data_safety::planted::{verify, Do::*, Row};
    use super::*;

    const MANIFEST: &str = "usr/lib/mios/agent-pipe/mios_manifest.py";
    const PROJECTION: &str = "usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py";
    const GOLDEN: &str = "usr/share/mios/ai/v1/tools.generated.json";
    const TREE: [(&str, &str); 11] = [
        (
            SSOT,
            "[verbs._defaults]\ncmd = '/usr/libexec/mios/skipped'\n\
             [verbs.ok]\ncmd = '/usr/libexec/mios/real --flag'\n\
             [verbs.elsewhere]\ncmd = '/usr/bin/other'\n\
             [verbs.native]\ncmd = '/usr/libexec/mios/tool'\n\
             [verbs.group.nested]\nexec = '/usr/libexec/mios/nested x'\n\
             [verbs.a]\nsection = 'S'\ndesc = 'd'\nmodel_name = ' m '\nparallel_limit = 2\nconflict_group = 'g'\n\
             [verbs.b]\nsection = 'S'\nhidden = true\n\
             [build.native]\nworkspaces = ['ws', 'absent']\n\
             [build.native.categories.c]\ninstall_dir = '/usr/bin'\ncompat_dirs = ['/usr/libexec/mios/']\nbinaries = ['tool']\n\
             [[build.phases.list]]\nname = 'p'\n\
             [agents._defaults]\nkind = 'local-http'\nenabled = true\n\
             [agents.a]\nrole = 'r'\njob = ''\nlane = 'gpu'\nhealth_gate = false\ndefault = true\nendpoint = 'http://localhost:${MIOS_PORT_A}/v1'\n\
             [agents.b]\nrole = 'r'\njob = ''\nlane = 'gpu'\nhealth_gate = true\nkind = 'CLI'\ntimeout_s = 5\nmodel = 'm'\n\
             [testing]\nmin_smoke_components = 5\n\
             [testing.smoke_components]\nshims = ['usr/bin/x']\nrpm_sections = ['base']\nmanpages = ['usr/share/man/man1/mios-ok.1']\ncommands = ['anything']\n\
             [testing.smoke_components.sections.base]\npaths = ['/x']\n\
             [testing.smoke_components.phases.p]\n\
             [testing.smoke_components.profiles.q]\n\
             [packages.base]\npkgs = ['a', 'b']\n\
             [profiles.q]\n",
        ),
        ("ws/Cargo.toml", "[workspace]\nmembers = ['a', 'absent']"),
        (
            "ws/a/Cargo.toml",
            "[package]\nname = 'crate'\n[[bin]]\nname = 'tool'",
        ),
        ("usr/libexec/mios/nested", "#!/bin/sh\nls\n"),
        ("usr/libexec/mios/real", "#!/bin/sh\r\nexit 0\r\nexec true"),
        ("usr/libexec/mios/.hidden/stub.sh", "# nothing\n"),
        ("usr/libexec/mios/data.json", ""),
        ("usr/bin/x", ""),
        (MANIFEST, ""),
        (PROJECTION, ""),
        (
            GOLDEN,
            r#"{"registry_kind": "verb-catalog", "data": [
{"name": "a", "model_name": "m", "section": "S", "sig": "", "description": "d", "tier": "common", "permission": "read", "hidden": false, "conflict_group": "g", "parallel_limit": 2},
{"name": "b", "model_name": "", "section": "S", "sig": "", "description": "", "tier": "common", "permission": "read", "hidden": true}
]}"#,
        ),
    ];

    #[test]
    fn each_planted_fault_is_named_exactly() {
        const STUBS: &str = "verb-stub-backends";
        const AGENTS: &str = "agent-schema";
        const CATALOG: &str = "ai-manifest";
        const SMOKE: &str = "smoke-manifest";
        const STUBS_OK: &[&str] =
            &["clean: every backend script has a body and every verb a backend"];
        const AGENTS_OK: &[&str] = &["clean: every [agents.*] entry satisfies the agent schema"];
        const CATALOG_OK: &[&str] =
            &["clean: the committed verb catalog matches mios.toml [verbs.*]"];
        const SMOKE_OK: &[&str] =
            &["clean: every smoke component exists and every overlay names a real owner"];
        const NO_NATIVE: &[&str] = &["Verb native backend script missing: usr/libexec/mios/tool (neither tracked nor a buildable [build.native] catalog binary installed there)"];
        const NOT_TOML: &[&str] =
            &["cannot run: <root>/usr/share/mios/mios.toml: TOML parse error*"];
        const NO_VERBS: &[&str] = &["cannot run: usr/share/mios/mios.toml: [verbs] is not a table"];

        const ROWS: &[Row] = &[
            ("scripts with a body, and backends", STUBS, &[], STUBS_OK),
            (
                "scripts that do nothing",
                STUBS,
                &[
                    Write("installation/deep/stub.sh", "#!/bin/sh\nset -\n: ;\n exit 0\n"),
                    Write("installation/none.ps1", ""),
                    Write("usr/libexec/mios/comment", "#!/usr/bin/env bash\n# AI-hint: probe\n\n"),
                ],
                &[
                    "usr/libexec/mios/comment: Script body is a stub (produces no side effects)",
                    "installation/deep/stub.sh: Script body is a stub (produces no side effects)",
                    "installation/none.ps1: Script body is a stub (produces no side effects)",
                ],
            ),
            (
                "a nested verb's script gone",
                STUBS,
                &[Without("usr/libexec/mios/nested")],
                &["Verb group.nested backend script missing: usr/libexec/mios/nested (neither tracked nor a buildable [build.native] catalog binary installed there)"],
            ),
            (
                "a native binary no crate builds",
                STUBS,
                &[Swap("ws/a/Cargo.toml", "\n[[bin]]\nname = 'tool'", "")],
                NO_NATIVE,
            ),
            (
                "a native binary installed elsewhere",
                STUBS,
                &[Swap(SSOT, "['/usr/libexec/mios/']", "['/opt']")],
                NO_NATIVE,
            ),
            (
                "a native binary not in the catalog",
                STUBS,
                &[Swap(SSOT, "['tool']", "['other']")],
                NO_NATIVE,
            ),
            (
                "a native binary named after its crate, in the install folder",
                STUBS,
                &[
                    Swap(SSOT, "mios/tool'", "mios/crate'"),
                    Swap(SSOT, "['tool']", "['crate']"),
                    Swap(SSOT, "compat_dirs = ['/usr/libexec/mios/']\n", ""),
                    Swap(SSOT, "install_dir = '/usr/bin'", "install_dir = '/usr/libexec/mios'"),
                ],
                STUBS_OK,
            ),
            (
                "a command that is not text",
                STUBS,
                &[Swap(SSOT, "'/usr/libexec/mios/real --flag'", "5")],
                &["cannot run: usr/share/mios/mios.toml: the command of verb ok is not a string"],
            ),
            (
                "a script folder that cannot be listed",
                STUBS,
                &[Write("installation", "")],
                &["cannot run: <root>/installation: Not a directory*"],
            ),
            (
                "no script",
                STUBS,
                &[Without("usr/libexec/mios")],
                &["cannot run: no backend script under usr/libexec/mios or installation"],
            ),
            ("no SSOT", STUBS, &[Without(SSOT)], &["cannot run: SSOT mios.toml missing"]),
            ("an SSOT that is not TOML", STUBS, &[Write(SSOT, "[verbs\n")], NOT_TOML),
            ("verbs that are no table", STUBS, &[Write(SSOT, "verbs = 1")], NO_VERBS),
            (
                "a native catalog that is no table",
                STUBS,
                &[Write(SSOT, "verbs = {}\nbuild = {native = 5}")],
                &["cannot run: usr/share/mios/mios.toml: a parent of build.native.workspaces is not a table"],
            ),
            (
                "workspaces that are no list",
                STUBS,
                &[Write(SSOT, "verbs = {}\nbuild = {native = {workspaces = 5}}")],
                &["cannot run: usr/share/mios/mios.toml: build.native.workspaces is not a list"],
            ),
            ("agents as declared", AGENTS, &[], AGENTS_OK),
            (
                "an empty agent",
                AGENTS,
                &[Append(SSOT, "[agents.c]\n")],
                &["[agents.c] agent table is empty"],
            ),
            (
                "a command-line agent without role, address, gate and time limit",
                AGENTS,
                &[Append(SSOT, "[agents.c]\nkind = 'cli'\nlane = 'x'\njob = 'j'\nhealth_gate = 0\n")],
                &[
                    "[agents.c] missing required field 'role' in block",
                    "[agents.c] must declare 'model' or 'endpoint' in block",
                    "[agents.c] kind=cli must set health_gate=true OR enabled=false",
                    "[agents.c] kind=cli must set timeout_s>0 (fail-fast budget)",
                ],
            ),
            (
                "an agent that lost its gate",
                AGENTS,
                &[Swap(SSOT, "health_gate = true\n", "")],
                &[
                    "[agents.b] missing required field 'health_gate' in block",
                    "[agents.b] kind=cli must set health_gate=true OR enabled=false",
                ],
            ),
            (
                "an ungated agent that is off",
                AGENTS,
                &[Swap(SSOT, "health_gate = true", "health_gate = false\nenabled = false")],
                AGENTS_OK,
            ),
            (
                "a node without its API and lane",
                AGENTS,
                &[Append(SSOT, "[agents.n]\nrole = 'r'\njob = ''\nlane = ' '\nhealth_gate = true\nkind = 'node'\nmodel = 'm'\n")],
                &["[agents.n] kind=node must set api + lane"],
            ),
            (
                "ungated agents on other machines",
                AGENTS,
                &[Append(
                    SSOT,
                    "[agents.e]\nrole = 'r'\njob = ''\nlane = 'x'\nhealth_gate = false\nkind = 'edge'\nmodel = 'm'\n\
                     [agents.m]\nrole = 'r'\njob = ''\nlane = 'x'\nhealth_gate = false\nkind = 'mobile'\nmodel = 'm'\n\
                     [agents.r]\nrole = 'r'\njob = ''\nlane = 'x'\nhealth_gate = false\nkind = 'remote-http'\nmodel = 'm'\n",
                )],
                &[
                    "[agents.e] kind=edge must set health_gate=true",
                    "[agents.m] kind=mobile must set health_gate=true",
                    "[agents.r] kind=remote-http must set health_gate=true",
                ],
            ),
            (
                "an ungated local agent, with a port of its own",
                AGENTS,
                &[Append(SSOT, "[agents.l]\nrole = 'r'\njob = ''\nlane = 'x'\nhealth_gate = false\nendpoint = 'http://127.0.0.1:80'\n")],
                &[
                    "(advisory)    [agents.l].endpoint bare :PORT literal (use ${MIOS_PORT_*}): http://127.0.0.1:80",
                    "[agents.l] LOCAL + non-default + enabled but no health_gate=true (or enabled=false): a dead endpoint is treated as live -> DAG sink -> merged_chars=0",
                ],
            ),
            (
                "an unknown key",
                AGENTS,
                &[Swap(SSOT, "timeout_s = 5", "timeout_s = 5\ncolour = 'x'")],
                &[
                    "(advisory)    [agents.b] unknown key 'colour' (not in the canonical agent schema)",
                    AGENTS_OK[0],
                ],
            ),
            (
                "two default agents",
                AGENTS,
                &[Swap(SSOT, "timeout_s = 5", "timeout_s = 5\ndefault = true")],
                &["2 [agents.*] set default=true; at most one is allowed"],
            ),
            (
                "a time limit that is no number",
                AGENTS,
                &[Swap(SSOT, "timeout_s = 5", "timeout_s = 'soon'")],
                &["cannot run: usr/share/mios/mios.toml: [agents.b].timeout_s is not a number"],
            ),
            (
                "agents that are no table",
                AGENTS,
                &[Write(SSOT, "agents = 1")],
                &["cannot run: usr/share/mios/mios.toml: [agents] is not a table"],
            ),
            (
                "a tree that never had the SSOT",
                AGENTS,
                &[Without(SSOT)],
                &["clean: skipped: this tree has no mios.toml"],
            ),
            (
                "the SSOT deleted",
                AGENTS,
                &[Gone(SSOT)],
                &["cannot run: usr/share/mios/mios.toml is tracked but missing*"],
            ),
            ("the committed catalog", CATALOG, &[], CATALOG_OK),
            (
                "a verb the catalog lacks",
                CATALOG,
                &[Append(SSOT, "[verbs.new]\nsection = 'S'\n")],
                &["+ verb 'new' in SSOT but not in committed manifest"],
            ),
            (
                "a verb the SSOT lacks",
                CATALOG,
                &[Swap(GOLDEN, "\n]}", ",\n{\"name\": \"ghost\"}]}")],
                &["- verb 'ghost' in committed manifest but not in SSOT"],
            ),
            (
                "a catalog edited by hand",
                CATALOG,
                &[Swap(GOLDEN, "\"description\": \"d\"", "\"description\": \"d (hand edit)\"")],
                &["~ verb 'a' changed (regenerate the manifest)"],
            ),
            (
                "a permission changed in the SSOT",
                CATALOG,
                &[Swap(SSOT, "hidden = true", "hidden = true\npermission = 'interactive'")],
                &["~ verb 'b' changed (regenerate the manifest)"],
            ),
            (
                "everything stale at once",
                CATALOG,
                &[
                    Swap(GOLDEN, "verb-catalog", "other"),
                    Swap(GOLDEN, "\"name\": \"a\"", "\"name\": \"ghost\""),
                    Swap(GOLDEN, "\"hidden\": true", "\"hidden\": true, \"parallel_limit\": 1"),
                ],
                &[
                    "+ verb 'a' in SSOT but not in committed manifest",
                    "- verb 'ghost' in committed manifest but not in SSOT",
                    "~ verb 'b' changed (regenerate the manifest)",
                    "committed manifest registry_kind != 'verb-catalog'",
                ],
            ),
            (
                "a catalog that is no object",
                CATALOG,
                &[Write(GOLDEN, "null")],
                &["committed manifest missing or unparseable"],
            ),
            (
                "a catalog whose verbs are no list",
                CATALOG,
                &[Write(GOLDEN, "{\"data\": 5}")],
                &["cannot run: committed manifest unreadable (<root>/usr/share/mios/ai/v1/tools.generated.json): data is not a list"],
            ),
            (
                "a catalog that is not JSON",
                CATALOG,
                &[Write(GOLDEN, "{")],
                &["cannot run: committed manifest unreadable (<root>/usr/share/mios/ai/v1/tools.generated.json): EOF*"],
            ),
            (
                "no catalog",
                CATALOG,
                &[Without(GOLDEN)],
                &["cannot run: committed manifest unreadable (<root>/usr/share/mios/ai/v1/tools.generated.json): [Errno 2] No such file or directory: '<root>/usr/share/mios/ai/v1/tools.generated.json'"],
            ),
            (
                "verbs that are no table, and an empty catalog",
                CATALOG,
                &[
                    Write(SSOT, "verbs = 1"),
                    Write(GOLDEN, "{\"registry_kind\": \"verb-catalog\", \"data\": []}"),
                ],
                NO_VERBS,
            ),
            (
                "an SSOT that is not TOML",
                CATALOG,
                &[Write(SSOT, "[verbs\n")],
                &["cannot run: verb-catalog projection failed: <root>/usr/share/mios/mios.toml: TOML parse error*"],
            ),
            (
                "a tree that never had the projection",
                CATALOG,
                &[Without(MANIFEST)],
                &["clean: skipped: this tree has no verb-catalog projection"],
            ),
            (
                "the projection deleted",
                CATALOG,
                &[Gone(MANIFEST)],
                &["cannot run: usr/lib/mios/agent-pipe/mios_manifest.py is tracked but missing*"],
            ),
            (
                "a projection that cannot be loaded",
                CATALOG,
                &[Without(PROJECTION)],
                &["cannot run: mios_manifest is present but usr/lib/mios/agent-pipe/mios_pipe/lifecycle/manifest.py is not, so the verb catalogue was never projected"],
            ),
            ("smoke components that exist", SMOKE, &[], SMOKE_OK),
            (
                "a tool that does not exist",
                SMOKE,
                &[Swap(SSOT, "['usr/bin/x']", "['usr/bin/x', 'usr/libexec/mios/bogus']")],
                &["Paths listed in [testing.smoke_components] missing from repo: ['usr/libexec/mios/bogus']"],
            ),
            (
                "manual pages, of the core and of no verb",
                SMOKE,
                &[Swap(
                    SSOT,
                    "man1/mios-ok.1'",
                    "man1/mios-w.1', 'usr/share/man/man1/mios.1', 'usr/share/man/man5/mios.toml.5', 'usr/share/man/man7/mios.7'",
                )],
                &["Paths listed in [testing.smoke_components] missing from repo: ['usr/share/man/man1/mios-w.1 (not a declared or core manpage)']"],
            ),
            (
                "the manual page of variants without variants",
                SMOKE,
                &[Swap(SSOT, "man1/mios-ok.1", "man7/mios-variants.7")],
                &["Paths listed in [testing.smoke_components] missing from repo: ['usr/share/man/man7/mios-variants.7 (not a declared or core manpage)']"],
            ),
            (
                "the manual page of variants with variants",
                SMOKE,
                &[
                    Swap(SSOT, "man1/mios-ok.1", "man7/mios-variants.7"),
                    Append(SSOT, "[variants]\nentries = ['v']\n"),
                ],
                SMOKE_OK,
            ),
            (
                "a package section that does not exist, and too few components",
                SMOKE,
                &[Swap(SSOT, "rpm_sections = ['base']", "rpm_sections = ['none']")],
                &[
                    "[testing.smoke_components].rpm_sections names 'none', no [packages] section",
                    "the floor asserts 3 component(s), below [testing].min_smoke_components 5 (grow-only)",
                ],
            ),
            (
                "an unknown kind of probe",
                SMOKE,
                &[Swap(SSOT, "min_smoke_components = 5", "min_smoke_components = 4"), Swap(SSOT, "commands", "comands")],
                &["[testing.smoke_components].comands is not a probe kind (one of shims, units, python_entries, paths, commands, rpm_sections, manpages)"],
            ),
            (
                "a probe that is no list",
                SMOKE,
                &[Swap(SSOT, "paths = ['/x']", "paths = 'x'\ncommands = [5]")],
                &[
                    "[testing.smoke_components.sections.base].paths is not a list of strings",
                    "[testing.smoke_components.sections.base].commands is not a list of strings",
                ],
            ),
            (
                "overlays of nothing",
                SMOKE,
                &[Append(
                    SSOT,
                    "[testing.smoke_components.sections.zz]\ncommands = ['x']\n\
                     [testing.smoke_components.phases.zz]\n[testing.smoke_components.profiles.zz]\n",
                )],
                &[
                    "[testing.smoke_components.sections.zz] names 'zz', no [packages] section",
                    "[testing.smoke_components.phases.zz] names 'zz', no registered phase in [build.phases].list",
                    "[testing.smoke_components.profiles.zz] names 'zz', no declared profile in [profiles]",
                ],
            ),
            (
                "overlays that are no table",
                SMOKE,
                &[
                    Swap(SSOT, "[testing.smoke_components.phases.p]\n", ""),
                    Swap(SSOT, "[testing.smoke_components.profiles.q]\n", ""),
                    Swap(SSOT, "commands = ['anything']", "commands = ['anything']\nphases = 5\nprofiles = {q = 5}"),
                ],
                &[
                    "[testing.smoke_components].phases is not a table",
                    "[testing.smoke_components.profiles.q] is not a table",
                ],
            ),
            (
                "no minimum",
                SMOKE,
                &[Swap(SSOT, "min_smoke_components = 5\n", "")],
                &["[testing].min_smoke_components is absent; the floor has no minimum"],
            ),
            (
                "no smoke components",
                SMOKE,
                &[Write(SSOT, "[testing]\n")],
                &["Missing [testing.smoke_components] table in mios.toml"],
            ),
            (
                "smoke components that are no table",
                SMOKE,
                &[Write(SSOT, "[testing]\nsmoke_components = 1")],
                &["cannot run: usr/share/mios/mios.toml: [testing.smoke_components] is not a table"],
            ),
            (
                "packages that are no list",
                SMOKE,
                &[Swap(SSOT, "pkgs = ['a', 'b']", "pkgs = 5")],
                &["cannot run: usr/share/mios/mios.toml: pkgs is not a list in [packages.base]"],
            ),
            (
                "phases that are no list",
                SMOKE,
                &[Swap(SSOT, "[[build.phases.list]]\nname = 'p'", "[build.phases]\nlist = 5")],
                &["cannot run: usr/share/mios/mios.toml: build.phases.list is not a list"],
            ),
            (
                "a phase that is no table",
                SMOKE,
                &[Swap(SSOT, "[[build.phases.list]]\nname = 'p'", "[build.phases]\nlist = ['p']")],
                &["cannot run: usr/share/mios/mios.toml: build.phases.list holds an entry that is not a table"],
            ),
            (
                "no SSOT",
                SMOKE,
                &[Without(SSOT)],
                &["cannot run: check_smoke_manifest: a required SSOT file is missing, so nothing was compared"],
            ),
        ];
        verify(CHECKS, &TREE, ROWS);
    }
}
