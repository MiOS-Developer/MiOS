// AI-hint: Projects the agent role files, the workspace agent and the routing section of system.md into every agent CLI's native format.
// AI-related: .agents/plugins/mios-mcp/mcp_config.json, .agents/agents/, usr/share/mios/ai/mios-workspace-agent.md, usr/share/mios/ai/system.md
use super::support::{self, space};
use crate::pyfmt::repr;
use clap::Parser;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

pub const TOOLS: &[super::Tool] = &[(NAME, main)];

const NAME: &str = "render-mios-workspace-agent.py";
const AGENT: &str = "mios-workspace";
const DESC: &str =
    "MiOS AI Workspace head or assigned worker with native MCP tools and verified task handoff.";
const ROLE: &str = "usr/share/mios/ai/mios-workspace-agent.md";
const MARK: &str = "Generated from usr/share/mios/ai/mios-workspace-agent.md; do not edit.";
const ROLE_DIR: &str = ".agents/agents";
const ROLE_MARK: &str = "Generated from .agents/agents/";
const SYSTEM: &str = "usr/share/mios/ai/system.md";
const ROUTING_HEADING: &str = "## MiOS workspace routing";
const ROUTING_POINTER: &str =
    "Follow the MiOS workspace routing in `/usr/share/mios/ai/system.md`.";
const SUBAGENTS: &str = ".agents/subagents.json";
/// The one CLI that gets a native file per role; the others keep the workspace agent.
const ROLE_TARGET: &str = ".claude/agents";
const WRITE_TOOLS: &[&str] = &["write_to_file", "replace_file_content"];
const SUBAGENT_TOOLS: &[&str] = &[
    "invoke_subagent",
    "manage_subagents",
    "mios_tmux_fleet_start",
    "mios_tmux_worker_launch",
];
const FRONTMATTER_KEYS: &[&str] = &["name", "aliases", "role", "description", "model", "tools"];

/// The plugin's own server list. It stays empty: the user configuration starts the server, and the
/// plugin must not start a second one.
const PLUGIN: &str = ".agents/plugins/mios-mcp/mcp_config.json";
const NO_SERVERS: &str = "{\n  \"mcpServers\": {}\n}\n";

/// Repository-relative path and text of each projection.
type Outputs = Vec<(String, String)>;

/// Project the MiOS agent sources into every supported native agent format.
#[derive(Parser)]
#[command(name = NAME, infer_long_args = true, args_override_self = true)]
struct Args {
    #[arg(long)]
    root: Option<PathBuf>,
    #[arg(long)]
    check: bool,
}

fn quote(text: &str) -> String {
    Value::from(text).to_string()
}

/// The routing section of system.md, heading included, without trailing blank lines.
fn routing_section(system: &str) -> Result<&str, String> {
    let start = system
        .find(&format!("\n{ROUTING_HEADING}\n"))
        .ok_or_else(|| format!("{SYSTEM} has no '{ROUTING_HEADING}' section"))?;
    let rest = &system[start + 1..];
    let end = rest[ROUTING_HEADING.len()..]
        .find("\n## ")
        .map_or(rest.len(), |at| at + ROUTING_HEADING.len());
    Ok(rest[..end].trim_end_matches(space))
}

fn expand(body: &str, routing: &str) -> String {
    body.split('\n')
        .map(|line| match line.trim_matches(space) {
            ROUTING_POINTER => routing,
            _ => line,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The restricted YAML frontmatter of a role file, and its body.
fn parse_role<'a>(text: &'a str, source: &str) -> Result<(Map<String, Value>, &'a str), String> {
    let (head, body) = text
        .strip_prefix("---\n")
        .ok_or_else(|| format!("{source}: missing YAML frontmatter"))?
        .split_once("\n---\n")
        .ok_or_else(|| format!("{source}: unterminated YAML frontmatter"))?;
    let mut fields = Map::new();
    for line in head.split('\n') {
        // A list item belongs to the key read last.
        if let (Some(item), Some(Value::Array(list))) =
            (line.strip_prefix("  - "), fields.values_mut().last())
        {
            list.push(item.trim_matches(space).into());
            continue;
        }
        match line.split_once(':') {
            Some((key, value)) if !line.starts_with(' ') => {
                let (key, value) = (key.trim_matches(space), value.trim_matches(space));
                if !FRONTMATTER_KEYS.contains(&key) || fields.contains_key(key) {
                    let key = repr(&key.into());
                    return Err(format!("{source}: unexpected or repeated key {key}"));
                }
                let value = if value.is_empty() {
                    json!([])
                } else {
                    value.into()
                };
                fields.insert(key.into(), value);
            }
            _ if line.chars().all(space) => {}
            _ => {
                let line = repr(&line.into());
                return Err(format!("{source}: unparseable frontmatter line {line}"));
            }
        }
    }
    for key in ["name", "role", "description"] {
        if !fields.get(key).is_some_and(Value::is_string) {
            return Err(format!("{source}: frontmatter needs a non-empty '{key}'"));
        }
    }
    for key in ["aliases", "tools"] {
        if !fields.entry(key).or_insert_with(|| json!([])).is_array() {
            return Err(format!("{source}: '{key}' must be a list"));
        }
    }
    Ok((fields, body.trim_start_matches('\n')))
}

/// A Markdown agent file; `extra` holds the CLI's own frontmatter lines.
fn md(body: &str, extra: &str, name: &str, description: &str, mark: &str) -> String {
    let (name, description) = (quote(name), quote(description));
    format!("---\nname: {name}\ndescription: {description}\n{extra}---\n<!-- {mark} -->\n\n{body}")
}

/// The workspace agent and its slash commands, for every CLI.
fn render(body: &str, routing: &str) -> Outputs {
    let body = &expand(body, routing);
    let agent = |extra| md(body, extra, AGENT, DESC, MARK);
    let (name, description, instructions) = (quote(AGENT), quote(DESC), quote(body));
    // The two major versions of this CLI name the field differently. Neither
    // command may move a verified tmux head into a background child.
    let foreground = "subagent: false\nsubtask: false\n";
    [
        (
            ".agents/agents/mios-workspace/agent.md",
            agent("subagent: true\nmainAgent: true\nmodel: \"inherit\"\ncommandExecutionPolicy: \"sandbox\"\n"),
        ),
        (".claude/agents/mios-workspace.md", agent("model: \"inherit\"\n")),
        (
            ".codex/agents/mios-workspace.toml",
            format!("# {MARK}\nname = {name}\ndescription = {description}\ndeveloper_instructions = {instructions}\n"),
        ),
        (".gemini/agents/mios-workspace.md", agent("")),
        (".opencode/agents/mios-workspace.md", agent("mode: \"primary\"\n")),
        (".github/agents/mios-workspace.agent.md", agent("")),
        // This CLI rejects unknown keys, `name` included: the file name is the agent id.
        (
            ".vibe/agents/mios-workspace.toml",
            format!("# {MARK}\ndescription = {description}\nagent_type = \"agent\"\ndisplay_name = \"MiOS Workspace\"\ninstructions = {instructions}\n"),
        ),
        (
            ".opencode/commands/agent.md",
            format!(
                "---\ndescription: {description}\nagent: {name}\n{foreground}---\n<!-- {MARK} -->\n\n\
                 Use the native MiOS Workspace agent for the authorized task, or read the \
                 native agent inventory if no task was supplied. Do not start another CLI \
                 or change the selected provider. Report unsupported local routing and quota limits.\n\n\
                 Operator request: $ARGUMENTS\n"
            ),
        ),
        (
            ".opencode/commands/agents.md",
            format!(
                "---\ndescription: \"Show native MiOS Workspace agent status\"\n{foreground}---\n<!-- {MARK} -->\n\n\
                 Discover mios_agent_observe in the scoped MiOS MCP inventory. Report worker, \
                 process, pane and available mailbox evidence without taking a head lease. \
                 Report missing access; do not substitute an internal child session list. \
                 Do not start, stop, or refill workers or change tool access from this inventory command.\n"
            ),
        ),
    ]
    .map(|(path, text)| (path.to_string(), text))
    .into()
}

/// Each role's native agent file, then subagents.json. `roles` holds (name, source text) by name.
fn render_roles(roles: &[(String, String)], routing: &str) -> Result<Outputs, String> {
    let (mut out, mut entries) = (Outputs::new(), Vec::new());
    for (name, text) in roles {
        let source = format!("{ROLE_DIR}/{name}.md");
        let (fields, body) = parse_role(text, &source)?;
        if fields["name"] != *name {
            let found = repr(&fields["name"]);
            return Err(format!("{source}: name {found} must match the file name"));
        }
        let body = expand(body, routing);
        let grants = |wanted: &[&str]| {
            let tools = fields["tools"].as_array();
            tools.is_some_and(|t| t.iter().any(|t| wanted.iter().any(|w| t == w)))
        };
        entries.push(json!({
            "name": name,
            "aliases": fields["aliases"],
            "role": fields["role"],
            "description": fields["description"],
            "tools": fields["tools"],
            "enable_write_tools": grants(WRITE_TOOLS),
            "enable_subagent_tools": grants(SUBAGENT_TOOLS),
            "system_prompt": body.trim_matches(space),
        }));
        let model = match fields.get("model") {
            Some(Value::Array(items)) if !items.is_empty() => {
                let items: Vec<_> = items.iter().map(Value::to_string).collect();
                format!("[{}]", items.join(", "))
            }
            Some(model @ Value::String(_)) => model.to_string(),
            _ => quote("inherit"),
        };
        // The role's `tools` are left out: they name another CLI's tools, and
        // without the key this one grants its defaults.
        out.push((
            format!("{ROLE_TARGET}/{name}.md"),
            md(
                &body,
                &format!("model: {model}\n"),
                name,
                fields["description"].as_str().unwrap_or_default(),
                &format!("{ROLE_MARK}{name}.md; do not edit."),
            ),
        ));
    }
    let subagents = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$comment": format!("{ROLE_MARK}*.md; do not edit."),
        "title": "MiOS Subagents Configuration",
        "description": "Canonical MiOS subagent personas, capabilities and constraints, \
                        projected from the role files in .agents/agents/.",
        "version": "3.0.0",
        "subagents": entries,
    });
    out.push((SUBAGENTS.into(), format!("{subagents:#}\n")));
    Ok(out)
}

/// The `*.md` files directly in `dir`, by name; none when it cannot be listed.
fn markdown_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".md") && path.is_file())
        .collect();
    files.sort();
    files
}

/// A text file, with any line ending read as a newline.
fn source(path: &Path) -> Result<String, String> {
    Ok(support::text(path)?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

/// The text below the file's own header line, which describes the source and not the agent.
fn without_hint(text: &str) -> &str {
    let below = text
        .split_once('\n')
        .filter(|(line, _)| line.starts_with("<!-- AI-hint:"));
    below.map_or(text, |(_, rest)| rest)
}

/// A source file, or an exit status (2: not text, 1: it could not be read) and message.
fn input(path: &Path) -> Result<String, (i32, String)> {
    source(path).map_err(|message| (1 + i32::from(fs::read(path).is_ok()), message))
}

/// Whether the server list is one that this system wrote itself. Another server, a deny list or
/// an own tool policy is the operator's and stays.
fn own_servers(text: &str) -> bool {
    const SERVER: &str = "/usr/libexec/mios/mios-mcp-server";
    let Ok(mut list) = serde_json::from_str::<Value>(text) else {
        return false;
    };
    let entry = list.pointer_mut("/mcpServers/mios-control");
    let Some(entry) = entry.and_then(Value::as_object_mut) else {
        return false;
    };
    let hints = |tools: &Value| {
        tools.as_object().is_some_and(|tools| {
            let mut tools = tools.iter();
            tools.all(|(name, how)| name.starts_with("mios_") && *how == json!({"eager": true}))
        })
    };
    if entry.get("tools").is_some_and(hints) {
        entry.remove("tools");
    }
    // The server was a script once.
    let command = entry.get("command").and_then(Value::as_str);
    if command.is_some_and(|c| c.starts_with('/') && c.ends_with("/python3"))
        && entry.get("args") == Some(&json!([SERVER]))
    {
        entry.insert("command".into(), SERVER.into());
        entry.insert("args".into(), json!([]));
    }
    list == json!({"mcpServers": {"mios-control": {"command": SERVER, "args": []}}})
}

/// The closing line, or an exit status (2: refused, 1: a file could not be read or written) and message.
fn run(root: &Path, check: bool) -> Result<String, (i32, String)> {
    let refuse = |message| (2, message);
    let failed = |message| (1, message);
    let root = &root
        .canonicalize()
        .map_err(|e| failed(format!("{}: {e}", root.display())))?;

    let system = input(&root.join(SYSTEM))?;
    let routing = routing_section(&system).map_err(refuse)?;
    let role = input(&root.join(ROLE))?;
    let mut outputs = render(without_hint(&role), routing);
    let mut roles = Vec::new();
    for path in markdown_files(&root.join(ROLE_DIR)) {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        roles.push((name.into_owned(), input(&path)?));
    }
    roles.sort();
    for (name, text) in render_roles(&roles, routing).map_err(refuse)? {
        // A role may take the workspace agent's own name; its file then wins.
        match outputs.iter_mut().find(|output| output.0 == name) {
            Some(output) => output.1 = text,
            None => outputs.push((name, text)),
        }
    }

    // A role projection whose source role was removed is stale.
    let mut stale = Vec::new();
    for path in markdown_files(&root.join(ROLE_TARGET)) {
        if !outputs.iter().any(|(name, _)| root.join(name) == path)
            && source(&path).map_err(failed)?.contains(ROLE_MARK)
        {
            stale.push(path);
        }
    }
    if let Some(path) = stale.first().filter(|_| check) {
        let path = path.strip_prefix(root).unwrap_or(path).display();
        return Err(refuse(format!(
            "stale projection without a source role: {path}"
        )));
    }

    // Every target is vetted before the first write.
    let mut outdated = Vec::new();
    let no_servers = NO_SERVERS.to_owned();
    for (name, text) in &outputs {
        let path = root.join(name);
        let mut below_root = path.ancestors().take_while(|p| p != root);
        if below_root.any(Path::is_symlink) {
            return Err(refuse(format!("refusing symlinked path: {name}")));
        }
        let existing = match path.is_file() {
            true => Some(source(&path).map_err(failed)?),
            false => None,
        };
        if existing.as_ref() == Some(text) {
            continue;
        }
        if check {
            return Err(refuse(format!("outdated asset: {name}")));
        }
        if existing.is_some_and(|old| !old.contains(MARK) && !old.contains(ROLE_MARK)) {
            return Err(refuse(format!(
                "refusing to overwrite an operator asset: {name}"
            )));
        }
        outdated.push((path, text));
    }
    // A tree with the roles alone has no server to declare.
    if root.join("usr/share/mios/mios.toml").exists() {
        let path = root.join(PLUGIN);
        let mut below_root = path.ancestors().take_while(|p| p != root);
        if below_root.any(Path::is_symlink) {
            return Err(refuse(format!("refusing symlinked path: {PLUGIN}")));
        }
        let existing = match path.exists() {
            true => Some(input(&path)?),
            false => None,
        };
        if existing.as_deref() != Some(NO_SERVERS) {
            if check {
                return Err(refuse(format!("outdated asset: {PLUGIN}")));
            }
            if existing.is_some_and(|old| !own_servers(&old)) {
                return Err(refuse(format!(
                    "refusing to overwrite an operator asset: {PLUGIN}"
                )));
            }
            outdated.push((path, &no_servers));
        }
    }
    let io = |path: &Path, e: std::io::Error| failed(format!("{}: {e}", path.display()));
    if !check {
        for path in &stale {
            fs::remove_file(path).map_err(|e| io(path, e))?;
        }
    }
    for (path, text) in outdated {
        path.parent()
            .map_or(Ok(()), fs::create_dir_all)
            .and_then(|()| fs::write(&path, text))
            .map_err(|e| io(&path, e))?;
    }
    let done = if check { "verified" } else { "projected" };
    Ok(format!("{} MiOS agent assets {done}", outputs.len()))
}

fn main(args: &[String]) -> i32 {
    let args = match Args::try_parse_from(std::iter::once(NAME).chain(args.iter().map(|a| &**a))) {
        Ok(args) => args,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    match run(&args.root.unwrap_or_else(support::root), args.check) {
        Ok(line) => {
            println!("{line}");
            0
        }
        Err((status, message)) => {
            if status == 2 {
                eprintln!("usage: {NAME} [-h] [--root ROOT] [--check]");
            }
            eprintln!("{NAME}: error: {message}");
            status
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROBE: &str = "---\nname: probe\naliases:\n  - p\nrole: Probe\ndescription: Probes \"é\".\n\
                         tools:\n  - view_file\n  - write_to_file\n---\n\n# probe\n\n\
                         Follow the MiOS workspace routing in `/usr/share/mios/ai/system.md`.\n\nEnd.\n";

    fn put(root: &Path, name: &str, text: &str) {
        let path = root.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let system = "# S\n\n## MiOS workspace routing\n\nRoute.\n\n## Next\n";
        put(dir.path(), SYSTEM, system);
        put(dir.path(), ROLE, "<!-- AI-hint: Role. -->\nBody.\n");
        put(dir.path(), ".agents/agents/probe.md", PROBE);
        dir
    }

    fn refused(root: &Path, check: bool, message: &str) {
        assert_eq!(run(root, check), Err((2, message.to_string())));
    }

    #[test]
    fn projects_then_verifies() {
        let dir = tree();
        let root = dir.path();
        refused(
            root,
            true,
            "outdated asset: .agents/agents/mios-workspace/agent.md",
        );
        put(
            root,
            ".claude/agents/gone.md",
            "Generated from .agents/agents/gone.md",
        );
        put(root, ".claude/agents/own.md", "Operator's own.\n");
        refused(
            root,
            true,
            "stale projection without a source role: .claude/agents/gone.md",
        );
        let lead = "---\nname: lead\nrole: Lead\ndescription: \u{1f}Leads\nmodel: big\ntools:\n  - invoke_subagent\n---\nLead.\n";
        put(root, ".agents/agents/lead.md", lead);
        assert_eq!(run(root, false).unwrap(), "12 MiOS agent assets projected");
        assert_eq!(run(root, true).unwrap(), "12 MiOS agent assets verified");
        for shim in [
            ".claude/agents/probe.md",
            ".codex/agents/mios-workspace.toml",
            ".gemini/agents/mios-workspace.md",
            ".opencode/agents/mios-workspace.md",
            ".opencode/commands/agent.md",
            ".vibe/agents/mios-workspace.toml",
        ] {
            assert!(root.join(shim).is_file(), "{shim}");
        }
        assert_eq!(
            fs::read_to_string(root.join(".claude/agents/lead.md")).unwrap(),
            "---\nname: \"lead\"\ndescription: \"Leads\"\nmodel: \"big\"\n---\n\
             <!-- Generated from .agents/agents/lead.md; do not edit. -->\n\nLead.\n"
        );
        assert!(!root.join(".claude/agents/gone.md").exists());
        assert!(root.join(".claude/agents/own.md").exists());
        assert_eq!(
            fs::read_to_string(root.join(".claude/agents/probe.md")).unwrap(),
            "---\nname: \"probe\"\ndescription: \"Probes \\\"é\\\".\"\nmodel: \"inherit\"\n---\n\
             <!-- Generated from .agents/agents/probe.md; do not edit. -->\n\n# probe\n\n\
             ## MiOS workspace routing\n\nRoute.\n\nEnd.\n"
        );
        let subagents = fs::read_to_string(root.join(SUBAGENTS)).unwrap();
        let entries = &serde_json::from_str::<Value>(&subagents).unwrap()["subagents"];
        assert_eq!(entries[0]["enable_write_tools"], false);
        assert_eq!(entries[0]["enable_subagent_tools"], true);
        let entry = &entries[1];
        assert_eq!(entry["aliases"], json!(["p"]));
        assert_eq!(entry["enable_write_tools"], true);
        assert_eq!(entry["enable_subagent_tools"], false);
    }

    /// Every shipped role reaches its CLI in a form that CLI can read.
    #[test]
    fn the_shipped_roles_are_projected() {
        let shipped = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../.."));
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let read = |root: &Path, name: &str| fs::read_to_string(root.join(name)).unwrap();
        let mut roles = markdown_files(&shipped.join(ROLE_DIR));
        assert!(!roles.is_empty());
        let count = 10 + roles.len();
        roles.extend([shipped.join(ROLE), shipped.join(SYSTEM)]);
        for path in &roles {
            let name = path.strip_prefix(shipped).unwrap().to_str().unwrap();
            put(root, name, &read(shipped, name));
        }
        let done = |word| Ok(format!("{count} MiOS agent assets {word}"));
        assert_eq!(run(root, false), done("projected"));
        assert_eq!(run(root, true), done("verified"));
        let agent = read(root, ".agents/agents/mios-workspace/agent.md");
        for part in [
            "name: \"mios-workspace\"",
            "subagent: true",
            "mainAgent: true",
            "# MiOS Workspace agent",
            "## Worker role",
            "## Head role (only when explicitly assigned)",
            ROUTING_HEADING,
        ] {
            assert!(agent.contains(part), "{part}");
        }
        let table = |cli: &str| -> toml::Table {
            let name = format!(".{cli}/agents/mios-workspace.toml");
            read(root, &name).parse().unwrap()
        };
        assert_eq!(table("codex")["name"].as_str(), Some("mios-workspace"));
        let vibe = table("vibe");
        assert!(!vibe.contains_key("name"));
        assert_eq!(vibe["display_name"].as_str(), Some("MiOS Workspace"));
    }

    #[test]
    fn refuses_changed_and_operator_files() {
        let dir = tree();
        let root = dir.path();
        run(root, false).unwrap();
        let path = root.join(SUBAGENTS);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace('\n', "\r\n")).unwrap();
        run(root, true).unwrap();
        fs::write(&path, text + "\n").unwrap();
        refused(root, true, "outdated asset: .agents/subagents.json");
        fs::write(&path, "{}").unwrap();
        refused(
            root,
            false,
            "refusing to overwrite an operator asset: .agents/subagents.json",
        );
    }

    #[test]
    fn the_plugin_starts_no_server_of_its_own() {
        let dir = tree();
        let root = dir.path();
        run(root, false).unwrap();
        assert!(!root.join(PLUGIN).exists(), "a tree with the roles alone");
        put(root, "usr/share/mios/mios.toml", "");
        refused(root, true, &format!("outdated asset: {PLUGIN}"));
        let list = |entry: Value| json!({"mcpServers": {"mios-control": entry}}).to_string();
        let server = "/usr/libexec/mios/mios-mcp-server";
        let python = json!({"command": "/usr/lib/mios/mcp/.venv/bin/python3", "args": [server]});
        let mut hinted = python.clone();
        hinted["tools"] = json!({"mios_agent_list": {"eager": true}});
        for own in [
            json!({"command": server, "args": []}),
            python.clone(),
            hinted.clone(),
        ] {
            put(root, PLUGIN, &list(own));
            run(root, false).unwrap();
            assert_eq!(fs::read_to_string(root.join(PLUGIN)).unwrap(), NO_SERVERS);
            run(root, true).unwrap();
        }
        hinted["tools"] = json!({"mios_agent_list": {"eager": false}});
        let mut denied = python.clone();
        denied["deny"] = json!(["x"]);
        let two = json!({"mcpServers": {"mios-control": python, "own": {}}}).to_string();
        for text in [list(hinted), list(denied), two, "x".into()] {
            put(root, PLUGIN, &text);
            refused(
                root,
                false,
                &format!("refusing to overwrite an operator asset: {PLUGIN}"),
            );
            assert_eq!(fs::read_to_string(root.join(PLUGIN)).unwrap(), text);
        }
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlinked_directory() {
        let dir = tree();
        fs::create_dir(dir.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink("elsewhere", dir.path().join(".vibe")).unwrap();
        let message = "refusing symlinked path: .vibe/agents/mios-workspace.toml";
        refused(dir.path(), false, message);
        // Nothing was written before the refusal.
        assert!(!dir.path().join(SUBAGENTS).exists());
    }

    #[test]
    fn broken_sources_are_named() {
        for (from, to, message) in [
            ("---\nname", "name", "missing YAML frontmatter"),
            ("\n---\n", "\n", "unterminated YAML frontmatter"),
            ("role:", "mode:", "unexpected or repeated key 'mode'"),
            (
                "role: Probe",
                "role: Probe\n  - x: y",
                "unparseable frontmatter line '  - x: y'",
            ),
            (
                "role: Probe",
                "role:",
                "frontmatter needs a non-empty 'role'",
            ),
            ("aliases:\n  - p", "aliases: p", "'aliases' must be a list"),
            (
                "name: probe",
                "name: other",
                "name 'other' must match the file name",
            ),
        ] {
            let dir = tree();
            put(
                dir.path(),
                ".agents/agents/probe.md",
                &PROBE.replacen(from, to, 1),
            );
            let message = format!(".agents/agents/probe.md: {message}");
            refused(dir.path(), true, &message);
        }
        let dir = tree();
        fs::write(dir.path().join(".agents/agents/probe.md"), b"\xff").unwrap();
        assert_eq!(run(dir.path(), true).unwrap_err().0, 2);
        fs::remove_file(dir.path().join(ROLE)).unwrap();
        assert_eq!(run(dir.path(), true).unwrap_err().0, 1);
        let dir = tree();
        put(dir.path(), SYSTEM, "# S\n");
        refused(
            dir.path(),
            true,
            "usr/share/mios/ai/system.md has no '## MiOS workspace routing' section",
        );
    }
}
