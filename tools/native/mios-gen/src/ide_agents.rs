// AI-hint: The IDE agent payload. [ide.agents] selects [agent_cli].tools rows; this plans and runs the newest-release
// install of each into the writable Day-N prefix, lists the [ide.extensions] code-server installs from its Open VSX
// gallery, and renders the environment the IDE hands its integrated terminal. `start` is the one hook an IDE entrypoint
// calls; `update` is `mios agents --update`, which asks the operator first; `check` is the generation.sync validation.
// AI-related: usr/share/mios/mios.toml [agent_cli] [ide.agents] [ide.extensions], usr/libexec/mios/mios-ide-agents,
// usr/libexec/mios/mios-mcp-server, usr/lib/tmpfiles.d/50-mios.conf, usr/share/doc/mios/guides/ide-agents.md,
// tests/test-ide-agents.py
// AI-functions: load, config, plan, plan_json, extensions, environment, check, install, install_extensions, start, update, cli
//! IDE agent CLIs, extensions and terminal environment.

use serde_json::{json, Value as Json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use toml::Value;

type Table = toml::value::Table;

/// Placeholder a plan step carries for the scratch directory its run creates.
const TMP: &str = "{tmp}";
const PACKAGE: &str = r"^(@[A-Za-z0-9][A-Za-z0-9._-]*/)?[A-Za-z0-9][A-Za-z0-9._-]*$";
const EXTENSION: &str = r"^[A-Za-z0-9][A-Za-z0-9-]*\.[A-Za-z0-9][A-Za-z0-9._-]*$";
const ENV_NAME: &str = r"^[A-Z_][A-Z0-9_]*$";
const CHANNEL: &str = r"^[A-Za-z0-9][A-Za-z0-9._-]*$";
const FLAG: &str = r"^--[a-z][a-z0-9-]*$";
/// The local-AI projector reads its model override under this name (as mios-mcp-server sets it).
const GATEWAY_MODEL: &str = "MIOS_AI_GATEWAY_MODEL";

/// The resolved SSOT: the merged document and its exported, reference-expanded MIOS_* values.
pub struct Ssot {
    pub doc: Value,
    pub exports: BTreeMap<String, String>,
}

/// How a selected row reaches the prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Method {
    /// A package npm installs under <prefix>/npm.
    Npm(String),
    /// A package uv installs as a tool under <prefix>/tools, linked into <prefix>/bin.
    UvTool(String),
    /// A vendor install script run with --dir <prefix>/native.
    Script(String),
    /// The image payload already on PATH.
    Image,
}

impl Method {
    pub fn label(&self) -> &'static str {
        match self {
            Method::Npm(_) => "npm",
            Method::UvTool(_) => "uv-tool",
            Method::Script(_) => "script",
            Method::Image => "image",
        }
    }

    fn source(&self) -> Option<&str> {
        match self {
            Method::Npm(s) | Method::UvTool(s) | Method::Script(s) => Some(s),
            Method::Image => None,
        }
    }
}

/// One selected [agent_cli].tools row.
#[derive(Debug, Clone)]
pub struct Row {
    pub name: String,
    pub kind: String,
    /// The executable the row runs: the first word of its launch_template.
    pub command: String,
    pub method: Method,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct Extension {
    pub id: String,
    /// The catalog row it fronts; None for a tool of the IDE itself ([ide.extensions].tools), which every IDE gets.
    pub agent: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TerminalOnly {
    pub agent: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct Extensions {
    pub enabled: bool,
    pub cli: String,
    pub refresh_on_start: bool,
    pub install: Vec<Extension>,
    pub terminal_only: Vec<TerminalOnly>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub enabled: bool,
    pub prefix: PathBuf,
    pub channel: String,
    pub first_start: bool,
    pub export: Vec<String>,
    /// Every catalog row name, in catalog order.
    pub catalog: Vec<String>,
    /// The selected rows, in catalog order.
    pub rows: Vec<Row>,
    pub state: BTreeMap<String, Vec<String>>,
    /// Row -> (mios-ai-config projection flag, home-relative client file).
    pub local: BTreeMap<String, (String, PathBuf)>,
    pub python: Option<String>,
    pub uv_package: Option<String>,
    pub extensions: Extensions,
}

/// One install step: its commands run in order and stop at the first failure.
#[derive(Debug, Clone)]
pub struct Step {
    pub method: &'static str,
    pub rows: Vec<String>,
    pub argv: Vec<Vec<String>>,
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub ran: Vec<String>,
    pub failed: Vec<String>,
}

/// Everything the `ide-agents` verb takes.
#[derive(Debug, Clone, Default)]
pub struct Args {
    pub action: String,
    pub root: PathBuf,
    pub runtime: bool,
    pub update: bool,
    pub install: bool,
    pub yes: bool,
    pub dry_run: bool,
    pub json: bool,
    pub home: Option<PathBuf>,
    pub ai_config: PathBuf,
    /// Arguments every IDE CLI call carries (the IDE's own data and extension directories).
    pub ide_args: Vec<String>,
    pub command: Vec<String>,
}

fn matches(pattern: &str, s: &str) -> bool {
    regex::Regex::new(pattern).is_ok_and(|r| r.is_match(s))
}

fn is_row_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_command(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Agents never handle credentials: no SSOT value the IDE exports may name one.
fn credential_like(name: &str) -> bool {
    ["KEY", "TOKEN", "SECRET", "PASSW", "CREDENTIAL"]
        .iter()
        .any(|w| name.contains(w))
}

fn sub<'a>(doc: &'a Value, path: &[&str]) -> Option<&'a Table> {
    let mut v = doc;
    for key in path {
        v = v.get(*key)?;
    }
    v.as_table()
}

fn text(t: &Table, key: &str, at: &str) -> Result<String, String> {
    t.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{at}.{key} must be a string"))
}

fn flag(t: &Table, key: &str, at: &str) -> Result<bool, String> {
    t.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{at}.{key} must be a boolean"))
}

fn texts(t: &Table, key: &str, at: &str) -> Result<Vec<String>, String> {
    let bad = || format!("{at}.{key} must be an array of strings");
    t.get(key)
        .and_then(Value::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or_else(bad))
        .collect()
}

fn tables<'a>(t: &'a Table, key: &str, at: &str) -> Result<Vec<&'a Table>, String> {
    let bad = || format!("{at}.{key} must be an array of tables");
    t.get(key)
        .and_then(Value::as_array)
        .ok_or_else(bad)?
        .iter()
        .map(|v| v.as_table().ok_or_else(bad))
        .collect()
}

/// A home-relative path ("dir/" names a directory) without '.', '..' or a root.
fn home_relative(raw: &str, at: &str) -> Result<(), String> {
    let trimmed = raw.strip_suffix('/').unwrap_or(raw);
    if trimmed.is_empty()
        || !Path::new(trimmed)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "{at}: {raw:?} must be relative to the home directory without '.' or '..'"
        ));
    }
    Ok(())
}

/// Loads the layered SSOT for `runtime` (vendor < host < user, as the IDE resolves it), else the vendor tier.
pub fn load(root: &Path, runtime: bool) -> Result<Ssot, String> {
    let doc = if runtime {
        mios_resolver::resolve_merged(Some(root), false)
    } else {
        mios_resolver::resolve_vendor_projection(root)
    }
    .map_err(|e| e.to_string())?;
    let mut exports =
        mios_resolver::emit::build_exports_map(&doc, mios_resolver::stack_offset_of(&doc));
    mios_resolver::emit::resolve_cross_references(&mut exports);
    Ok(Ssot { doc, exports })
}

/// The `[agent_cli]` value a recipe names by key, so no value is restated under a second name.
fn referenced(cli: &Table, recipe: &Table, key: &str, at: &str) -> Result<String, String> {
    let name = text(recipe, key, at)?;
    cli.get(&name)
        .and_then(Value::as_str)
        .filter(|v| !v.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!("{at}.{key} names [agent_cli].{name}, which is not a non-empty string")
        })
}

fn row(name: &str, t: &Table, recipe: Option<&Value>, cli: &Table) -> Result<Row, String> {
    let at = format!("[agent_cli].tools row {name}");
    let kind = text(t, "kind", &at)?;
    let command = text(t, "launch_template", &at)?
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    if !is_command(&command) {
        return Err(format!(
            "{at}: launch_template must start with its executable name"
        ));
    }
    let package = t.get("package").and_then(Value::as_str);
    let method = match recipe {
        Some(recipe) => {
            let at = format!("[ide.agents.recipes].{name}");
            let recipe = recipe
                .as_table()
                .ok_or_else(|| format!("{at} must be a table"))?;
            match text(recipe, "method", &at)?.as_str() {
                "npm" => Method::Npm(
                    package
                        .ok_or_else(|| format!("{at}: method npm needs the row's package"))?
                        .to_string(),
                ),
                "uv-tool" => Method::UvTool(referenced(cli, recipe, "package_key", &at)?),
                "script" => {
                    let url = referenced(cli, recipe, "url_key", &at)?;
                    if !url.starts_with("https://") || url.chars().any(char::is_whitespace) {
                        return Err(format!("{at}: the install script must be an https URL"));
                    }
                    Method::Script(url)
                }
                "image" => Method::Image,
                other => {
                    return Err(format!(
                        "{at}.method {other:?} is not npm, uv-tool, script or image"
                    ))
                }
            }
        }
        None => match (kind.as_str(), package) {
            ("npm", Some(p)) | ("cloud", Some(p)) => Method::Npm(p.to_string()),
            ("cloud", None) => Method::Image,
            _ => {
                return Err(format!(
                    "{at}: kind {kind} has no package; declare [ide.agents.recipes].{name}"
                ))
            }
        },
    };
    if let Method::Npm(p) | Method::UvTool(p) = &method {
        // Never an option, a path or a version range: one plain package argument.
        if !matches(PACKAGE, p) {
            return Err(format!("{at}: package {p:?} is not a plain package name"));
        }
    }
    let mut env = BTreeMap::new();
    if let Some(v) = t.get("env") {
        let table = v
            .as_table()
            .ok_or_else(|| format!("{at}.env must be a table of strings"))?;
        for (k, v) in table {
            let v = v
                .as_str()
                .ok_or_else(|| format!("{at}.env.{k} must be a string"))?;
            if !matches(ENV_NAME, k) || credential_like(k) || v.chars().any(char::is_control) {
                return Err(format!(
                    "{at}.env.{k}: a row environment carries plain, non-credential settings only"
                ));
            }
            env.insert(k.clone(), v.to_string());
        }
    }
    Ok(Row {
        name: name.to_string(),
        kind,
        command,
        method,
        env,
    })
}

fn parse_extensions(doc: &Value, known: &dyn Fn(&str) -> bool) -> Result<Extensions, String> {
    let at = "[ide.extensions]";
    let t = sub(doc, &["ide", "extensions"]).ok_or("[ide.extensions] is missing")?;
    let cli = text(t, "cli", at)?;
    if !is_command(&cli) {
        return Err(format!("{at}.cli must be an executable name"));
    }
    let mut install = Vec::new();
    let mut ids = BTreeSet::new();
    for e in tables(t, "install", at)? {
        let id = text(e, "id", &format!("{at}.install"))?;
        let agent = text(e, "agent", &format!("{at}.install"))?;
        if !matches(EXTENSION, &id) || !ids.insert(id.to_ascii_lowercase()) {
            return Err(format!(
                "{at}.install: {id:?} is not a unique publisher.name extension id"
            ));
        }
        if !known(&agent) {
            return Err(format!(
                "{at}.install {id}: agent {agent:?} is not an [agent_cli].tools row"
            ));
        }
        install.push(Extension {
            id,
            agent: Some(agent),
        });
    }
    let tools = match t.get("tools") {
        Some(_) => tables(t, "tools", at)?,
        None => Vec::new(),
    };
    for e in tools {
        let id = text(e, "id", &format!("{at}.tools"))?;
        let purpose = text(e, "purpose", &format!("{at}.tools"))?;
        if !matches(EXTENSION, &id) || !ids.insert(id.to_ascii_lowercase()) {
            return Err(format!(
                "{at}.tools: {id:?} is not a unique publisher.name extension id"
            ));
        }
        if purpose.trim().is_empty() {
            return Err(format!("{at}.tools {id}: the purpose is empty"));
        }
        install.push(Extension { id, agent: None });
    }
    let mut terminal_only = Vec::new();
    for e in tables(t, "terminal_only", at)? {
        let agent = text(e, "agent", &format!("{at}.terminal_only"))?;
        let reason = text(e, "reason", &format!("{at}.terminal_only"))?;
        if !known(&agent) {
            return Err(format!(
                "{at}.terminal_only: agent {agent:?} is not an [agent_cli].tools row"
            ));
        }
        terminal_only.push(TerminalOnly { agent, reason });
    }
    Ok(Extensions {
        enabled: flag(t, "enabled", at)?,
        cli,
        refresh_on_start: flag(t, "refresh_on_start", at)?,
        install,
        terminal_only,
    })
}

/// Validates [ide.agents] and [ide.extensions] against the catalog and resolves the selected rows.
pub fn config(ssot: &Ssot) -> Result<Config, String> {
    let doc = &ssot.doc;
    let cli = sub(doc, &["agent_cli"]).ok_or("[agent_cli] is missing")?;
    let ide = sub(doc, &["ide", "agents"]).ok_or("[ide.agents] is missing")?;
    let at = "[ide.agents]";
    let catalog_on = cli.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let enabled = flag(ide, "enabled", at)? && catalog_on;

    // The prefix is read through its one canonical exported name, references expanded.
    let prefix_name = mios_resolver::names::canonical_name("ide.agents.prefix");
    let prefix = ssot.exports.get(&prefix_name).cloned().unwrap_or_default();
    if !prefix.starts_with('/') || prefix.contains('$') || prefix.chars().any(char::is_whitespace) {
        return Err(format!(
            "{at}.prefix must resolve to an absolute path ({prefix_name}={prefix:?})"
        ));
    }
    let channel = text(ide, "channel", at)?;
    if !matches(CHANNEL, &channel) {
        return Err(format!(
            "{at}.channel {channel:?} is not a plain npm dist-tag or version"
        ));
    }
    let export = texts(ide, "export", at)?;
    for name in &export {
        if !matches(ENV_NAME, name) || credential_like(name) {
            return Err(format!(
                "{at}.export names {name:?}, which is not a non-credential environment name"
            ));
        }
    }

    let mut catalog: Vec<(String, &Table)> = Vec::new();
    for v in cli
        .get("tools")
        .and_then(Value::as_array)
        .ok_or("[agent_cli].tools must be an array")?
    {
        let t = v
            .as_table()
            .ok_or("[agent_cli].tools rows must be tables")?;
        let name = text(t, "name", "[agent_cli].tools row")?;
        if !is_row_name(&name) || catalog.iter().any(|(n, _)| *n == name) {
            return Err(format!(
                "[agent_cli].tools has an invalid or duplicate name {name:?}"
            ));
        }
        catalog.push((name, t));
    }
    let names: Vec<String> = catalog.iter().map(|(n, _)| n.clone()).collect();
    let known = |name: &str| names.iter().any(|n| n == name);

    let tools = texts(ide, "tools", at)?;
    let exclude = texts(ide, "exclude", at)?;
    let all = tools.iter().any(|t| t == "*");
    if all && tools.len() > 1 {
        return Err(format!(
            "{at}.tools: \"*\" selects every row and stands alone"
        ));
    }
    for name in tools.iter().filter(|t| *t != "*").chain(exclude.iter()) {
        if !known(name) {
            return Err(format!(
                "{at} names {name:?}, which is not an [agent_cli].tools row"
            ));
        }
    }
    let empty = Table::new();
    let recipes = match ide.get("recipes") {
        None => &empty,
        Some(v) => v.as_table().ok_or("[ide.agents.recipes] must be a table")?,
    };
    for name in recipes.keys() {
        if !known(name) {
            return Err(format!(
                "[ide.agents.recipes].{name} is not an [agent_cli].tools row"
            ));
        }
    }
    let mut rows = Vec::new();
    for (name, t) in &catalog {
        if (all || tools.contains(name)) && !exclude.contains(name) {
            rows.push(row(name, t, recipes.get(name), cli)?);
        }
    }
    let mut env_seen: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    for r in &rows {
        for (k, v) in &r.env {
            if let Some((other, prior)) = env_seen.insert(k.as_str(), (r.name.as_str(), v.as_str()))
            {
                if prior != v.as_str() {
                    return Err(format!("rows {other} and {} set {k} differently", r.name));
                }
            }
        }
    }

    let mut state = BTreeMap::new();
    if let Some(v) = ide.get("state") {
        let t = v.as_table().ok_or("[ide.agents.state] must be a table")?;
        for name in t.keys() {
            let at = format!("[ide.agents.state].{name}");
            if !known(name) {
                return Err(format!("{at} is not an [agent_cli].tools row"));
            }
            let paths = texts(t, name, "[ide.agents.state]")?;
            for p in &paths {
                home_relative(p, &at)?;
            }
            state.insert(name.clone(), paths);
        }
    }

    let mut local = BTreeMap::new();
    if let Some(v) = ide.get("local") {
        let t = v.as_table().ok_or("[ide.agents].local must be a table")?;
        for (name, projection) in t {
            let at = format!("[ide.agents].local.{name}");
            if !known(name) {
                return Err(format!("{at} is not an [agent_cli].tools row"));
            }
            let projection = projection
                .as_str()
                .filter(|f| matches(FLAG, f))
                .ok_or_else(|| format!("{at} must name a mios-ai-config projection flag"))?;
            let client = sub(doc, &["agent_cli", "interaction", "clients", name.as_str()])
                .ok_or_else(|| format!("{at} needs [agent_cli.interaction.clients.{name}]"))?;
            let cat = format!("[agent_cli.interaction.clients.{name}]");
            let path = text(client, "path", &cat)?;
            home_relative(&path, &cat)?;
            if client.get("format").and_then(Value::as_str) != Some("json") {
                return Err(format!(
                    "{at}: the local projection writes a json client file"
                ));
            }
            local.insert(name.clone(), (projection.to_string(), PathBuf::from(path)));
        }
    }

    let python = cli
        .get("python")
        .and_then(Value::as_str)
        .map(str::to_string);
    let uv_package = cli
        .get("uv_package")
        .and_then(Value::as_str)
        .map(str::to_string);
    if rows.iter().any(|r| matches!(r.method, Method::UvTool(_)))
        && (python.as_deref().is_none_or(|p| !is_command(p))
            || uv_package.as_deref().is_none_or(|p| !matches(PACKAGE, p)))
    {
        return Err("a uv-tool row needs [agent_cli].python and [agent_cli].uv_package".into());
    }

    Ok(Config {
        enabled,
        prefix: PathBuf::from(prefix),
        channel,
        first_start: flag(ide, "install_on_first_start", at)?,
        export,
        extensions: parse_extensions(doc, &known)?,
        catalog: names.clone(),
        rows,
        state,
        local,
        python,
        uv_package,
    })
}

/// A path under the prefix. The prefix is a Linux path, so it joins with '/' on every build host.
fn under(prefix: &Path, relative: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}/{relative}",
        prefix.to_string_lossy().trim_end_matches('/')
    ))
}

/// The PATH directories the prefix contributes, highest precedence first.
pub fn path_dirs(prefix: &Path) -> Vec<PathBuf> {
    vec![
        under(prefix, "npm/bin"),
        under(prefix, "bin"),
        under(prefix, "native"),
    ]
}

/// Where a row's executable lands in the prefix; None for the image payload.
pub fn bin(cfg: &Config, row: &Row) -> Option<PathBuf> {
    let dir = match row.method {
        Method::Npm(_) => "npm/bin",
        Method::UvTool(_) => "bin",
        Method::Script(_) => "native",
        Method::Image => return None,
    };
    Some(under(&cfg.prefix, &format!("{dir}/{}", row.command)))
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
    }
}

fn which(command: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(command))
        .find(|p| is_executable(p))
}

fn display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The install steps: only rows whose executable is missing, or every row when `update`.
pub fn plan(cfg: &Config, update: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    if !cfg.enabled {
        return steps;
    }
    let p = &cfg.prefix;
    let wanted = |r: &Row| update || !bin(cfg, r).is_some_and(|b| is_executable(&b));

    let mut packages: Vec<&str> = Vec::new();
    for r in &cfg.rows {
        if let Method::Npm(pkg) = &r.method {
            if !packages.contains(&pkg.as_str()) {
                packages.push(pkg);
            }
        }
    }
    for pkg in packages {
        let users: Vec<&Row> = cfg
            .rows
            .iter()
            .filter(|r| matches!(&r.method, Method::Npm(p) if p == pkg))
            .collect();
        if !users.iter().any(|&r| wanted(r)) {
            continue;
        }
        steps.push(Step {
            method: "npm",
            rows: users.iter().map(|r| r.name.clone()).collect(),
            argv: vec![vec![
                "npm".into(),
                "install".into(),
                "--global".into(),
                "--prefix".into(),
                display(&under(p, "npm")),
                "--no-audit".into(),
                "--no-fund".into(),
                format!("{pkg}@{}", cfg.channel),
            ]],
            env: BTreeMap::from([
                ("npm_config_cache".into(), display(&under(p, "cache/npm"))),
                ("npm_config_update_notifier".into(), "false".into()),
            ]),
        });
    }

    let tools: Vec<&Row> = cfg
        .rows
        .iter()
        .filter(|&r| matches!(r.method, Method::UvTool(_)) && wanted(r))
        .collect();
    if let (false, Some(python), Some(uv_package)) = (
        tools.is_empty(),
        cfg.python.as_ref(),
        cfg.uv_package.as_ref(),
    ) {
        let uv = under(p, "uv/bin/uv");
        if update || !is_executable(&uv) {
            steps.push(Step {
                method: "uv",
                rows: Vec::new(),
                argv: vec![
                    vec![
                        python.clone(),
                        "-m".into(),
                        "venv".into(),
                        display(&under(p, "uv")),
                    ],
                    vec![
                        display(&under(p, "uv/bin/python")),
                        "-m".into(),
                        "pip".into(),
                        "install".into(),
                        "--upgrade".into(),
                        "--disable-pip-version-check".into(),
                        uv_package.clone(),
                    ],
                ],
                env: BTreeMap::new(),
            });
        }
        let uv_env = BTreeMap::from([
            ("UV_TOOL_DIR".into(), display(&under(p, "tools"))),
            ("UV_TOOL_BIN_DIR".into(), display(&under(p, "bin"))),
            ("UV_CACHE_DIR".into(), display(&under(p, "cache/uv"))),
            ("UV_PYTHON_DOWNLOADS".into(), "never".into()),
        ]);
        for r in tools {
            let Method::UvTool(pkg) = &r.method else {
                continue;
            };
            let mut argv = vec![display(&uv), "tool".into(), "install".into()];
            if update {
                argv.push("--upgrade".into());
            }
            argv.extend(["--python".into(), python.clone(), pkg.clone()]);
            steps.push(Step {
                method: "uv-tool",
                rows: vec![r.name.clone()],
                argv: vec![argv],
                env: uv_env.clone(),
            });
        }
    }

    for r in cfg.rows.iter().filter(|&r| wanted(r)) {
        let Method::Script(url) = &r.method else {
            continue;
        };
        let script = format!("{TMP}/install.sh");
        steps.push(Step {
            method: "script",
            rows: vec![r.name.clone()],
            argv: vec![
                vec![
                    "curl".into(),
                    "-fsSL".into(),
                    "--proto".into(),
                    "=https".into(),
                    "--tlsv1.2".into(),
                    "--retry".into(),
                    "2".into(),
                    "-o".into(),
                    script.clone(),
                    url.clone(),
                ],
                vec![
                    "bash".into(),
                    script,
                    "--dir".into(),
                    display(&under(p, "native")),
                ],
            ],
            // The installer writes nothing into the operator's home.
            env: BTreeMap::from([("HOME".into(), TMP.into())]),
        });
    }
    steps
}

/// The extensions the IDE installs: its own tools, and those whose catalog row is selected.
pub fn extensions(cfg: &Config) -> Vec<&Extension> {
    if !cfg.extensions.enabled {
        return Vec::new();
    }
    cfg.extensions
        .install
        .iter()
        .filter(|e| match &e.agent {
            Some(agent) => cfg.enabled && cfg.rows.iter().any(|r| &r.name == agent),
            None => true,
        })
        .collect()
}

/// The dry-run plan, as JSON.
pub fn plan_json(cfg: &Config, update: bool) -> Json {
    let ids: Vec<&str> = extensions(cfg).iter().map(|e| e.id.as_str()).collect();
    let rows: Vec<Json> = cfg
        .rows
        .iter()
        .map(|r| {
            let b = bin(cfg, r);
            json!({
                "name": r.name,
                "kind": r.kind,
                "command": r.command,
                "method": r.method.label(),
                "source": r.method.source(),
                "bin": b.as_deref().map(display),
                "present": b.as_deref().map(is_executable),
                "env": r.env,
                "state": cfg.state.get(&r.name).cloned().unwrap_or_default(),
                "local": cfg.local.contains_key(&r.name),
                "extensions": extensions(cfg).iter().filter(|e| e.agent.as_deref() == Some(r.name.as_str())).map(|e| e.id.as_str()).collect::<Vec<_>>(),
            })
        })
        .collect();
    let steps: Vec<Json> = plan(cfg, update)
        .iter()
        .map(|s| json!({"method": s.method, "rows": s.rows, "argv": s.argv, "env": s.env}))
        .collect();
    let terminal: Vec<Json> = cfg
        .extensions
        .terminal_only
        .iter()
        .filter(|t| cfg.rows.iter().any(|r| r.name == t.agent))
        .map(|t| json!({"agent": t.agent, "reason": t.reason}))
        .collect();
    json!({
        "enabled": cfg.enabled,
        "prefix": display(&cfg.prefix),
        "channel": cfg.channel,
        "mode": if update { "update" } else { "missing" },
        "path": path_dirs(&cfg.prefix).iter().map(|p| display(p)).collect::<Vec<_>>(),
        "rows": rows,
        "steps": steps,
        "extensions": ids,
        "terminal_only": terminal,
    })
}

/// The IDE terminal environment: the prefix ahead of PATH, the declared SSOT exports and the rows'
/// own settings. A value the caller's environment already carries wins.
pub fn environment(
    cfg: &Config,
    ssot: &Ssot,
    current: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if !cfg.enabled {
        return out;
    }
    let ours: Vec<String> = path_dirs(&cfg.prefix).iter().map(|p| display(p)).collect();
    let mut path = ours.clone();
    if let Some(existing) = current.get("PATH") {
        path.extend(
            existing
                .split(':')
                .filter(|d| !d.is_empty() && !ours.iter().any(|o| o.as_str() == *d))
                .map(str::to_string),
        );
    }
    out.push(("PATH".into(), path.join(":")));
    for name in &cfg.export {
        let value = current
            .get(name)
            .filter(|v| !v.is_empty())
            .or_else(|| ssot.exports.get(name))
            .filter(|v| !v.is_empty() && !v.contains("${"));
        if let Some(v) = value {
            out.push((name.clone(), v.clone()));
        }
    }
    for r in &cfg.rows {
        for (k, v) in &r.env {
            if !current.contains_key(k) && !out.iter().any(|(n, _)| n == k) {
                out.push((k.clone(), v.clone()));
            }
        }
    }
    out
}

/// The generation.sync validation: every catalog row is served by an extension or says why it is not.
pub fn check(cfg: &Config) -> Result<String, String> {
    let mut errors = Vec::new();
    for name in &cfg.catalog {
        let ext = cfg
            .extensions
            .install
            .iter()
            .filter(|e| e.agent.as_ref() == Some(name))
            .count();
        let term = cfg
            .extensions
            .terminal_only
            .iter()
            .filter(|t| &t.agent == name)
            .count();
        match (ext, term) {
            (0, 1) => {}
            (n, 0) if n > 0 => {}
            (0, 0) => errors.push(format!(
                "[agent_cli].tools row {name} has neither an [ide.extensions].install extension nor a terminal_only reason"
            )),
            (0, _) => errors.push(format!("[ide.extensions].terminal_only lists {name} more than once")),
            _ => errors.push(format!(
                "[agent_cli].tools row {name} is both an [ide.extensions].install agent and terminal_only"
            )),
        }
    }
    for t in &cfg.extensions.terminal_only {
        if t.reason.trim().is_empty() {
            errors.push(format!(
                "[ide.extensions].terminal_only {}: the reason is empty",
                t.agent
            ));
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("\n"));
    }
    Ok(format!(
        "[ide-agents] {} catalog row(s), {} selected into {}; {} extension(s), {} terminal-only",
        cfg.catalog.len(),
        cfg.rows.len(),
        display(&cfg.prefix),
        extensions(cfg).len(),
        cfg.extensions.terminal_only.len()
    ))
}

#[cfg(unix)]
fn usable(prefix: &Path) -> Result<(), String> {
    let meta = fs::metadata(prefix).map_err(|_| {
        format!(
            "{} is missing: systemd-tmpfiles creates it (usr/lib/tmpfiles.d/50-mios.conf), and an IDE container mounts it",
            prefix.display()
        )
    })?;
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", prefix.display()));
    }
    rustix::fs::access(
        prefix,
        rustix::fs::Access::WRITE_OK | rustix::fs::Access::EXEC_OK,
    )
    .map_err(|_| format!("{} is not writable by this user", prefix.display()))
}

/// Runs the plan into the prefix as its owner. A failed step is reported and the next one still runs.
#[cfg(unix)]
pub fn install(cfg: &Config, update: bool) -> Result<Outcome, String> {
    let mut outcome = Outcome::default();
    let steps = plan(cfg, update);
    if steps.is_empty() {
        return Ok(outcome);
    }
    if rustix::process::geteuid().is_root() {
        return Err(format!(
            "installing into {} as root leaves files its owner cannot update; run it as the prefix owner",
            cfg.prefix.display()
        ));
    }
    usable(&cfg.prefix)?;
    let state = under(&cfg.prefix, ".mios");
    for dir in [state.clone(), under(&cfg.prefix, "cache")] {
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let lock_path = state.join("lock");
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| format!("{}: {e}", lock_path.display()))?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive)
        .map_err(|_| format!("another agent CLI install holds {}", lock_path.display()))?;
    for step in &steps {
        let scratch = if step.argv.iter().flatten().any(|a| a.contains(TMP)) {
            Some(
                tempfile::Builder::new()
                    .prefix("tmp-")
                    .tempdir_in(&state)
                    .map_err(|e| format!("{}: {e}", state.display()))?,
            )
        } else {
            None
        };
        let fill = |s: &str| match &scratch {
            Some(d) => s.replace(TMP, &display(d.path())),
            None => s.to_string(),
        };
        let label = if step.rows.is_empty() {
            step.method.to_string()
        } else {
            format!("{} {}", step.method, step.rows.join(","))
        };
        let mut ok = true;
        for argv in &step.argv {
            let argv: Vec<String> = argv.iter().map(|a| fill(a.as_str())).collect();
            eprintln!("[ide-agents] {}", argv.join(" "));
            let status = Command::new(&argv[0])
                .args(&argv[1..])
                .envs(step.env.iter().map(|(k, v)| (k.clone(), fill(v.as_str()))))
                .stdin(Stdio::null())
                .status();
            match status {
                Ok(s) if s.success() => {}
                Ok(s) => {
                    eprintln!("[ide-agents] {label}: {} exited {s}", argv[0]);
                    ok = false;
                    break;
                }
                Err(e) => {
                    eprintln!("[ide-agents] {label}: {}: {e}", argv[0]);
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            outcome.ran.push(label);
        } else {
            outcome.failed.push(label);
        }
    }
    let present: BTreeMap<&str, Json> = cfg
        .rows
        .iter()
        .map(|r| {
            let b = bin(cfg, r);
            (
                r.name.as_str(),
                json!({"method": r.method.label(), "present": b.as_deref().map(is_executable)}),
            )
        })
        .collect();
    let record = json!({"prefix": display(&cfg.prefix), "rows": present, "failed": outcome.failed});
    let text = serde_json::to_string_pretty(&record).map_err(|e| e.to_string())? + "\n";
    fs::write(state.join("state.json"), text).map_err(|e| format!("{}: {e}", state.display()))?;
    Ok(outcome)
}

#[cfg(not(unix))]
pub fn install(_cfg: &Config, _update: bool) -> Result<Outcome, String> {
    Err("the IDE agent payload installs on Linux".into())
}

/// The IDE command's own data and extension directories, as single `--flag=value` arguments, so
/// the extensions install where that IDE reads them.
pub fn forwarded_ide_args(command: &[String]) -> Vec<String> {
    const DIRS: [&str; 2] = ["--user-data-dir", "--extensions-dir"];
    let mut out = Vec::new();
    let mut it = command.iter().skip(1);
    while let Some(arg) = it.next() {
        for flag in DIRS {
            if arg == flag {
                if let Some(value) = it.next() {
                    out.push(format!("{flag}={value}"));
                }
                break;
            }
            if let Some(value) = arg.strip_prefix(flag).and_then(|v| v.strip_prefix('=')) {
                out.push(format!("{flag}={value}"));
                break;
            }
        }
    }
    out
}

/// Installs the listed extensions through the IDE's own CLI: the missing ones, or all of them to
/// their newest release with `newest`. Inside the IDE terminal the CLI reaches the running server.
pub fn install_extensions(
    cfg: &Config,
    newest: bool,
    ide_args: &[String],
) -> Result<Vec<String>, String> {
    let ids = extensions(cfg);
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let cli = which(&cfg.extensions.cli).ok_or_else(|| {
        format!(
            "{} is not on PATH; the extensions wait for the IDE",
            cfg.extensions.cli
        )
    })?;
    let listed = Command::new(&cli)
        .args(ide_args)
        .arg("--list-extensions")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", cli.display()))?;
    let have: BTreeSet<String> = String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(|l| l.trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect();
    let targets: Vec<String> = ids
        .iter()
        .filter(|e| newest || !have.contains(&e.id.to_ascii_lowercase()))
        .map(|e| e.id.clone())
        .collect();
    if targets.is_empty() {
        return Ok(targets);
    }
    let mut command = Command::new(&cli);
    command.args(ide_args);
    for id in &targets {
        command.arg("--install-extension").arg(id);
    }
    if newest {
        command.arg("--force");
    }
    let status = command
        .stdin(Stdio::null())
        .status()
        .map_err(|e| format!("{}: {e}", cli.display()))?;
    if !status.success() {
        return Err(format!(
            "{} --install-extension exited {status}",
            cli.display()
        ));
    }
    Ok(targets)
}

/// Writes a client file privately (new files 0600) and atomically, keeping an existing file's mode.
fn write_private(path: &Path, text: &str) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    create_private_dir(dir)?;
    let mut tmp =
        tempfile::NamedTempFile::new_in(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if let Ok(meta) = fs::metadata(path) {
        tmp.as_file()
            .set_permissions(meta.permissions())
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    tmp.write_all(text.as_bytes())
        .map_err(|e| format!("{}: {e}", path.display()))?;
    tmp.persist(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(())
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// Creates the selected rows' sign-in directories (0700) so vendor credentials land privately in the IDE user volume.
fn prepare_home(cfg: &Config, home: &Path) -> Result<(), String> {
    if !home.is_dir() {
        return Err(format!("{} is not a directory", home.display()));
    }
    for r in &cfg.rows {
        for entry in cfg.state.get(&r.name).into_iter().flatten() {
            if let Some(dir) = entry.strip_suffix('/') {
                create_private_dir(&home.join(dir))?;
            }
        }
    }
    Ok(())
}

/// Points the selected local rows at MIOS_AI_ENDPOINT through the native projection; returns notes.
fn project_local(
    cfg: &Config,
    ssot: &Ssot,
    home: &Path,
    root: &Path,
    ai_config: &Path,
) -> Vec<String> {
    let mut notes = Vec::new();
    let pick = |env_name: &str, ssot_key: &str| {
        std::env::var(env_name)
            .ok()
            .filter(|v| !v.is_empty())
            .or_else(|| {
                ssot.exports
                    .get(&mios_resolver::names::canonical_name(ssot_key))
                    .cloned()
            })
            .filter(|v| !v.is_empty() && !v.contains("${"))
    };
    let endpoint_name = mios_resolver::names::canonical_name("ai.endpoint");
    let (Some(endpoint), Some(model)) = (
        pick(&endpoint_name, "ai.endpoint"),
        pick(GATEWAY_MODEL, "ai.agent_model"),
    ) else {
        notes.push(
            "the SSOT AI endpoint or agent model is unresolved; local agents left as they are"
                .into(),
        );
        return notes;
    };
    for r in cfg.rows.iter().filter(|r| cfg.local.contains_key(&r.name)) {
        let Some((projection, relative)) = cfg.local.get(&r.name) else {
            continue;
        };
        let path = home.join(relative);
        let prior = fs::read_to_string(&path).ok();
        let input = match prior.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => match serde_json::from_str::<Json>(t) {
                Ok(v) => v,
                Err(e) => {
                    notes.push(format!("{}: left untouched: {e}", path.display()));
                    continue;
                }
            },
            _ => json!({}),
        };
        let child = Command::new(ai_config)
            .arg("--root")
            .arg(root)
            .arg(projection)
            .env(&endpoint_name, &endpoint)
            .env(GATEWAY_MODEL, &model)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let output = child.and_then(|mut c| {
            if let Some(mut stdin) = c.stdin.take() {
                stdin.write_all(input.to_string().as_bytes())?;
            }
            c.wait_with_output()
        });
        let projected = match output {
            Ok(o) if o.status.success() => {
                serde_json::from_slice::<Json>(&o.stdout).map_err(|e| e.to_string())
            }
            Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
            Err(e) => Err(format!("{}: {e}", ai_config.display())),
        };
        match projected.and_then(|v| serde_json::to_string_pretty(&v).map_err(|e| e.to_string())) {
            Ok(text) => {
                let text = text + "\n";
                if prior.as_deref() != Some(text.as_str()) {
                    if let Err(e) = write_private(&path, &text) {
                        notes.push(e);
                    }
                }
            }
            Err(e) => notes.push(format!("{} local projection: {e}", r.name)),
        }
    }
    notes
}

#[cfg(unix)]
fn spawn_detached(argv: &[String], log: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log)
        .map_err(|e| format!("{}: {e}", log.display()))?;
    let err = file.try_clone().map_err(|e| e.to_string())?;
    // setsid -f re-parents the job to init, so neither the IDE nor an entrypoint's $(...) waits on it.
    let (mut command, detached) = match which("setsid") {
        Some(setsid) => {
            let mut c = Command::new(setsid);
            c.arg("-f").args(argv);
            (c, true)
        }
        None => {
            let mut c = Command::new(&argv[0]);
            c.args(&argv[1..]);
            (c, false)
        }
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(err)
        .spawn()
        .map_err(|e| format!("{}: {e}", argv[0]))?;
    if detached {
        child.wait().map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// The first-start background jobs: missing CLIs into the prefix, missing (or newest) extensions.
#[cfg(unix)]
fn background(
    cfg: &Config,
    root: &Path,
    runtime: bool,
    home: Option<&Path>,
    ide_args: &[String],
) -> Vec<String> {
    let mut notes = Vec::new();
    let Ok(me) = std::env::current_exe() else {
        notes.push("cannot locate mios-gen; background installs skipped".into());
        return notes;
    };
    let mut base = vec![display(&me), "ide-agents".into()];
    let mut tail = vec!["--root".into(), display(root)];
    if runtime {
        tail.push("--runtime".into());
    }
    let root_user = rustix::process::geteuid().is_root();
    if cfg.enabled && cfg.first_start && root_user && !plan(cfg, false).is_empty() {
        notes.push(format!(
            "running as root: the agent CLI install into {} waits for the IDE user",
            cfg.prefix.display()
        ));
    } else if cfg.enabled && cfg.first_start && !plan(cfg, false).is_empty() {
        match usable(&cfg.prefix) {
            Ok(()) => {
                let state = under(&cfg.prefix, ".mios");
                let argv: Vec<String> = base
                    .iter()
                    .cloned()
                    .chain(["install".into()])
                    .chain(tail.iter().cloned())
                    .collect();
                if let Err(e) = fs::create_dir_all(&state)
                    .map_err(|e| format!("{}: {e}", state.display()))
                    .and_then(|()| spawn_detached(&argv, &state.join("install.log")))
                {
                    notes.push(e);
                }
            }
            Err(e) => notes.push(format!("{e}; the image's agent CLIs stay on PATH")),
        }
    }
    if !extensions(cfg).is_empty() {
        if let Some(home) = home {
            let dir = home.join(".local/state/mios");
            base.extend(["extensions".into(), "--install".into()]);
            if cfg.extensions.refresh_on_start {
                base.push("--update".into());
            }
            base.extend(ide_args.iter().map(|a| format!("--ide-arg={a}")));
            base.extend(tail);
            if let Err(e) = create_private_dir(&dir)
                .and_then(|()| spawn_detached(&base, &dir.join("ide-extensions.log")))
            {
                notes.push(e);
            }
        }
    }
    notes
}

#[cfg(not(unix))]
fn background(
    _cfg: &Config,
    _root: &Path,
    _runtime: bool,
    _home: Option<&Path>,
    _ide_args: &[String],
) -> Vec<String> {
    vec!["background installs run on Linux".into()]
}

fn quote(v: &str) -> String {
    format!("'{}'", v.replace('\'', "'\\''"))
}

fn current_env() -> BTreeMap<String, String> {
    std::env::vars().collect()
}

/// The IDE hook. It never blocks the IDE: every failure is a note, and CMD still runs.
fn start(args: &Args) -> ExitCode {
    let mut vars = Vec::new();
    match load(&args.root, args.runtime).and_then(|s| config(&s).map(|c| (s, c))) {
        Ok((ssot, cfg)) => {
            let home = args
                .home
                .clone()
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from));
            let mut notes = Vec::new();
            if let Some(home) = &home {
                if cfg.enabled {
                    if let Err(e) = prepare_home(&cfg, home) {
                        notes.push(e);
                    }
                    notes.extend(project_local(
                        &cfg,
                        &ssot,
                        home,
                        &args.root,
                        &args.ai_config,
                    ));
                }
            }
            let mut ide_args = args.ide_args.clone();
            ide_args.extend(forwarded_ide_args(&args.command));
            notes.extend(background(
                &cfg,
                &args.root,
                args.runtime,
                home.as_deref(),
                &ide_args,
            ));
            for n in notes {
                eprintln!("[ide-agents] {n}");
            }
            vars = environment(&cfg, &ssot, &current_env());
        }
        Err(e) => eprintln!("[ide-agents] {e}; the IDE starts without the agent payload"),
    }
    if args.command.is_empty() {
        for (k, v) in &vars {
            println!("export {k}={}", quote(v));
        }
        return ExitCode::SUCCESS;
    }
    exec(&args.command, &vars)
}

#[cfg(unix)]
fn exec(command: &[String], vars: &[(String, String)]) -> ExitCode {
    use std::os::unix::process::CommandExt;
    let err = Command::new(&command[0])
        .args(&command[1..])
        .envs(vars.iter().cloned())
        .exec();
    eprintln!("[ide-agents] {}: {err}", command[0]);
    ExitCode::from(127)
}

#[cfg(not(unix))]
fn exec(command: &[String], vars: &[(String, String)]) -> ExitCode {
    match Command::new(&command[0])
        .args(&command[1..])
        .envs(vars.iter().cloned())
        .status()
    {
        Ok(s) => ExitCode::from(s.code().unwrap_or(1) as u8),
        Err(e) => {
            eprintln!("[ide-agents] {}: {e}", command[0]);
            ExitCode::from(127)
        }
    }
}

fn describe(r: &Row, channel: &str) -> String {
    match &r.method {
        Method::Npm(p) => format!("npm {p}@{channel}"),
        Method::UvTool(p) => format!("uv tool {p} (newest)"),
        Method::Script(u) => format!("installer {u}"),
        Method::Image => "image payload on PATH (unchanged)".into(),
    }
}

/// `mios agents --update`: the newest release of every selected row and extension, after the operator's OK.
fn update(cfg: &Config, args: &Args) -> ExitCode {
    if args.dry_run {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan_json(cfg, true)).unwrap_or_default()
        );
        return ExitCode::SUCCESS;
    }
    if !cfg.enabled {
        println!("[ide.agents] is disabled; nothing to update");
        return ExitCode::SUCCESS;
    }
    let ids: Vec<String> = extensions(cfg).iter().map(|e| e.id.clone()).collect();
    println!(
        "mios agents --update: newest releases into {}",
        cfg.prefix.display()
    );
    for r in &cfg.rows {
        println!("  {:<16} {}", r.name, describe(r, &cfg.channel));
    }
    if !ids.is_empty() {
        println!(
            "  extensions       {} (via {})",
            ids.join(", "),
            cfg.extensions.cli
        );
    }
    if !args.yes {
        if !std::io::stdin().is_terminal() {
            eprintln!(
                "mios agents --update needs the operator's OK: run it in a terminal, or pass --yes"
            );
            return ExitCode::from(2);
        }
        print!("Update them now? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().lock().read_line(&mut answer);
        if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Nothing changed.");
            return ExitCode::from(1);
        }
    }
    let mut failed = false;
    match install(cfg, true) {
        Ok(o) => {
            for f in &o.failed {
                eprintln!("[ide-agents] failed: {f}");
            }
            failed |= !o.failed.is_empty();
        }
        Err(e) => {
            eprintln!("[ide-agents] {e}");
            failed = true;
        }
    }
    if !ids.is_empty() {
        if let Err(e) = install_extensions(cfg, true, &args.ide_args) {
            eprintln!("[ide-agents] {e}");
            failed = true;
        }
    }
    if failed {
        ExitCode::FAILURE
    } else {
        println!("Updated.");
        ExitCode::SUCCESS
    }
}

/// `mios-gen ide-agents <action>`.
pub fn cli(args: Args) -> ExitCode {
    if args.action == "start" {
        return start(&args);
    }
    let loaded = load(&args.root, args.runtime).and_then(|s| config(&s).map(|c| (s, c)));
    let (ssot, cfg) = match loaded {
        Ok(v) => v,
        Err(e) => {
            eprintln!("[ide-agents] {e}");
            return ExitCode::FAILURE;
        }
    };
    let pretty = |v: &Json| serde_json::to_string_pretty(v).unwrap_or_default();
    match args.action.as_str() {
        "check" => match check(&cfg) {
            Ok(summary) => {
                println!("{summary}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        },
        "plan" => {
            println!("{}", pretty(&plan_json(&cfg, args.update)));
            ExitCode::SUCCESS
        }
        "env" => {
            for (k, v) in environment(&cfg, &ssot, &current_env()) {
                println!("export {k}={}", quote(&v));
            }
            ExitCode::SUCCESS
        }
        "extensions" if args.install => match install_extensions(&cfg, args.update, &args.ide_args)
        {
            Ok(done) => {
                println!(
                    "[ide-agents] extensions installed: {}",
                    if done.is_empty() {
                        "none needed".into()
                    } else {
                        done.join(", ")
                    }
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("[ide-agents] {e}");
                ExitCode::FAILURE
            }
        },
        "extensions" => {
            if args.json {
                let rows: Vec<Json> = extensions(&cfg)
                    .iter()
                    .map(|e| json!({"id": e.id, "agent": e.agent}))
                    .collect();
                println!("{}", pretty(&json!(rows)));
            } else {
                for e in extensions(&cfg) {
                    println!("{}", e.id);
                }
            }
            ExitCode::SUCCESS
        }
        "install" if args.dry_run => {
            println!("{}", pretty(&plan_json(&cfg, args.update)));
            ExitCode::SUCCESS
        }
        "install" => match install(&cfg, args.update) {
            Ok(o) => {
                eprintln!(
                    "[ide-agents] {} step(s) ran, {} failed{}",
                    o.ran.len(),
                    o.failed.len(),
                    if o.failed.is_empty() {
                        String::new()
                    } else {
                        format!(": {}", o.failed.join("; "))
                    }
                );
                if o.failed.is_empty() {
                    ExitCode::SUCCESS
                } else {
                    ExitCode::FAILURE
                }
            }
            Err(e) => {
                eprintln!("[ide-agents] {e}");
                ExitCode::FAILURE
            }
        },
        "update" => update(&cfg, &args),
        other => {
            eprintln!("[ide-agents] unknown action {other:?}: plan, check, env, extensions, install, start or update");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"
[agent_cli]
enabled = true
python = "python3"
uv_package = "uv"
gamma_package = "gamma-pkg"
delta_installer = "https://example.invalid/install.sh"
tools = [
  { name = "alpha", package = "@scope/alpha", kind = "npm", launch_template = "alpha -p {task}", env = { ALPHA_NO_SELF_UPDATE = "1" } },
  { name = "alpha-cloud", package = "@scope/alpha", kind = "cloud", launch_template = "alpha --cloud {task}", env = { ALPHA_NO_SELF_UPDATE = "1" } },
  { name = "beta", package = "beta-cli", kind = "npm", launch_template = "beta run {task}" },
  { name = "gamma", kind = "python", launch_template = "gamma --message {task}" },
  { name = "delta", kind = "native", launch_template = "delta -p {task}" },
  { name = "epsilon", kind = "native", launch_template = "epsilon {task}" },
  { name = "zeta", kind = "cloud", launch_template = "zcli task create {task}" },
]
[agent_cli.interaction.clients.beta]
path = ".config/beta/beta.json"
format = "json"

[ide.agents]
enabled = true
tools = ["*"]
exclude = []
prefix = "/srv/agent-cli"
channel = "latest"
install_on_first_start = true
export = ["MIOS_AI_ENDPOINT"]
local = { beta = "--beta-stdin" }
[ide.agents.recipes]
gamma = { method = "uv-tool", package_key = "gamma_package" }
delta = { method = "script", url_key = "delta_installer" }
epsilon = { method = "image" }
[ide.agents.state]
alpha = [".alpha/", ".alpha.json"]
beta = [".config/beta/", ".local/share/beta/"]

[ide.extensions]
enabled = true
cli = "editor"
refresh_on_start = true
install = [
  { id = "pub.alpha-ext", agent = "alpha" },
  { id = "pub.beta-ext", agent = "beta" },
]
terminal_only = [
  { agent = "alpha-cloud", reason = "served by the alpha extension" },
  { agent = "gamma", reason = "none published" },
  { agent = "delta", reason = "none published" },
  { agent = "epsilon", reason = "none published" },
  { agent = "zeta", reason = "a system CLI command" },
]

[ai]
endpoint = "http://localhost:9/v1"
"#;

    fn ssot_from(text: &str) -> Ssot {
        let doc: Value = text.parse().unwrap();
        let mut exports = mios_resolver::emit::build_exports_map(&doc, 0);
        mios_resolver::emit::resolve_cross_references(&mut exports);
        Ssot { doc, exports }
    }

    fn with(edit: &str) -> Ssot {
        let mut doc: Value = FIXTURE.parse().unwrap();
        mios_resolver::merge::deep_merge(&mut doc, edit.parse().unwrap());
        let mut exports = mios_resolver::emit::build_exports_map(&doc, 0);
        mios_resolver::emit::resolve_cross_references(&mut exports);
        Ssot { doc, exports }
    }

    fn value(text: &str) -> Value {
        text.parse().unwrap()
    }

    fn names(cfg: &Config) -> Vec<&str> {
        cfg.rows.iter().map(|r| r.name.as_str()).collect()
    }

    #[test]
    fn star_selects_every_catalog_row_in_order() {
        let cfg = config(&ssot_from(FIXTURE)).unwrap();
        assert_eq!(
            names(&cfg),
            cfg.catalog.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert_eq!(cfg.prefix, PathBuf::from("/srv/agent-cli"));
        assert!(check(&cfg).is_ok());
    }

    #[test]
    fn a_tool_of_the_ide_is_installed_whatever_agents_it_carries() {
        let tool = "[ide.extensions]\ntools = [{ id = \"pub.containers\", purpose = \"the person's own containers\" }]\n";
        let ids = |cfg: &Config| {
            extensions(cfg)
                .iter()
                .map(|e| e.id.clone())
                .collect::<Vec<_>>()
        };
        let cfg = config(&with(tool)).unwrap();
        assert_eq!(
            ids(&cfg),
            ["pub.alpha-ext", "pub.beta-ext", "pub.containers"]
        );
        assert!(check(&cfg).is_ok(), "a tool fronts no catalog row");
        let off = config(&with(&format!("{tool}[ide.agents]\nenabled = false\n"))).unwrap();
        assert_eq!(ids(&off), ["pub.containers"]);
        let none = config(&with(&format!("{tool}enabled = false\n"))).unwrap();
        assert!(
            extensions(&none).is_empty(),
            "[ide.extensions].enabled = false installs nothing"
        );
        for bad in [
            "[ide.extensions]\ntools = [{ id = \"pub.alpha-ext\", purpose = \"twice\" }]\n",
            "[ide.extensions]\ntools = [{ id = \"pub.x\", purpose = \" \" }]\n",
            "[ide.extensions]\ntools = [{ id = \"no-dot\", purpose = \"x\" }]\n",
        ] {
            assert!(config(&with(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_shipped_ide_works_with_the_persons_own_containers() {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        ))
        .unwrap();
        let doc: Value = text.parse().unwrap();
        let tools = doc["ide"]["extensions"]["tools"].as_array().unwrap();
        assert!(tools
            .iter()
            .any(|t| t["id"].as_str() == Some("ms-azuretools.vscode-containers")));
    }

    #[test]
    fn names_and_exclude_narrow_the_selection() {
        let cfg = config(&with("[ide.agents]\ntools = [\"beta\", \"alpha\"]\n")).unwrap();
        assert_eq!(names(&cfg), ["alpha", "beta"]);
        let cfg = config(&with("[ide.agents]\nexclude = [\"alpha\", \"zeta\"]\n")).unwrap();
        assert!(!names(&cfg).contains(&"alpha") && !names(&cfg).contains(&"zeta"));
        assert_eq!(
            extensions(&cfg)
                .iter()
                .map(|e| e.id.as_str())
                .collect::<Vec<_>>(),
            ["pub.beta-ext"]
        );
        let off = config(&with("[ide.agents]\nenabled = false\n")).unwrap();
        assert!(plan(&off, true).is_empty() && extensions(&off).is_empty());
    }

    #[test]
    fn unknown_names_are_refused() {
        for edit in [
            "[ide.agents]\ntools = [\"nope\"]\n",
            "[ide.agents]\nexclude = [\"nope\"]\n",
            "[ide.agents]\ntools = [\"*\", \"alpha\"]\n",
            "[ide.agents.recipes]\nnope = { method = \"image\" }\n",
            "[ide.agents.state]\nnope = [\".x/\"]\n",
            "[ide.agents.state]\nalpha = [\"../escape/\"]\n",
            "[ide.agents]\nlocal = { nope = \"--x\" }\n",
            "[ide.agents]\nexport = [\"VENDOR_API_KEY\"]\n",
        ] {
            assert!(config(&with(edit)).is_err(), "accepted: {edit}");
        }
        let mut bad: Value = FIXTURE.parse().unwrap();
        bad["ide"]["extensions"]["install"] =
            Value::Array(vec![value("id = \"pub.x\"\nagent = \"nope\"\n")]);
        assert!(config(&Ssot {
            doc: bad,
            exports: ssot_from(FIXTURE).exports
        })
        .is_err());
    }

    #[test]
    fn recipes_resolve_through_catalog_keys() {
        let cfg = config(&ssot_from(FIXTURE)).unwrap();
        let by = |n: &str| {
            cfg.rows
                .iter()
                .find(|r| r.name == n)
                .unwrap()
                .method
                .clone()
        };
        assert_eq!(by("alpha"), Method::Npm("@scope/alpha".into()));
        assert_eq!(by("alpha-cloud"), Method::Npm("@scope/alpha".into()));
        assert_eq!(by("gamma"), Method::UvTool("gamma-pkg".into()));
        assert_eq!(
            by("delta"),
            Method::Script("https://example.invalid/install.sh".into())
        );
        assert_eq!(by("epsilon"), Method::Image);
        assert_eq!(by("zeta"), Method::Image);
        assert!(config(&with(
            "[ide.agents.recipes]\ndelta = { method = \"script\", url_key = \"gamma_package\" }\n"
        ))
        .is_err());
        let mut no_recipe: Value = FIXTURE.parse().unwrap();
        no_recipe["ide"]["agents"]["recipes"]
            .as_table_mut()
            .unwrap()
            .remove("delta");
        assert!(config(&Ssot {
            doc: no_recipe,
            exports: ssot_from(FIXTURE).exports
        })
        .is_err());
    }

    #[test]
    fn option_shaped_packages_are_refused() {
        let text = FIXTURE.replace(
            "package = \"beta-cli\"",
            "package = \"--registry=http://x\"",
        );
        assert!(config(&ssot_from(&text)).is_err());
    }

    #[test]
    fn plan_dedupes_shared_packages_and_stays_in_the_prefix() {
        let cfg = config(&ssot_from(FIXTURE)).unwrap();
        let steps = plan(&cfg, false);
        let npm: Vec<&Step> = steps.iter().filter(|s| s.method == "npm").collect();
        assert_eq!(npm.len(), 2);
        assert_eq!(npm[0].rows, ["alpha", "alpha-cloud"]);
        assert_eq!(npm[0].argv[0].last().unwrap(), "@scope/alpha@latest");
        assert!(npm[0].argv[0].contains(&"/srv/agent-cli/npm".to_string()));
        assert_eq!(steps.iter().filter(|s| s.method == "uv").count(), 1);
        assert_eq!(steps.iter().filter(|s| s.method == "uv-tool").count(), 1);
        let script = steps.iter().find(|s| s.method == "script").unwrap();
        assert_eq!(script.env.get("HOME").map(String::as_str), Some(TMP));
        assert!(script.argv[1].contains(&"/srv/agent-cli/native".to_string()));
        assert!(!steps
            .iter()
            .any(|s| s.rows.iter().any(|r| r == "epsilon" || r == "zeta")));
        let update = plan(&cfg, true);
        assert!(update
            .iter()
            .any(|s| s.method == "uv-tool" && s.argv[0].contains(&"--upgrade".to_string())));
    }

    #[cfg(unix)]
    #[test]
    fn missing_mode_skips_installed_rows() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().display().to_string();
        let cfg = config(&with(&format!("[ide.agents]\nprefix = {prefix:?}\n"))).unwrap();
        let bin = dir.path().join("npm/bin/alpha");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!plan(&cfg, false)
            .iter()
            .any(|s| s.rows.contains(&"alpha".to_string())));
        assert!(plan(&cfg, true)
            .iter()
            .any(|s| s.rows.contains(&"alpha".to_string())));
    }

    #[test]
    fn environment_puts_the_prefix_first_and_the_caller_wins() {
        let ssot = ssot_from(FIXTURE);
        let cfg = config(&ssot).unwrap();
        let current = BTreeMap::from([(
            "PATH".to_string(),
            "/usr/bin:/srv/agent-cli/bin:/bin".to_string(),
        )]);
        let env: BTreeMap<String, String> =
            environment(&cfg, &ssot, &current).into_iter().collect();
        assert_eq!(
            env["PATH"],
            "/srv/agent-cli/npm/bin:/srv/agent-cli/bin:/srv/agent-cli/native:/usr/bin:/bin"
        );
        assert_eq!(env["MIOS_AI_ENDPOINT"], "http://localhost:9/v1");
        assert_eq!(env["ALPHA_NO_SELF_UPDATE"], "1");
        let current = BTreeMap::from([
            (
                "MIOS_AI_ENDPOINT".to_string(),
                "http://other/v1".to_string(),
            ),
            ("ALPHA_NO_SELF_UPDATE".to_string(), "0".to_string()),
        ]);
        let env: BTreeMap<String, String> =
            environment(&cfg, &ssot, &current).into_iter().collect();
        assert_eq!(env["MIOS_AI_ENDPOINT"], "http://other/v1");
        assert!(!env.contains_key("ALPHA_NO_SELF_UPDATE"));
    }

    #[test]
    fn credential_row_env_and_conflicts_are_refused() {
        let text = FIXTURE.replace(
            "ALPHA_NO_SELF_UPDATE = \"1\" } },\n  { name = \"alpha-cloud\"",
            "VENDOR_TOKEN = \"x\" } },\n  { name = \"alpha-cloud\"",
        );
        assert!(config(&ssot_from(&text)).is_err());
        let text = FIXTURE.replacen(
            "ALPHA_NO_SELF_UPDATE = \"1\"",
            "ALPHA_NO_SELF_UPDATE = \"0\"",
            1,
        );
        assert!(config(&ssot_from(&text)).is_err());
    }

    #[test]
    fn check_needs_every_row_served_or_explained() {
        let mut doc: Value = FIXTURE.parse().unwrap();
        doc["ide"]["extensions"]["terminal_only"]
            .as_array_mut()
            .unwrap()
            .pop();
        let cfg = config(&Ssot {
            doc,
            exports: ssot_from(FIXTURE).exports,
        })
        .unwrap();
        assert!(check(&cfg).unwrap_err().contains("zeta"));
        let mut doc: Value = FIXTURE.parse().unwrap();
        doc["ide"]["extensions"]["terminal_only"]
            .as_array_mut()
            .unwrap()
            .push(value("agent = \"alpha\"\nreason = \"dup\"\n"));
        let cfg = config(&Ssot {
            doc,
            exports: ssot_from(FIXTURE).exports,
        })
        .unwrap();
        assert!(check(&cfg).is_err());
    }

    #[test]
    fn the_ide_commands_directories_are_forwarded() {
        let command: Vec<String> = [
            "editor",
            "--bind-addr",
            "127.0.0.1:1",
            "--user-data-dir",
            "/d",
            "--extensions-dir=/e",
            "/work",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            forwarded_ide_args(&command),
            ["--user-data-dir=/d", "--extensions-dir=/e"]
        );
        assert!(forwarded_ide_args(&command[..3]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn home_preparation_creates_private_sign_in_directories_only() {
        use std::os::unix::fs::PermissionsExt;
        let cfg = config(&ssot_from(FIXTURE)).unwrap();
        let home = tempfile::tempdir().unwrap();
        prepare_home(&cfg, home.path()).unwrap();
        let mode = |p: &str| {
            fs::metadata(home.path().join(p))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode(".alpha"), 0o700);
        assert_eq!(mode(".local/share/beta"), 0o700);
        assert!(!home.path().join(".alpha.json").exists());
    }
}
