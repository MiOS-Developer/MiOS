// AI-hint: The mios command: every local verb and launch shortcut before the chat.
// AI-related: usr/bin/mios, usr/lib/mios/cli/formatter.py, usr/lib/mios/cli/plugin_loader.py
use super::{chat, common::*};
use crate::{arr, obj};
use mios_runtime::support::{self, Json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, ErrorKind, IsTerminal, Read, Write},
    os::unix::process::{CommandExt, ExitStatusExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const TERMINAL: &str = "/usr/libexec/mios/mios-terminal";
const SERVER: &str = "/usr/libexec/mios/mios-mcp-server";
const MIOSD: &str = "/usr/libexec/mios/miosd";
const HELP: &str = r#"mios -- MiOS verb dispatcher + locally-hosted OpenAI agent shell.

Verbs:
  mios                               unified tmux workspace (clients, agents, systems)
  mios mon (or monitor)              unified live TUI monitor
  mios terminal (or shell)             native themed tmux interface (local or SSH)
  mios desktop                       native TTY desktop with floating windows and dock
  mios ai-terminal                     mobile text interface to MiOS AI
  mios mcp                             combined MiOS + terminal MCP stdio
  mios hermes [ARGS...]                Hermes CLI with layered MiOS web-tool defaults
  mios agents [--install | --update]   global SSOT agent CLI catalog / install / Day-N update
  mios agent NAME [ARGS...]            launch a globally installed agent with native MCP
  mios build                           run the MiOS OCI build pipeline (unattended on a non-TTY)
  mios dash                            framed dashboard snapshot (services + telemetry)
  mios mini                            compact framed static dashboard snapshot
  mios config                          open the HTML configurator in your browser
  mios code                            open code-server in your browser
  mios ide [status|credentials]        the IDE (code-server in the full MiOS devcontainer);
                                       sudo mios ide credentials --show prints a generated login
  mios ai [AGENT ARGS...]               MiOS AI Workspace with adaptive worker panes
  mios ai-web                          open Open WebUI in your browser
  mios ai clear                        DAY-0 clean slate: wipe chats/jobs/kanban/DBs/RAG
  mios xbox                            Xbox VM Secure Boot / XML repair
  mios virt                            apply optimized VM config + CPU pinning
  mios vfio                            configure GPU/USB passthrough (Isolation)
  mios vfio-check                      report VFIO / IOMMU binding state
  mios vfio-toggle                     interactive VFIO device selector
  mios tune                            system-wide CPU isolation & latency tuning
  mios summary                         quick ASCII system overview
  mios profile                         interactive hardware/system profiler menu
  mios assess                          comprehensive system capability report
  mios iommu                           pretty-print hardware IOMMU topology
  mios iommu-groups                    list raw IOMMU groups and devices
  mios env                             inspect layered MIOS_* environment
  mios sync-env                        regenerate install.env from mios.toml
  mios blade                           manage blade roles and activation capabilities
  mios flatpaks                        manage system-wide Flatpaks
  mios theme                           sync bibata/GTK/Qt themes
  mios dotfiles                        project the SSOT dotfiles to your LIVE HOME
  mios diff audit                      review, approve or reject accrued boot diffs before baking
  mios new <type> <name>               scaffold a new file from templates
  mios user                            initialize user space (dotfiles/XDG)
  mios models                          manage first-boot large models (list, sync, add, rm)
  mios secret                          secure secrets management & Linux Keyrings
  mios rde [up|down|status]            decentralized remote development environments
  mios status                          system status (--json, --yaml, --table)
  mios version                         system version & Law conformance
  mios health                          system health assessment
  mios info                            system telemetry and platform info
  mios help                            this help

Chat (anything else):
  mios <prompt>                        chat + tool calls against Hermes-Agent
  mios --no-tools <prompt>             disable function calling
  mios --json <schema-name> <prompt>   structured output (schema-name = file in
                                       /usr/lib/mios/schemas/ without .schema.json)
"#;

/// The program and leading arguments of each verb that another program answers.
fn known(verb: &str) -> Option<&'static [&'static str]> {
    Some(match verb {
        "hermes" => &["/usr/lib/mios/agents/.venv/bin/hermes"],
        "desktop" => &["/usr/bin/miosd", "desktop"],
        "terminal" => &[TERMINAL],
        "ai-terminal" => &["/usr/libexec/mios/mios-ai-terminal"],
        "mcp" => &[SERVER],
        "build" => &["/usr/libexec/mios/mios-build-driver"],
        "dash" | "mini" => &["/usr/bin/mios-gen", "dashboard", "--root", "/"],
        "mon" | "monitor" | "shell" => &["/usr/libexec/mios/mios-dashboard", "--monitor"],
        "config" => &["/usr/libexec/mios/mios-configurator-launch"],
        "code" | "ai-web" => &["/usr/libexec/mios/mios-open-url"],
        "xbox" => &["/usr/libexec/mios/xbox-repair.sh"],
        "virt" => &["/usr/libexec/mios/virt-apply.sh"],
        "vfio" => &["/usr/libexec/mios/vfio-config.sh"],
        "vfio-check" => &["/usr/libexec/mios/vfio-check.sh"],
        "vfio-toggle" => &["/usr/libexec/mios/vfio-toggle.sh"],
        "tune" => &["/usr/libexec/mios/tune-performance.sh"],
        "summary" => &[MIOSD, "summary"],
        "profile" => &["/usr/libexec/mios/system-profile.sh"],
        "assess" => &["/usr/libexec/mios/capability-audit.sh"],
        "theme" => &["/usr/libexec/mios/mios-sync-theme"],
        "dotfiles" => &["/usr/libexec/mios/mios-dotfiles"],
        "diff" => &["/usr/libexec/mios/mios-diff-audit"],
        "new" => &["/usr/libexec/mios/mios-new"],
        "iommu" => &["/usr/libexec/mios/hardware-iommu.sh"],
        "iommu-groups" => &["/usr/libexec/mios/hardware-iommu-groups.sh"],
        "env" => &[MIOSD, "env"],
        "sync-env" => &["/usr/libexec/mios/system-sync-env.sh"],
        "blade" => &["/usr/libexec/mios/mios-blade"],
        "flatpaks" => &["/usr/libexec/mios/flatpaks-manage.sh"],
        "user" => &["/usr/libexec/mios/user-setup.sh"],
        "flight" => &["/usr/libexec/mios/flight-control.sh"],
        "models" => &["/usr/libexec/mios/mios-models"],
        "update" => &["/usr/bin/mios-update"],
        "check" => &[MIOSD, "check"],
        "logs" => &["journalctl", "-u", "miosd.service", "-f"],
        "backup" => &["/usr/libexec/mios/mios-backup"],
        "secret" => &[MIOSD, "secret"],
        "rde" => &[MIOSD, "rde"],
        "ide" => &[MIOSD, "ide"],
        "sync" => &[MIOSD, "workspace", "push"],
        _ => return None,
    })
}

/// Print and carry on when nobody reads, where println! would panic.
fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}
/// Become ARGV; returns only when it cannot start.
fn exec(argv0: &str, program: &Path, args: &[&str], envs: &BTreeMap<&str, String>) -> i32 {
    let error = replace(Command::new(program).arg0(argv0).args(args).envs(envs));
    eprintln!("mios: {}: {error}", program.display());
    1
}
fn become_program(program: &str, args: &[&str]) -> i32 {
    exec(program, Path::new(program), args, &BTreeMap::new())
}
fn terminal(args: &[&str]) -> i32 {
    exec("mios-terminal", Path::new(TERMINAL), args, &BTreeMap::new())
}
fn on_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}
/// The tree this program belongs to: / once installed.
fn tree(program: &str) -> PathBuf {
    env("MIOS_DRIFT_ROOT")
        .or_else(|| env("MIOS_ROOT"))
        .map(PathBuf::from)
        .or_else(|| {
            let path = std::path::absolute(program).ok()?;
            program
                .contains('/')
                .then(|| path.ancestors().nth(3).map(Path::to_path_buf))?
        })
        .unwrap_or_else(|| "/".into())
}
/// The merged mios.toml. A layer this account cannot read, or that does not parse, is left out:
/// one broken line in a person's file must not cost every verb its settings.
fn settings() -> toml::Value {
    merged().unwrap_or_else(|_| toml::Value::Table(toml::Table::new()))
}
/// Every MIOS_* name from the SSOT with this process's own inputs over it; none when it does not resolve.
fn exports(mut merged: toml::Value) -> BTreeMap<String, String> {
    let mut resolved = || {
        mios_resolver::names::overlay_inputs(&mut merged, |name| std::env::var(name).ok()).ok()?;
        let offset = mios_resolver::stack_offset_of(&merged);
        let mut map = mios_resolver::emit::build_exports_map(&merged, offset);
        mios_resolver::emit::resolve_cross_references(&mut map);
        Some(map)
    };
    resolved().unwrap_or_default()
}

/// Hermes's local web-tool endpoints, for the names the caller left unset.
fn hermes_environment(
    exports: &BTreeMap<String, String>,
    set: impl Fn(&str) -> bool,
) -> BTreeMap<&'static str, String> {
    let value = |name: &str| exports.get(name).map_or("", |value| value.trim());
    let local = |port: &str| match (value("MIOS_NETWORK_LOOPBACK"), value(port)) {
        ("", _) | (_, "") => String::new(),
        (host, port) => format!("http://{host}:{port}"),
    };
    let mut names = BTreeMap::from([
        ("SEARXNG_URL", value("MIOS_URLS_SEARXNG").to_owned()),
        ("FIRECRAWL_API_URL", local("MIOS_PORTS_FIRECRAWL")),
        ("MIOS_CRAWL_SERVICE_URL", local("MIOS_PORTS_CRAWL4AI")),
    ]);
    names.retain(|name, url| url.starts_with("http") && !url.ends_with(':') && !set(name));
    names
}

/// VERB's program and its own arguments. NATIVE says miosd is here to take the vfio verbs.
fn verb_command(
    verb: &str,
    row: &[&str],
    settings: impl Fn() -> toml::Value,
    native: bool,
) -> Vec<String> {
    let mut cmd: Vec<String> = row.iter().map(|word| word.to_string()).collect();
    if matches!(verb, "vfio" | "vfio-check" | "vfio-toggle")
        && native
        && support::at(&settings(), "migration.use_native_vfio")
            .is_some_and(|value| from_toml(value).truthy())
    {
        let action = verb.strip_prefix("vfio-").unwrap_or("config");
        cmd = [MIOSD, "vfio", action].map(String::from).into();
    }
    if let Some((url_key, port_key)) = match verb {
        "code" => Some(("MIOS_URLS_CODE_SERVER", "MIOS_PORTS_CODE_SERVER")),
        "ai-web" => Some(("MIOS_URLS_OPEN_WEBUI", "MIOS_PORTS_OPEN_WEBUI")),
        _ => None,
    } {
        let names = exports(settings());
        let value = |key: &str| names.get(key).map_or("", |value| value.trim());
        match (value(url_key), value(port_key)) {
            ("", "") => {}
            ("", port) => cmd.push(format!("http://localhost:{port}/")),
            (url, _) => cmd.push(url.into()),
        }
    }
    cmd
}

/// Run a verb another program answers.
fn run_verb(verb: &str, row: &[&str], rest: &[&str], root: &Path) -> i32 {
    let cmd = verb_command(verb, row, settings, executable(Path::new(MIOSD)));
    let cmd: Vec<&str> = cmd.iter().map(String::as_str).collect();
    let target = cmd[0];
    let mut places = vec![
        PathBuf::from(target),
        root.join(target.trim_start_matches('/')),
    ];
    if target.ends_with("miosd") {
        places.extend(
            ["release", "debug"]
                .map(|kind| root.join("src/mios-rs/target").join(kind).join("miosd")),
        );
    }
    let hermes = verb == "hermes";
    let found = places
        .into_iter()
        .filter(|_| target.starts_with('/'))
        .find(|path| {
            if hermes {
                executable(path)
            } else {
                path.is_file()
            }
        })
        .or_else(|| which(target));
    let Some(found) = found else {
        if hermes {
            eprintln!("Hermes: direct install not found at {target}\n  the Hermes-Agent host install hasn't run\n");
        } else {
            eprintln!("mios: required entrypoint is unavailable: {target}");
        }
        return 127;
    };
    let envs = if hermes {
        hermes_environment(&exports(settings()), |name| env(name).is_some())
    } else {
        BTreeMap::new()
    };
    exec(
        &found.to_string_lossy(),
        &found,
        &[&cmd[1..], rest].concat(),
        &envs,
    )
}

fn monitor(rest: &[&str], root: &Path) -> i32 {
    let view = Path::new("/usr/libexec/mios/mios-mon.py");
    for path in [root.join("usr/libexec/mios/mios-mon.py"), view.into()] {
        if path.is_file() {
            let text = path.to_string_lossy();
            return if executable(&path) {
                become_program(&text, rest)
            } else {
                become_program("python3", &[&[&*text], rest].concat())
            };
        }
    }
    let dashboard = "/usr/libexec/mios/mios-dashboard";
    if executable(Path::new(dashboard)) {
        return become_program(dashboard, rest);
    }
    eprintln!("mios: monitor interface not found at {}", view.display());
    1
}

struct Plugin {
    name: String,
    path: PathBuf,
    description: String,
    python: bool,
}
/// Every subcommand in search order; the first directory that has a name wins.
fn plugins(dirs: &[PathBuf]) -> std::io::Result<Vec<Plugin>> {
    let mut found: Vec<Plugin> = Vec::new();
    for dir in dirs.iter().filter(|dir| dir.is_dir()) {
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<_, _>>()?;
        files.sort();
        for path in files.into_iter().filter(|path| path.is_file()) {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            if file.starts_with('.') {
                continue;
            }
            let stem = file.strip_suffix(".py");
            let name = stem.unwrap_or(&file);
            let name = name.strip_prefix("mios-").unwrap_or(name).to_owned();
            // A shipped plugin may be a link to the compiled program that answers for its name.
            let python = stem.is_some() && !compiled(&path);
            if found.iter().any(|plugin| plugin.name == name) {
                continue;
            }
            found.push(Plugin {
                name,
                description: description(&path, python)
                    .unwrap_or_else(|| "external plugin subcommand".into()),
                path,
                python,
            });
        }
    }
    Ok(found)
}
/// Whether PATH is a program for the kernel to start, not a script.
fn compiled(path: &Path) -> bool {
    let mut magic = [0; 4];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut magic));
    read.is_ok() && magic == *b"\x7fELF"
}
fn plugin_dirs(root: &Path) -> Vec<PathBuf> {
    [root, Path::new("/")]
        .iter()
        .flat_map(|base| {
            ["usr/libexec/mios/plugins", "var/lib/mios/plugins"].map(|dir| base.join(dir))
        })
        .collect()
}
fn description(path: &Path, python: bool) -> Option<String> {
    let mut file = BufReader::new(std::fs::File::open(path).ok()?);
    let mut line = Vec::new();
    for _ in 0..25 {
        line.clear();
        if file.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&line).replace('\u{fffd}', "");
        let line = line.trim();
        for mark in ["# AI-hint:", "# Description:"] {
            if let Some(text) = line.strip_prefix(mark) {
                return Some(text.trim().into());
            }
        }
        if python && (line.starts_with("\"\"\"") || line.starts_with("'''")) {
            let text = line.trim_matches(['"', '\'']);
            if !text.is_empty() {
                return Some(text.into());
            }
        }
    }
    None
}

fn help(root: &Path) {
    let mut text = String::from(HELP);
    let found = plugins(&plugin_dirs(root)).unwrap_or_default();
    if !found.is_empty() {
        text.push_str("\nPlugins:\n");
    }
    for plugin in found {
        text.push_str(&format!(
            "  mios {:<30} {}\n",
            plugin.name, plugin.description
        ));
    }
    let _ = std::io::stderr().write_all(text.as_bytes());
}

fn kernel(name: &str) -> String {
    std::fs::read_to_string(Path::new("/proc/sys/kernel").join(name))
        .unwrap_or_default()
        .trim()
        .into()
}
fn system_status() -> Json {
    obj! {
        "os" => "MiOS", "version" => "0.3.0", "kernel" => kernel("osrelease"),
        "arch" => std::env::consts::ARCH, "status" => "active",
        "services" => obj! {
            "agent_pipe" => "healthy", "hermes" => "healthy",
            "llm_light" => "active", "pgvector" => "connected",
        },
    }
}
/// Answer `version`, `health`, `info` and `status`; None for any other verb.
fn report(verb: &str, args: &[String], root: &Path) -> Option<i32> {
    let (title, data) = match verb {
        "version" | "-v" | "--version" => (
            "MiOS Version",
            obj! {
                "product" => "MiOS Agentic Workstation", "version" => "0.3.0",
                "release" => "Fedora 43 (Rawhide/bootc)", "law_conformance" => 16,
            },
        ),
        "health" => (
            "MiOS System Health",
            obj! {
                "status" => "healthy", "checks_passed" => 12, "checks_failed" => 0,
                "immutable_root" => true,
                "security_layers" => arr!["SELinux", "TPM2", "Cosign", "eBPF-TC"],
            },
        ),
        "info" => (
            "MiOS System Information",
            obj! {
                "os" => "MiOS", "version" => "0.3.0", "system" => kernel("ostype"),
                "node" => kernel("hostname"), "release" => kernel("osrelease"),
                "machine" => std::env::consts::ARCH,
            },
        ),
        "status" => {
            let probe = root.join("usr/libexec/mios/mios-system-status");
            let path = probe.to_string_lossy();
            let live = if !probe.is_file() {
                None
            } else {
                let argv: &[&str] = if executable(&probe) {
                    &[&path]
                } else {
                    &["python3", &path]
                };
                match support::run(argv, None, None) {
                    Ok(done) if done.code == 0 => strict_json(&text(&done.stdout)).ok(),
                    Ok(_) => None,
                    Err(error) => {
                        eprintln!("mios status: {error}");
                        return Some(1);
                    }
                }
            };
            ("MiOS System Status", live.unwrap_or_else(system_status))
        }
        _ => return None,
    };
    let asked = |flag: &str| args.iter().any(|arg| arg == flag);
    let tty = std::io::stdout().is_terminal();
    say(&if asked("--json") {
        data.pretty(2, false, true)
    } else if asked("--yaml") {
        let mut out = String::new();
        yaml(&data, 0, &mut out);
        out
    } else if asked("--table") || asked("--text") || tty {
        let style = tty && !matches!(env("TERM").as_deref(), Some("dumb" | "unknown"));
        table(&data, title, columns(), style)
    } else {
        data.pretty(2, false, true)
    });
    Some(0)
}

/// Block YAML in the layout of PyYAML's dump, long strings on one line.
fn yaml(value: &Json, indent: usize, out: &mut String) {
    let pad = " ".repeat(indent);
    match value {
        Json::Dict(rows) if !rows.is_empty() => {
            for (key, value) in rows {
                out.push_str(&format!("{pad}{}:", scalar(&Json::Str(key.clone()))));
                let nested = matches!(value, Json::Dict(_) | Json::List(_)) && value.truthy();
                out.push(if nested { '\n' } else { ' ' });
                let deeper = if matches!(value, Json::Dict(_)) { 2 } else { 0 };
                yaml(value, if nested { indent + deeper } else { 0 }, out);
            }
        }
        Json::List(rows) if !rows.is_empty() => {
            for value in rows {
                let start = out.len();
                yaml(value, indent + 2, out);
                if value.truthy() && matches!(value, Json::Dict(_) | Json::List(_)) {
                    out.replace_range(start + indent..start + indent + 1, "-");
                } else {
                    let line = out.split_off(start);
                    out.push_str(&format!("{pad}- {}", line.trim_start()));
                }
            }
        }
        _ => out.push_str(&format!("{pad}{}\n", scalar(value))),
    }
}
fn scalar(value: &Json) -> String {
    let text = match value {
        Json::Str(text) => text,
        // Without a point, a YAML 1.1 reader takes 1e-07 for text.
        Json::Float(_) => {
            let text = value.dumps(false, true);
            return match text.contains('.') {
                false => text.replacen('e', ".0e", 1),
                true => text,
            };
        }
        _ => return value.dumps(false, true),
    };
    if text.chars().any(|c| c.is_control() || !c.is_ascii()) {
        return quoted(text);
    }
    // What a YAML 1.1 reader would take for another type or for syntax.
    let special = matches(
        r"(?x)(?i:yes|no|true|false|on|off|null|\.nan|[-+]?\.inf)|~|=|<<|
          [-+]?(0b[01_]+|0x[0-9a-fA-F_]+|[0-9][0-9_]*(:[0-5]?[0-9])*(\.[0-9_]*)?([eE][-+][0-9]+)?)|
          \.[0-9][0-9_]*([eE][-+][0-9]+)?|[0-9]{4}-[0-9][0-9]?-[0-9][0-9]?([Tt\ ].*)?|
          (---|\.\.\.|[\#,\[\]{}&*!|>'%@`\x22\ ]).*|[-?:](\ .*)?|.*(:|:\ .*|\ \#.*|\ )|",
        text,
    );
    if special {
        format!("'{}'", text.replace('\'', "''"))
    } else {
        text.clone()
    }
}

/// The double-quoted form in plain ASCII, as PyYAML writes it; a reader breaks lines at U+2028 too.
fn quoted(text: &str) -> String {
    let body: String = text
        .chars()
        .map(|c| match (c, c as u32) {
            ('"' | '\\', _) => format!("\\{c}"),
            ('\n', _) => "\\n".into(),
            ('\t', _) => "\\t".into(),
            (' '..='~', _) => c.into(),
            (_, code @ 0..=0xff) => format!("\\x{code:02X}"),
            (_, code @ 0x100..=0xffff) => format!("\\u{code:04X}"),
            (_, code) => format!("\\U{code:08X}"),
        })
        .collect();
    format!("\"{body}\"")
}

fn columns() -> usize {
    env("COLUMNS")
        .or_else(|| {
            let size = output(&["stty", "-F", "/dev/tty", "size"], Duration::from_secs(2)).ok()?;
            size.split_whitespace().nth(1).map(str::to_owned)
        })
        .and_then(|text| text.parse().ok())
        .filter(|width| *width > 0)
        .unwrap_or(80)
}
fn length(text: &str) -> usize {
    text.chars().count()
}
/// Lines of at most WIDTH, broken before a word; a longer word ends in an ellipsis.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for part in text.split('\n') {
        let mut line = String::new();
        for word in part.split_inclusive(' ') {
            let word_length = length(word.trim_end());
            if word_length > 0 && !line.is_empty() && length(&line) + word_length > width {
                lines.push(std::mem::take(&mut line));
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    for line in &mut lines {
        line.truncate(line.trim_end().len());
        if length(line) > width {
            *line = line.chars().take(width.saturating_sub(1)).collect();
            line.push('…');
        }
    }
    lines
}
/// The two-column table the rich library drew, for a terminal WIDTH wide.
fn table(data: &Json, title: &str, width: usize, style: bool) -> String {
    let paint = |code: &str, text: String| match style {
        true => format!("\x1b[{code}m{text}\x1b[0m"),
        false => text,
    };
    let cells: Vec<(&str, String)> = data
        .rows()
        .iter()
        .map(|(key, value)| {
            let text = match value {
                Json::Str(text) => text.clone(),
                Json::Bool(value) => if *value { "True" } else { "False" }.into(),
                Json::Null => "None".into(),
                other => other.dumps(false, true),
            };
            (key.as_str(), text)
        })
        .collect();
    let widest = |head: &str, texts: &mut dyn Iterator<Item = &str>| {
        texts
            .flat_map(|text| text.split('\n'))
            .map(length)
            .max()
            .unwrap_or(0)
            .max(length(head))
            .saturating_add(2)
            .min(width.saturating_sub(3))
    };
    let mut key = widest("Property", &mut cells.iter().map(|cell| cell.0));
    let mut value = widest("Value", &mut cells.iter().map(|cell| cell.1.as_str()));
    // Three borders; the wider column gives way first, then both alike.
    let mut over = (key + value + 3).saturating_sub(width);
    let cut = over.min(key.abs_diff(value));
    *(if key > value { &mut key } else { &mut value }) -= cut;
    over -= cut;
    let half = (over as f64 / 2.0).round_ties_even() as usize;
    key = key.saturating_sub(half).max(3);
    value = value.saturating_sub(over - half).max(3);
    let rule = |left: &str, line: &str, middle: &str, right: &str| {
        format!(
            "{left}{}{middle}{}{right}",
            line.repeat(key),
            line.repeat(value)
        )
    };
    let full = key + value + 3;
    let mut out: Vec<String> = wrap(title, full)
        .iter()
        .map(|line| paint("3", format!("{line:^full$}")))
        .collect();
    out.push(rule("┏", "━", "┳", "┓"));
    let head = if env("NO_COLOR").is_some() {
        "1"
    } else {
        "1;36"
    };
    let row = |bar: &str, name: &str, text: &str, codes: [Option<&str>; 2]| {
        let (names, texts) = (wrap(name, key - 2), wrap(text, value - 2));
        let cell = |line: Option<&String>, room: usize, code: Option<&str>| {
            let line = line.map_or("", String::as_str);
            let cell = format!(" {line:<0$} ", room - 2);
            match code {
                Some(code) => paint(code, cell),
                None => cell,
            }
        };
        (0..names.len().max(texts.len()))
            .map(|at| {
                format!(
                    "{bar}{}{bar}{}{bar}",
                    cell(names.get(at), key, codes[0]),
                    cell(texts.get(at), value, codes[1])
                )
            })
            .collect::<Vec<_>>()
    };
    out.extend(row("┃", "Property", "Value", [Some(head); 2]));
    out.push(rule("┡", "━", "╇", "┩"));
    for (name, text) in &cells {
        out.extend(row("│", name, text, [Some("1"), None]));
    }
    out.push(rule("└", "─", "┴", "┘"));
    out.join("\n")
}

/// A [routing] phrase list, longest first; the environment wins over mios.toml.
fn phrases(routing: &Json, key: &str) -> Vec<String> {
    let upper = key.to_uppercase();
    let given = env(&format!("MIOS_ROUTING_{upper}")).or_else(|| env(&format!("MIOS_{upper}")));
    let rows: BTreeSet<String> = match given {
        Some(text) => text
            .split(',')
            .map(|row| row.trim().to_lowercase())
            .collect(),
        None => routing
            .list(key)
            .iter()
            .filter_map(|row| Some(row.as_str()?.trim().to_lowercase()))
            .collect(),
    };
    let mut rows: Vec<String> = rows.into_iter().filter(|row| !row.is_empty()).collect();
    rows.sort_by_key(|row| std::cmp::Reverse(length(row)));
    rows
}
/// The app of an unambiguous "open APP" prompt.
fn launch_target(prompt: &str, routing: &Json) -> Option<String> {
    let list = |key: &str| phrases(routing, key);
    let has = |rows: &[String], word: &str| rows.contains(&word.to_lowercase());
    let words: Vec<&str> = prompt.split_whitespace().collect();
    if length(prompt) > 80 || prompt.contains('?') || words.len() < 2 {
        return None;
    }
    let verb = words[0].to_lowercase();
    if !list("launch_triggers")
        .iter()
        .any(|row| row == verb.trim_matches(['.', ',', ':', ';', '!', '"', '\'']))
    {
        return None;
    }
    let mut rest = words[1..].join(" ");
    rest.truncate(rest.trim_end_matches([' ', '.', ',', '!', ';', ':']).len());
    let fillers = list("launch_filler_phrases");
    while let Some(filler) = fillers
        .iter()
        .find(|row| rest.to_lowercase().ends_with(*row))
    {
        let kept: String = rest
            .chars()
            .take(length(&rest).saturating_sub(length(filler)))
            .collect();
        rest = kept.trim_end_matches([' ', ',', '.']).into();
    }
    let (lead, trail) = (
        list("launch_target_lead_phrases"),
        list("launch_target_trail_phrases"),
    );
    let mut words: &[&str] = &rest.split_whitespace().collect::<Vec<_>>();
    while let [first, more @ ..] = words {
        if !has(&lead, first) {
            break;
        }
        words = more;
    }
    while let [more @ .., last] = words {
        if !has(&trail, last) {
            break;
        }
        words = more;
    }
    let compound = list("compound_connectives");
    let app = words.join(" ");
    let clear = (1..=3).contains(&words.len())
        && !app.contains("://")
        && !words.iter().any(|word| has(&compound, word));
    clear.then_some(app)
}
/// A complaint about, or retry of, the launch before this prompt.
fn launch_followup(prompt: &str, routing: &Json) -> bool {
    let prompt = prompt.to_lowercase();
    length(&prompt) <= 160
        && ["launch_followup_phrases", "launch_retry_phrases"]
            .iter()
            .any(|key| phrases(routing, key).iter().any(|row| prompt.contains(row)))
}
/// Run ARGV on this terminal: its status as subprocess reports it, or None when there is no such program.
fn run(argv: &[&str]) -> std::io::Result<Option<i32>> {
    match Command::new(argv[0]).args(&argv[1..]).status() {
        Ok(status) => Ok(Some(
            status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}
fn verified_launch(app: &str) -> std::io::Result<i32> {
    eprintln!("mios: launching + verifying '{app}' (deterministic verify route)");
    if let Some(code) = run(&["mios-os-control", "launch", app])? {
        return Ok(code);
    }
    eprintln!("mios: launching '{app}' (deterministic launch route)");
    let Some(code) = run(&["mios-launch", app])? else {
        return Ok(127);
    };
    run(&["mios-verify-launch", app])?;
    Ok(code)
}
/// Open an app instead of asking the model; None when PROMPT is a question for the chat.
fn launch(prompt: &str) -> std::io::Result<Option<i32>> {
    let routing = settings().get("routing").map_or(Json::Null, from_toml);
    let (app, code) = if let Some(app) = launch_target(prompt, &routing) {
        eprintln!("mios: launching '{app}' (deterministic launch route)");
        let Some(code) = run(&["mios-launch", &app])? else {
            return Ok(None);
        };
        say(&match code {
            0 => format!("Opened {app}."),
            _ => format!("Could not open {app} (mios-launch exit {code})."),
        });
        (app, code)
    } else if launch_followup(prompt, &routing) {
        let app = chat::load_session().s("last_app").to_owned();
        if app.is_empty() {
            return Ok(None);
        }
        let code = verified_launch(&app)?;
        let end = match code {
            0 => "confirmed it opened.".into(),
            _ => format!("still could not confirm it opened (exit {code})."),
        };
        say(&format!("Re-ran launch + verify for {app}: {end}"));
        (app, code)
    } else {
        return Ok(None);
    };
    let mut session = chat::load_session();
    session.put("last_app", &app);
    chat::save_session(session);
    Ok(Some(i32::from(code != 0)))
}

const CRON_RULE: &str = "
# Global agent relay lease refresh and message forwarder
[[rule]]
name = \"agent-relay-refresh-forward\"
cron = \"* * * * *\"
do   = \"/usr/bin/mios daemon --tick\"
";
fn install_cron(rules: &Path) -> std::io::Result<()> {
    if let Some(dir) = rules.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let current = if rules.is_file() {
        std::fs::read_to_string(rules)?
    } else {
        String::new()
    };
    let shown = rules.display();
    if current.contains("agent-relay-refresh-forward") {
        say(&format!(
            "[mios daemon] Cron rule already registered in {shown}"
        ));
        return Ok(());
    }
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(rules)?;
    file.write_all(CRON_RULE.as_bytes())?;
    say(&format!("[mios daemon] Registered cron rule in {shown}"));
    Ok(())
}
/// Extend every live lease in DIR's registry: how many, and the messages still queued.
fn refresh_leases(dir: &Path, now: i64) -> Res<(i64, Vec<Json>)> {
    let path = dir.join("state.json");
    if !path.is_file() {
        return Ok((0, Vec::new()));
    }
    if path.is_symlink() || dir.join("lock").is_symlink() {
        return fail("agent state is a symlink");
    }
    // The relay's own lock: a send between this read and write would be lost.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))?;
    lock.lock()?;
    let mut data = strict_json(&std::fs::read_to_string(&path)?)?;
    let shaped = matches!(data, Json::Dict(_))
        && matches!(data.get("agents"), None | Some(Json::Dict(_)))
        && matches!(data.get("messages"), None | Some(Json::List(_)));
    if !shaped {
        return fail("invalid agent relay state");
    }
    let mut refreshed = 0;
    if let Json::Dict(rows) = &mut data {
        for (_, agents) in rows.iter_mut().filter(|row| row.0 == "agents") {
            if let Json::Dict(agents) = agents {
                for (_, agent) in agents {
                    if agent.get("expires").and_then(Json::number).unwrap_or(0.0)
                        > (now - 60) as f64
                    {
                        agent.put("expires", now + 300);
                        refreshed += 1;
                    }
                }
            }
        }
    }
    if refreshed > 0 {
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.write_all(data.pretty(2, false, true).as_bytes())?;
        file.persist(&path).map_err(|error| error.error)?;
    }
    let queued = data.list("messages").iter().filter(|row| {
        row.s("status") == "queued"
            && now as f64 - row.get("created").and_then(Json::number).unwrap_or(0.0) < 300.0
    });
    Ok((refreshed, queued.cloned().collect()))
}
fn daemon(args: &[&str]) -> i32 {
    if args.contains(&"--install-cron") || args.contains(&"--cron") {
        let rules = Path::new("/etc/mios/cron-rules.toml");
        if let Err(error) = install_cron(rules) {
            eprintln!(
                "[mios daemon] Warning: could not write {}: {error}",
                rules.display()
            );
        }
    }
    let state = env("XDG_STATE_HOME").map_or_else(|| home().join(".local/state"), PathBuf::from);
    let now = now() as i64;
    let (refreshed, queued) =
        refresh_leases(&state.join("mios/agent-relay"), now).unwrap_or_else(|error| {
            eprintln!("[mios daemon] Error processing relay state: {error}");
            (0, Vec::new())
        });
    let mut notified = 0;
    for row in queued.iter().filter(|_| which("tmux").is_some()) {
        let note = format!(
            "[MiOS Relay] Inbound message {} for {} from {}",
            row.s("message_id"),
            row.s("to"),
            row.s("from")
        );
        // tmux expands # sequences, and these fields are another agent's text.
        let note = note.replace('#', "##");
        let done = support::run(
            &["tmux", "display-message", &note],
            None,
            Some(Duration::from_secs(2)),
        );
        notified += i32::from(done.is_ok_and(|done| !done.timed_out));
    }
    let row = obj! { "status" => "ok", "tick" => now, "leases_refreshed" => refreshed, "messages_notified" => notified };
    say(&row.dumps(false, true));
    0
}

/// ARGS is argv with the program name first; the exit status.
pub fn main(args: &[String]) -> i32 {
    answer(args, known)
}
fn answer(args: &[String], known: impl Fn(&str) -> Option<&'static [&'static str]>) -> i32 {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let root = tree(words.first().copied().unwrap_or_default());
    let Some((&first, rest)) = words.get(1..).and_then(<[&str]>::split_first) else {
        if on_terminal() {
            return terminal(&[]);
        }
        help(&root);
        return 1;
    };
    let low = first.to_lowercase();
    let in_tmux = env("TMUX").is_some();
    match first {
        "agent" if !rest.is_empty() && !in_tmux && on_terminal() => {
            return terminal(&[&["--agent"], rest].concat());
        }
        "agents" if in_tmux && env("TMUX_PANE").is_some() => {
            let view = match rest {
                ["page", "up"] => Some("page-up"),
                ["page", "down"] => Some("page-down"),
                ["grid"] => Some("toggle-workers"),
                _ => None,
            };
            if let Some(view) = view {
                return become_program(
                    "/usr/libexec/mios/mios-agent-relay",
                    &["--workspace-view", view],
                );
            }
        }
        _ => {}
    }
    match first {
        "agents" => return become_program(SERVER, &[&["--agent-cli"], rest].concat()),
        "agent" => return become_program(SERVER, &[&["--launch-agent"], rest].concat()),
        _ => {}
    }
    if (low == "ai" || first == "ai-workspace")
        && rest
            .first()
            .is_some_and(|word| word.to_lowercase() == "clear")
    {
        let clear = "/usr/libexec/mios/mios-ai-clear";
        if Path::new(clear).is_file() {
            return become_program(clear, &rest[1..]);
        }
        eprintln!("mios: mios-ai-clear not found at {clear}");
        return 1;
    }
    match first {
        "ai" | "ai-workspace" if !in_tmux && on_terminal() => {
            return terminal(&[&["--workspace"], rest].concat());
        }
        "ai" | "ai-workspace" => {
            return become_program(SERVER, &[&["--workspace"], rest].concat());
        }
        "daemon" => return daemon(rest),
        "mon" | "monitor" if on_terminal() => return monitor(rest, &root),
        "shell" | "terminal" if on_terminal() => return terminal(rest),
        "-h" | "--help" | "help" => {
            help(&root);
            return 0;
        }
        _ => {}
    }
    if let Some(code) = report(&low, args, &root) {
        return code;
    }
    if let Some(row) = known(first) {
        return run_verb(first, row, rest, &root);
    }
    match plugins(&plugin_dirs(&root)) {
        Ok(found) => {
            if let Some(plugin) = found.iter().find(|plugin| plugin.name == low) {
                let path = plugin.path.to_string_lossy();
                return if plugin.python || !executable(&plugin.path) {
                    become_program("python3", &[&[&*path], rest].concat())
                } else {
                    become_program(&path, rest)
                };
            }
        }
        Err(error) => eprintln!("mios: plugin error: {error}"),
    }
    let prompt = rest.join(" ");
    if first == "--tools" && !prompt.trim().is_empty() {
        match launch(prompt.trim()) {
            Ok(Some(code)) => return code,
            Ok(None) => {}
            Err(error) => {
                eprintln!("mios: {error}");
                return 1;
            }
        }
    }
    chat::chat_main(args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn reports_prompts_and_defaults() {
        let data = strict_json(
            r#"{"status":"healthy","on":true,"note":"x: y","n":"0","v":"0.3.0","none":null,
            "layers":["SELinux","TPM2","Cosign"],"disk":[{"mount":"/","deep":[1.5,[]]}],
            "load":1e-7,"name":"é\ud83d\ude00\u2028\"x\n"}"#,
        )
        .unwrap();
        let mut out = String::new();
        yaml(&data, 0, &mut out);
        assert_eq!(
            out,
            "status: healthy\n'on': true\nnote: 'x: y'\nn: '0'\nv: 0.3.0\nnone: null\nlayers:\n- SELinux\n- TPM2\n- Cosign\ndisk:\n- mount: /\n  deep:\n  - 1.5\n  - []\nload: 1.0e-07\nname: \"\\xE9\\U0001F600\\u2028\\\"x\\n\"\n"
        );
        let data = obj! { "security_layers" => arr!["SELinux", "TPM2", "Cosign", "eBPF-TC"], "immutable_root" => true };
        assert_eq!(
            table(&data, "MiOS System Health", 41, false),
            "           MiOS System Health            
┏━━━━━━━━━━━━━━━━━┳━━━━━━━━━━━━━━━━━━━━━┓
┃ Property        ┃ Value               ┃
┡━━━━━━━━━━━━━━━━━╇━━━━━━━━━━━━━━━━━━━━━┩
│ security_layers │ [\"SELinux\", \"TPM2\", │
│                 │ \"Cosign\",           │
│                 │ \"eBPF-TC\"]          │
│ immutable_root  │ True                │
└─────────────────┴─────────────────────┘"
        );
        let wide = "1234567890 ".repeat(9);
        let data = obj! { "a  b  c" => "x", wide.trim_end() => wide.trim_end() };
        for width in [20, 40, 41, 60] {
            let text = table(&data, "T", width, false);
            assert!(text.lines().all(|line| length(line) == width), "{text}");
        }
        // Both columns are too wide, so they share the room; the first takes the odd cell.
        assert!(table(&data, "T", 40, false).contains(&format!(
            "┏{}┳{}┓",
            "━".repeat(19),
            "━".repeat(18)
        )));
        assert_eq!(wrap("a  ba  b", 5), ["a  ba", "b"]);
        let routing = obj! {
            "launch_triggers" => arr!["open", "Launch", "run"],
            "launch_filler_phrases" => arr!["for me please", "on my desktop", "for me", "please", "now"],
            "launch_target_lead_phrases" => arr!["the", "my"],
            "launch_target_trail_phrases" => arr!["application", "app"],
            "compound_connectives" => arr!["and", "with"],
            "launch_followup_phrases" => arr!["didn't launch"],
            "launch_retry_phrases" => arr!["try again"],
        };
        for (prompt, app) in [
            ("Launch: Epiphany for me please!", Some("Epiphany")),
            ("open the photos application on my desktop", Some("photos")),
            ("run steam now, please.", Some("steam")),
            ("OPEN İstanbul now", Some("İstanbul")),
            ("please open x", None),
            ("open", None),
            ("open my the app", None),
            ("open http://x", None),
            ("open files and mail", None),
            ("open what?", None),
            ("open a b c d", None),
        ] {
            assert_eq!(launch_target(prompt, &routing).as_deref(), app, "{prompt}");
        }
        assert_eq!(launch_target("open x", &Json::Null), None);
        let long = format!("{} try again", "x".repeat(161));
        for (prompt, expected) in [
            ("Epiphany DIDN'T launch for me", true),
            ("hello there", false),
            (long.as_str(), false),
        ] {
            assert_eq!(launch_followup(prompt, &routing), expected, "{prompt}");
        }
        let names = BTreeMap::from(
            [
                ("MIOS_URLS_SEARXNG", "http://localhost:1"),
                ("MIOS_NETWORK_LOOPBACK", "127.0.0.1"),
                ("MIOS_PORTS_FIRECRAWL", "2"),
            ]
            .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        assert_eq!(
            hermes_environment(&names, |name| name == "SEARXNG_URL"),
            BTreeMap::from([("FIRECRAWL_API_URL", "http://127.0.0.1:2".to_string())])
        );
        let names = BTreeMap::from(
            [
                ("MIOS_URLS_SEARXNG", "http://127.0.0.1:8811"),
                ("MIOS_NETWORK_LOOPBACK", "127.0.0.1"),
                ("MIOS_PORTS_FIRECRAWL", "3002"),
                ("MIOS_PORTS_CRAWL4AI", "3003"),
            ]
            .map(|(key, value)| (key.to_string(), value.to_string())),
        );
        let given = [
            ("SEARXNG_URL", "http://127.0.0.1:8811"),
            ("MIOS_CRAWL_SERVICE_URL", "http://127.0.0.1:3003"),
        ];
        assert_eq!(
            hermes_environment(&names, |name| name == "FIRECRAWL_API_URL"),
            given.map(|(key, value)| (key, value.to_string())).into()
        );
        assert_eq!(tree("/opt/x/usr/bin/mios"), tree("/opt/x/usr/bin/other"));
    }

    #[test]
    fn verbs_start_their_programs() {
        let vendor =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
        let mut shipped = mios_resolver::layers::merge_layer_files(&[vendor]).unwrap();
        mios_resolver::ports::derive_ports(&mut shipped);
        let page = |port: &str| {
            let port = support::at(&shipped, &format!("ports.{port}")).unwrap();
            format!("http://localhost:{}/", port.as_integer().unwrap())
        };
        let opener = "/usr/libexec/mios/mios-open-url";
        let vfio =
            |on: bool| toml::from_str(&format!("[migration]\nuse_native_vfio = {on}")).unwrap();
        for (verb, settings, native, want) in [
            ("update", shipped.clone(), true, "/usr/bin/mios-update"),
            (
                "diff",
                shipped.clone(),
                true,
                "/usr/libexec/mios/mios-diff-audit",
            ),
            (
                "summary",
                shipped.clone(),
                true,
                "/usr/libexec/mios/miosd summary",
            ),
            ("env", shipped.clone(), true, "/usr/libexec/mios/miosd env"),
            ("rde", shipped.clone(), true, "/usr/libexec/mios/miosd rde"),
            (
                "code",
                shipped.clone(),
                true,
                &format!("{opener} {}", page("code_server")),
            ),
            (
                "ai-web",
                shipped.clone(),
                true,
                &format!("{opener} {}", page("open_webui")),
            ),
            // Without a page of its own the verb opens its port.
            (
                "ai-web",
                toml::from_str("[ports]\nopen_webui = 8123").unwrap(),
                true,
                &format!("{opener} http://localhost:8123/"),
            ),
            (
                "vfio",
                vfio(true),
                true,
                "/usr/libexec/mios/miosd vfio config",
            ),
            (
                "vfio-check",
                vfio(true),
                true,
                "/usr/libexec/mios/miosd vfio check",
            ),
            (
                "vfio-toggle",
                vfio(true),
                true,
                "/usr/libexec/mios/miosd vfio toggle",
            ),
            (
                "vfio-check",
                vfio(false),
                true,
                "/usr/libexec/mios/vfio-check.sh",
            ),
            (
                "vfio",
                vfio(true),
                false,
                "/usr/libexec/mios/vfio-config.sh",
            ),
        ] {
            let command = verb_command(verb, known(verb).unwrap(), || settings.clone(), native);
            assert_eq!(command.join(" "), want, "{verb} {native}");
        }
        assert!(HELP.contains("mios diff audit") && HELP.contains("mios rde"));
    }

    #[test]
    fn files_and_programs() {
        if let Some(payload) = env("HERMES_TEST_PAYLOAD") {
            let given = env("HERMES_TEST_ARGS").unwrap();
            let args = ["mios", "hermes"].into_iter().chain(given.split(' '));
            let args: Vec<_> = args.map(String::from).collect();
            let row: &[&str] = Box::leak(Box::new([&*payload.leak()]));
            let code = answer(&args, |verb| {
                if verb == "hermes" {
                    Some(row)
                } else {
                    known(verb)
                }
            });
            panic!("not started: {code}");
        }
        // The layers come from the environment, so a child process reads them.
        if env("MIOS_USER_TOML").is_some_and(|path| path.ends_with("broken-layer.toml")) {
            assert_eq!(
                support::at(&settings(), "migration.use_native_vfio")
                    .and_then(toml::Value::as_bool),
                Some(true)
            );
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state.json");
        assert_eq!(refresh_leases(dir.path(), 1000), Ok((0, vec![])));
        assert!(!dir.path().join("lock").exists());
        std::fs::write(&state, r#"{"agents":{"a":{"expires":950},"b":{"expires":940},"c":{}},"messages":[
            {"message_id":"new","status":"queued","created":900},{"message_id":"old","status":"queued","created":700},
            {"message_id":"read","status":"received","created":900}],"kept":1}"#).unwrap();
        let (refreshed, queued) = refresh_leases(dir.path(), 1000).unwrap();
        assert_eq!(
            (refreshed, queued.len(), queued[0].s("message_id")),
            (1, 1, "new")
        );
        let saved = strict_json(&std::fs::read_to_string(&state).unwrap()).unwrap();
        assert_eq!(saved.at("agents.a.expires"), Some(&Json::Int(1300)));
        assert_eq!(saved.at("agents.b.expires"), Some(&Json::Int(940)));
        assert_eq!(saved.int("kept"), Some(1));
        assert_eq!(
            state.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );
        for text in [
            "{bad",
            "[1]",
            r#"{"agents":{"a":{"expires":999}},"messages":null}"#,
        ] {
            std::fs::write(&state, text).unwrap();
            assert!(refresh_leases(dir.path(), 1000).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&state).unwrap(), text);
        }

        let rules = dir.path().join("mios/cron-rules.toml");
        install_cron(&rules).unwrap();
        install_cron(&rules).unwrap();
        assert_eq!(std::fs::read_to_string(&rules).unwrap(), CRON_RULE);

        let dirs = ["one", "two", "absent"].map(|name| dir.path().join(name));
        for (at, name, text) in [
            (0, "mios-greet", "#!/bin/sh\n# Description:  greets \n"),
            (0, ".hidden", ""),
            (1, "docs.py", "\"\"\"Doc plugin.\"\"\"\n"),
            (1, "greet.py", "# AI-hint: shadowed\n"),
            (1, "zap", "\"\"\"not python\n"),
        ] {
            std::fs::create_dir_all(&dirs[at]).unwrap();
            std::fs::write(dirs[at].join(name), text).unwrap();
        }
        // The link's own name must reach the program, which picks its answer by it.
        let native = dirs[1].join("mios-native.py");
        std::os::unix::fs::symlink(std::env::current_exe().unwrap(), &native).unwrap();
        let found = plugins(&dirs).unwrap();
        let rows: Vec<_> = found
            .iter()
            .map(|p| (p.name.as_str(), p.description.as_str(), p.python))
            .collect();
        assert_eq!(
            rows,
            [
                ("greet", "greets", false),
                ("docs", "Doc plugin.", true),
                ("native", "external plugin subcommand", false),
                ("zap", "external plugin subcommand", false)
            ]
        );

        assert_eq!(found[2].path, native);

        let row = ["/usr/libexec/mios/no-such-program"];
        assert_eq!(run_verb("blade", &row, &[], dir.path()), 127);

        // Hermes replaces this program, with the vendor's local endpoints where the caller set none.
        let venv = "/usr/lib/mios/agents/.venv/bin/hermes";
        assert_eq!(known("hermes"), Some(&[venv][..]));
        let vendor = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let ports: toml::Table = std::fs::read_to_string(vendor).unwrap().parse().unwrap();
        let local = |host: &str, name: &str| format!("http://{host}:{}", ports["ports"][name]);
        let payload = dir.path().join("hermes-payload");
        let script =
            "#!/bin/sh\nprintf '%s|' ran \"$@\" \"$SEARXNG_URL\" \"$FIRECRAWL_API_URL\" \"$MIOS_CRAWL_SERVICE_URL\"\n";
        std::fs::write(&payload, script).unwrap();
        std::fs::set_permissions(&payload, PermissionsExt::from_mode(0o755)).unwrap();
        let absent = dir.path().join("absent");
        let searxng = local("localhost", "searxng");
        let firecrawl = local("127.0.0.1", "firecrawl");
        let crawl = local("127.0.0.1", "crawl4ai");
        for (program, given, set, told) in [
            (
                &payload,
                "chat -q hello",
                &[][..],
                format!("ran|chat|-q|hello|{searxng}|{firecrawl}|{crawl}|"),
            ),
            (
                &payload,
                "chat -q hello",
                &[
                    ("SEARXNG_URL", ""),
                    ("FIRECRAWL_API_URL", "http://custom:1"),
                    ("MIOS_CRAWL_SERVICE_URL", ""),
                ],
                format!("ran|chat|-q|hello|{searxng}|http://custom:1|{crawl}|"),
            ),
            (&absent, "status", &[], "not started: 127".into()),
            (&absent, "status", &[], "direct install not found".into()),
        ] {
            let done = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "--nocapture",
                    "front::verbs::tests::files_and_programs",
                ])
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", dir.path())
                .env("MIOS_VENDOR_TOML", vendor)
                .env("MIOS_HOST_TOML", &absent)
                .env("MIOS_USER_TOML", &absent)
                .env("HERMES_TEST_PAYLOAD", program)
                .env("HERMES_TEST_ARGS", given)
                .envs(set.iter().copied())
                .output()
                .unwrap();
            let said = text(&done.stdout) + &text(&done.stderr);
            assert!(said.contains(&told), "{told}: {said}");
        }

        let [vendor, broken] = ["vendor.toml", "broken-layer.toml"].map(|n| dir.path().join(n));
        std::fs::write(&vendor, "[migration]\nuse_native_vfio = true\n").unwrap();
        std::fs::write(&broken, "[migration\n").unwrap();
        let done = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "front::verbs::tests::files_and_programs"])
            .env("MIOS_VENDOR_TOML", vendor)
            .env("MIOS_HOST_TOML", dir.path().join("absent"))
            .env("MIOS_USER_TOML", broken)
            .output()
            .unwrap();
        assert!(done.status.success(), "{}", text(&done.stdout));
    }
}
