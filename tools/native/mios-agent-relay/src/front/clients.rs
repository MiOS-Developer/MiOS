// AI-hint: Project the MiOS MCP server, skills and command wrappers into every agent CLI's own configuration.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::{agy, common::*, install};
use crate::{arr, obj};
use mios_runtime::support::{Finished, Json};
use regex::{Captures, Regex};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{ErrorKind, Write},
    os::unix::fs::{symlink, PermissionsExt},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

const SERVER: &str = "/usr/libexec/mios/mios-mcp-server";
/// The settings files of the AGY client.
pub(super) const AGY_SETTINGS: [&str; 2] = [
    ".gemini/config/mcp_config.json",
    ".gemini/antigravity-cli/mcp_config.json",
];
const OWNED: &str = "mios-control";
const MCP_ENV_VARS: &str = r#"env_vars = ["MIOS_TMUX_UI_SOCKET", "MIOS_TMUX_UI_PANE", "TMUX", "TMUX_PANE", "MIOS_AGENT_RELAY_STATE", "MIOS_WORKER_LAUNCH_ID", "MIOS_AGENT_ROLE", "MIOS_AI_ENDPOINT", "MIOS_AI_MODEL"]"#;

/// How every client starts our server: (command, its one argument).
pub(super) fn installed_server() -> (String, &'static str) {
    (server_command().0, SERVER)
}

/// Refresh only our server entry in the caller's client files, without credentials. AGY_HEAD: an
/// AGY head starts next, so its client also declares the head's tools.
pub fn project_agent_clients(home: Option<&Path>, agy_head: bool) -> Res<()> {
    let home = home.map_or_else(self::home, Path::to_path_buf);
    let cli = agent_cli_config()?;
    let exports = exports()?;
    let named = |variable: &str, export: &str| {
        env(variable)
            .or_else(|| exports.get(export).cloned())
            .ok_or_else(|| Fail::Other(format!("SSOT {export} is required")))
    };
    project_clients(
        &home,
        &cli,
        &named("MIOS_AI_ENDPOINT", "MIOS_AI_ENDPOINT")?,
        &named("MIOS_AI_GATEWAY_MODEL", "MIOS_AI_AGENT_MODEL")?,
        &native_helper("/usr/libexec/mios/mios-gen"),
        &native_helper(AI_CONFIG),
        agy_head,
    )?;
    // Skills are an aid; never block the agent's launch.
    if let Err(error) = project_agent_skills(&home, cli.get("skills"), &exports) {
        eprintln!("mios-mcp-server: agent skill projection skipped: {error}");
    }
    Ok(())
}

fn project_clients(
    home: &Path,
    cli: &Json,
    endpoint: &str,
    model: &str,
    generator: &Path,
    ai_config: &Path,
    agy_head: bool,
) -> Res<()> {
    let interaction = || {
        let mut cmd = Command::new(generator);
        cmd.args(["render-agent-interaction", "--root", "/", "--home"])
            .arg(home)
            .arg("--runtime");
        checked(cmd, None, 15, "Native client interaction projection failed")
    };
    // Prime existing settings before appending owned transport tables; the second
    // run makes declared server policy survive their refresh.
    interaction()?;
    // All panes share this user config, so nothing worker-only is written here.
    let (command, _) = installed_server();
    let entry = obj! { "command" => command, "args" => arr![SERVER] };

    for relative in [
        ".claude.json",
        ".gemini/settings.json",
        AGY_SETTINGS[0],
        AGY_SETTINGS[1],
        ".cursor/mcp.json",
        ".copilot/mcp-config.json",
    ] {
        let path = home.join(relative);
        let prior = read_text(&path)?;
        let mut data = parse_or_fresh(&path, prior.as_deref())?;
        let servers = section(&mut data, "mcpServers", &path)?;
        let row = match relative {
            _ if AGY_SETTINGS.contains(&relative) => {
                agy::mcp_entry(&command, SERVER, servers.get(OWNED), agy_head)?
            }
            ".copilot/mcp-config.json" => entry
                .clone()
                .with(&obj! { "type" => "local", "tools" => arr!["*"] }),
            _ => entry.clone(),
        };
        servers.put(OWNED, row);
        if relative == ".claude.json" {
            let env = section(&mut data, "env", &path)?;
            env.put("OPENAI_BASE_URL", endpoint);
            env.put("OPENAI_API_BASE", endpoint);
            env.put("OPENAI_API_KEY", "sk-mios-local");
        }
        save(&path, prior.as_deref(), &dump(&data)?)?;
    }

    // This client uses mcp.servers rather than the mcpServers map.
    let path = home.join(text_at(cli, "zcode.config_relative")?);
    let prior = read_text(&path)?;
    let mut data = parse_or_fresh(&path, prior.as_deref())?;
    section(section(&mut data, "mcp", &path)?, "servers", &path)?.put(
        OWNED,
        entry
            .clone()
            .with(&obj! { "type" => "stdio", "enabled" => true }),
    );
    save(&path, prior.as_deref(), &dump(&data)?)?;

    // Detect the installed dialect rather than rewriting an existing v1 user's configuration as v2.
    let opencode = Path::new(text_at(cli, "linux_prefix")?).join("npm/bin/opencode");
    let v2 = opencode.exists() && {
        let mut cmd = Command::new(opencode);
        cmd.arg("--version");
        let version = answer(cmd, None, 10)?;
        version.code == 0 && install::is_opencode_v2_banner(&text(&version.stdout))
    };
    let path = home.join(".config/opencode/opencode.json");
    let prior = read_text(&path)?;
    let mut data = prior
        .as_deref()
        .map_or_else(|| Ok(obj! {}), |text| parse(&path, text))?;
    let mcp = section(&mut data, "mcp", &path)?;
    let mut row = obj! { "type" => "local", "command" => arr![command, SERVER] };
    if v2 {
        mcp.take(OWNED);
        section(mcp, "servers", &path)?.put(OWNED, row);
    } else {
        row.put("enabled", true);
        mcp.put(OWNED, row);
    }
    // Both platform installers use the same native owned-provider projection.
    let mut cmd = Command::new(ai_config);
    cmd.args(["--root", "/", "--opencode-stdin"])
        .env("MIOS_AI_ENDPOINT", endpoint)
        .env("MIOS_AI_GATEWAY_MODEL", model);
    let projected = checked(
        cmd,
        Some(dump(&data)?.as_bytes()),
        10,
        "Native local OpenCode projection failed",
    )?;
    let projected = parse(ai_config, &projected)?;
    save(&path, prior.as_deref(), &dump(&projected)?)?;

    let path = home.join(".codex/config.toml");
    let prior = read_text(&path)?;
    let next = codex_config(prior.as_deref().unwrap_or_default(), &command, endpoint)?;
    save(&path, prior.as_deref(), &next)?;
    interaction()?;
    Ok(())
}

fn codex_config(prior: &str, command: &str, endpoint: &str) -> Res<String> {
    let quoted = |text: &str| Json::Str(text.into()).dumps(false, true);
    let url = quoted(endpoint);
    // Migrate the exact old generated header; preserve an operator's other
    // provider selection. A top-level base_url never configured a provider.
    let legacy = format!("model_provider = \"openai\"\nbase_url = {url}\n");
    let text = prior.strip_prefix(&legacy).unwrap_or(prior);
    let text = owned_table(
        text,
        "mcp_servers.mios-control",
        &format!(
            "[mcp_servers.mios-control]\ncommand = {}\nargs = [{}]\nenabled = true\n{MCP_ENV_VARS}\n",
            quoted(command),
            quoted(SERVER)
        ),
    )?;
    // Register MiOS as an opt-in provider; preserve the CLI's native default.
    owned_table(
        &text,
        "model_providers.mios",
        &format!("[model_providers.mios]\nname = \"MiOS\"\nbase_url = {url}\nwire_api = \"responses\"\nrequires_openai_auth = false\n"),
    )
}

/// Refresh an owned table (and drop its subtables) where it stands; append it only when
/// absent, so tables the interaction projection added after it keep their place and a
/// second launch changes nothing.
fn owned_table(text: &str, header: &str, block: &str) -> Res<String> {
    let head = regex(&format!(
        r"(?m)^\[{}(?:\.[^\]]+)?\]\r?\n",
        regex::escape(header)
    ))?;
    let (mut out, mut from, mut placed) = (String::new(), 0, false);
    while let Some(found) = head.find_at(text, from) {
        // The header's own newline counts, so a table that starts at once ends this one.
        let body = found.end() - 1;
        let end = text[body..]
            .find("\n[")
            .map_or(text.len(), |at| body + at + 1);
        out.push_str(&text[from..found.start()]);
        if !placed {
            let region = &text[found.start()..end];
            let gap = &region[region.trim_end().len()..];
            out.push_str(block.trim_end_matches('\n'));
            out.push_str(if gap.is_empty() { "\n" } else { gap });
        }
        (from, placed) = (end, true);
    }
    if !placed {
        return Ok(format!("{}\n\n{block}", text.trim_end()));
    }
    out.push_str(&text[from..]);
    Ok(out)
}

fn regex(pattern: &str) -> Res<Regex> {
    Regex::new(pattern).map_err(|error| Fail::Other(error.to_string()))
}

/// `capture`, also bounded when the command left a child that holds its output open, and
/// naming the program when it cannot start.
fn answer(cmd: Command, input: Option<&[u8]>, seconds: u64) -> Res<Finished> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    let input = input.map(<[u8]>::to_vec);
    let limit = Duration::from_secs(seconds);
    let (send, done) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = send.send(capture(cmd, input.as_deref(), limit));
    });
    match done.recv_timeout(limit + Duration::from_secs(1)) {
        Ok(Err(Fail::Other(error))) => fail(format!("{name}: {error}")),
        Ok(done) => done,
        Err(_) => Err(Fail::Timeout(format!("{name} timed out"))),
    }
}

/// The output of a projection command, or "WHAT: its error text".
fn checked(cmd: Command, input: Option<&[u8]>, seconds: u64, what: &str) -> Res<String> {
    let done = answer(cmd, input, seconds)?;
    if done.code != 0 {
        return fail(format!("{what}: {}", text(&done.stderr).trim()));
    }
    Ok(text(&done.stdout))
}

fn text_at<'a>(table: &'a Json, dotted: &str) -> Res<&'a str> {
    need(table, dotted)?
        .as_str()
        .ok_or_else(|| Fail::Other(format!("{dotted} must be a string in mios.toml")))
}

/// The file with `\n` line ends, or None when there is none.
fn read_text(path: &Path) -> Res<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) if text.contains('\r') => Ok(Some(text.replace("\r\n", "\n").replace('\r', "\n"))),
        Ok(text) => Ok(Some(text)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        // A link that leads only to itself holds no text either; the save replaces it.
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        Err(e) => fail(format!("{}: {e}", path.display())),
    }
}

/// `data.setdefault(key, {})`, refused where the client keeps something else.
fn section<'a>(data: &'a mut Json, key: &str, path: &Path) -> Res<&'a mut Json> {
    if !data.has(key) {
        data.put(key, obj! {});
    }
    if let Json::Dict(rows) = data {
        if let Some((_, found @ Json::Dict(_))) = rows.iter_mut().find(|row| row.0 == key) {
            return Ok(found);
        }
    }
    fail(format!(
        "{}: expected a JSON object at {key}",
        path.display()
    ))
}

/// An empty client file is a fresh one.
fn parse_or_fresh(path: &Path, text: Option<&str>) -> Res<Json> {
    match text {
        Some(text) if !text.trim().is_empty() => parse(path, text),
        _ => Ok(obj! {}),
    }
}

/// Clients cut history text inside an emoji and write the half as a lone `\ud83d` escape,
/// which a Rust string cannot hold. It rides as a private-use character from here on.
const HELD: u32 = 0x10_F000;
/// Numbers `Json` cannot hold (long integers, NaN, infinities), or would round in their last
/// digit (decimals), ride as text after this character.
const NUMBER: &str = "\u{10F800}";

fn hold_numbers(text: &str) -> Res<String> {
    let number = regex(concat!(
        r#""(?s:[^"\\]|\\.)*"|"#,
        r"(-?(?:0|[1-9][0-9]*)(\.[0-9]+)?([eE][-+]?[0-9]+)?|-?Infinity|NaN)(\s*:)?"
    ))?;
    let held = number.replace_all(text, |found: &Captures| {
        let whole = || found[0].to_owned();
        let Some(token) = found.get(1).filter(|_| found.get(4).is_none()) else {
            return whole();
        };
        let token = token.as_str();
        let real = found.get(2).or(found.get(3)).is_some();
        match token.parse::<f64>() {
            Ok(value) if real => {
                format!("\"{NUMBER}{}\"", Json::Float(value).dumps(false, true))
            }
            _ if token == "-0" => "0".into(),
            _ if token.parse::<i64>().is_ok() => whole(),
            _ => format!("\"{NUMBER}{token}\""),
        }
    });
    Ok(held.into_owned())
}

fn parse(path: &Path, text: &str) -> Res<Json> {
    let text = &hold_numbers(text)?;
    let held = || {
        let text = escapes(text, |high, low| {
            let lone = low.is_none() && (0xD800..0xE000).contains(&high);
            let held = HELD - 0x1_0000 + (high & 0x7FF);
            lone.then(|| {
                format!(
                    "\\u{:04x}\\u{:04x}",
                    0xD800 + (held >> 10),
                    0xDC00 + (held & 0x3FF)
                )
            })
        })
        .ok()?;
        strict_json(&text).ok()
    };
    strict_json(text)
        .or_else(|error| held().ok_or_else(|| Fail::Other(format!("{}: {error}", path.display()))))
}

/// `json.dumps(data, indent=2, sort_keys=True) + "\n"`
fn dump(data: &Json) -> Res<String> {
    let text = data.pretty(2, true, true) + "\n";
    if !text.contains("\\udbf") {
        return Ok(text);
    }
    let number = regex(r#""\\udbfe\\udc00([-+.0-9e]+|-?Infinity|NaN)""#)?;
    let text = number.replace_all(&text, "$1");
    escapes(&text, |high, low| {
        let full = 0x1_0000 + ((high & 0x3FF) << 10) + (low? & 0x3FF);
        (HELD..HELD + 0x800)
            .contains(&full)
            .then(|| format!("\\u{:04x}", 0xD800 + full - HELD))
    })
}

/// Rewrite the `\uXXXX` escapes of JSON text: a surrogate pair arrives as (high, Some(low)).
fn escapes(text: &str, rewrite: impl Fn(u32, Option<u32>) -> Option<String>) -> Res<String> {
    let escape = regex(r"(?is)\\(?:u(d[89ab][0-9a-f]{2})\\u(d[c-f][0-9a-f]{2})|u([0-9a-f]{4})|.)")?;
    let changed = escape.replace_all(text, |found: &Captures| {
        let unit = |at| {
            found
                .get(at)
                .and_then(|unit| u32::from_str_radix(unit.as_str(), 16).ok())
        };
        unit(1)
            .or_else(|| unit(3))
            .and_then(|high| rewrite(high, unit(2)))
            .unwrap_or_else(|| found[0].to_owned())
    });
    Ok(changed.into_owned())
}

fn near<T>(path: &Path, result: std::io::Result<T>) -> Res<T> {
    result.map_err(|error| Fail::Other(format!("{}: {error}", path.display())))
}

fn save(path: &Path, prior: Option<&str>, text: &str) -> Res<()> {
    if prior == Some(text) {
        return Ok(());
    }
    write_atomic(path, text, None)
}

/// Durable before the rename, so a reset cannot leave an empty file. Without `mode`,
/// the file keeps the one it has.
fn write_atomic(path: &Path, text: &str, mode: Option<u32>) -> Res<()> {
    let put = || -> std::io::Result<()> {
        let parent = path.parent().unwrap_or(Path::new("/"));
        fs::create_dir_all(parent)?;
        let mode = mode.unwrap_or_else(|| {
            fs::metadata(path).map_or(0o644, |now| now.permissions().mode() & 0o7777)
        });
        let mut file = tempfile::Builder::new()
            .prefix(".mios-write.")
            .suffix(".tmp")
            .tempfile_in(parent)?;
        file.write_all(text.as_bytes())?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(mode))?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        fs::File::open(parent)?.sync_all()
    };
    near(path, put())
}

/// `Path.resolve()`: the real path of what exists, and the rest as written.
fn resolve(path: &Path, links: u8) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    let Some(parent) = path.parent() else {
        return path.into();
    };
    if let (1.., Ok(target)) = (links, path.read_link()) {
        return resolve(&parent.join(target), links - 1);
    }
    let mut real = resolve(parent, links);
    match path.file_name() {
        Some(name) => real.push(name),
        None => {
            real.pop();
        }
    }
    real
}
const LINKS: u8 = 40;

/// Link every skill of the [agent_cli.skills] trees into each CLI's user skill directory.
/// The first tree wins a name. Only links into one of the trees are created, retargeted or
/// pruned; a user's own folder or foreign link of the same name is left alone.
fn project_agent_skills(
    home: &Path,
    cfg: Option<&Json>,
    exports: &BTreeMap<String, String>,
) -> Res<()> {
    let Some(cfg) = cfg.filter(|cfg| cfg.get("enabled") != Some(&Json::Bool(false))) else {
        return Ok(());
    };
    let expand = |raw: &Json| -> Res<String> {
        let raw = raw.as_str().unwrap_or_default();
        mios_resolver::runtime::expand_refs_with(raw, |name| exports.get(name).cloned())
            .ok()
            .filter(|text| !text.contains("${"))
            .ok_or_else(|| Fail::Other(format!("unresolved reference in '{raw}'")))
    };
    let roots = (cfg.list("roots").iter())
        .map(|raw| {
            let text = expand(raw)?;
            Ok(match text.strip_prefix('~') {
                Some("") => home.into(),
                Some(rest) if rest.starts_with('/') => home.join(&rest[1..]),
                _ => PathBuf::from(text),
            })
        })
        .collect::<Res<Vec<_>>>()?;
    // Each repo tree under the first root that has that checkout, then the image trees.
    let (mut trees, mut candidates) = (Vec::new(), Vec::new());
    for row in cfg.list("repo_trees") {
        let (repo, tree) = (text_at(row, "repo")?, text_at(row, "path")?);
        let paths: Vec<_> = roots.iter().map(|r| r.join(repo).join(tree)).collect();
        trees.extend(paths.iter().find(|path| path.is_dir()).cloned());
        candidates.extend(paths);
    }
    for raw in cfg.list("image_trees") {
        let path = PathBuf::from(expand(raw)?);
        trees.extend(path.is_dir().then(|| path.clone()));
        candidates.push(path);
    }
    // Every place a projected link may point, existing or not, so a link into a
    // checkout that has since moved is still recognized as ours and pruned.
    let owners: BTreeSet<String> = candidates
        .iter()
        .flat_map(|path| [path.components().collect(), resolve(path, LINKS)])
        .map(|path| format!("{}/", path.to_string_lossy().trim_end_matches('/')))
        .collect();
    let owned = |link: &Path| {
        link.read_link().is_ok_and(|to| {
            let to = to.to_string_lossy();
            owners.iter().any(|root| to.starts_with(root))
        })
    };

    let mut wanted: BTreeMap<OsString, PathBuf> = BTreeMap::new();
    for tree in &trees {
        for skill in near(tree, fs::read_dir(tree))? {
            let skill = skill?;
            if skill.path().join("SKILL.md").is_file() {
                wanted
                    .entry(skill.file_name())
                    .or_insert_with(|| resolve(&skill.path(), LINKS));
            }
        }
    }
    for relative in cfg.list("targets") {
        let target = home.join(relative.as_str().unwrap_or_default());
        // A whole-folder link (e.g. the repo's .claude/skills) is the user's choice.
        if target.is_symlink() {
            continue;
        }
        near(&target, fs::create_dir_all(&target))?;
        for link in near(&target, fs::read_dir(&target))? {
            let link = link?;
            if !wanted.contains_key(&link.file_name()) && owned(&link.path()) {
                near(&link.path(), fs::remove_file(link.path()))?;
            }
        }
        for (name, source) in &wanted {
            let link = target.join(name);
            if link.read_link().is_ok_and(|to| to == *source) {
                continue;
            }
            if link.symlink_metadata().is_ok() {
                if !owned(&link) {
                    continue;
                }
                near(&link, fs::remove_file(&link))?;
            }
            near(&link, symlink(source, &link))?;
        }
    }
    Ok(())
}

/// Refresh global dispatch entries without reinstalling vendor payloads.
pub fn project_agent_wrappers(cfg: Option<&Json>) -> Res<()> {
    // SAFETY: geteuid cannot fail and has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        return fail("Global CLI wrapper projection needs root");
    }
    let cfg = match cfg {
        Some(cfg) if cfg.truthy() => cfg.clone(),
        _ => agent_cli_config()?,
    };
    wrap(&cfg, Path::new("/usr/bin"), Path::new("/usr/local"))
}

pub(super) fn wrap(cfg: &Json, bin: &Path, local: &Path) -> Res<()> {
    let prefix = Path::new(text_at(cfg, "linux_prefix")?);
    for row in cfg.list("tools") {
        if row.s("kind") == "cloud" || row.is_true("system_owned") {
            continue;
        }
        let name = text_at(row, "name")?;
        let real = prefix
            .join(match text_at(row, "kind")? {
                "npm" => "npm/bin",
                "native" => "native",
                _ => "bin",
            })
            .join(name);
        if !executable(&real) {
            eprintln!(
                "WARNING: no {}: {name} gets no /usr/bin entry",
                real.display()
            );
            continue;
        }
        let content = format!(
            "#!/bin/sh\n# AI-hint: Global SSOT agent entry; caller-owned native MCP configuration.\nexec {SERVER} --launch-agent {} \"$@\"\n",
            sh_quote(name)
        );
        write_atomic(&bin.join(name), &content, Some(0o755))?;
        drop_shadowing_cli(row, local)?;
    }
    Ok(())
}

/// Unlink an older npm install of this CLI from /usr/local/bin, which precedes /usr/bin on PATH.
///
/// That payload is outside [security.fapolicyd_trust].roots, so the command was refused although the
/// trusted copy was installed. Any other file or link there belongs to the operator and stays.
fn drop_shadowing_cli(row: &Json, local: &Path) -> Res<()> {
    let name = row.s("name");
    let entry = local.join("bin").join(name);
    let package = local
        .join("lib/node_modules")
        .join(row.get("package").and_then(Json::as_str).unwrap_or(name));
    if entry.is_symlink() && resolve(&entry, LINKS).starts_with(resolve(&package, LINKS)) {
        near(&entry, fs::remove_file(&entry))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(path: impl AsRef<Path>, text: &str) {
        fs::create_dir_all(path.as_ref().parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn link(to: impl AsRef<Path>, path: PathBuf) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        symlink(to, path).unwrap();
    }
    fn read(path: impl AsRef<Path>) -> String {
        fs::read_to_string(path).unwrap()
    }
    fn mode(path: impl AsRef<Path>) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }
    /// Written by a child, so no other test's fork can hold it open for writing.
    fn script(path: &Path, body: &str) -> String {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let made = Command::new("sh")
            .args([
                "-c",
                r#"printf '#!/bin/sh\n%s\n' "$2" >"$1" && chmod 755 "$1""#,
                "sh",
            ])
            .arg(path)
            .arg(body)
            .status();
        assert!(made.unwrap().success());
        path.display().to_string()
    }
    fn run(base: &Path, generator: &str, ai_config: &str) -> Res<()> {
        let cli = obj! {
            "linux_prefix" => base.join("prefix").display().to_string(),
            "zcode" => obj! { "config_relative" => ".zcode/cli/config.json" },
        };
        let home = base.join("home");
        project_clients(
            &home,
            &cli,
            "http://127.0.0.1:1/v1",
            "m",
            Path::new(generator),
            Path::new(ai_config),
            false,
        )
    }

    // The expected files are what the Python wrote for the same home.
    #[test]
    fn client_files_match_and_what_does_not_hold_is_left_unwritten() {
        let shown = r#"{ "a": [ 18446744073709551615, -123456789012345678901234567890, NaN, -Infinity, Infinity, 0, -0.0, 9223372036854775807, 123456789.12345679, 1e+22 ], "s": "\\\"NaN 99999999999999999999" }"#;
        for (text, want) in [
            (
                r#"{"a":[18446744073709551615,-123456789012345678901234567890,NaN,-Infinity,1e999,-0,-0.0,9223372036854775807,123456789.123456789,1E22],"s":"\\\"NaN 99999999999999999999"}"#,
                Some(shown),
            ),
            ("{99999999999999999999:1}", None),
            ("{NaN : 1}", None),
            ("[-NaN]", None),
            ("[0099999999999999999999]", None),
            ("[99999999999999999999.]", None),
        ] {
            let got = parse(Path::new("f"), text).map(|data| dump(&data).unwrap());
            let got = got.map(|text| text.split_whitespace().collect::<Vec<_>>().join(" "));
            assert_eq!(got.ok().as_deref(), want, "{text}");
        }
        for (text, body, want) in [
            (
                "a = 1\n[m.x]\nold = [\n1,\n]\n\n\n[m.x.env]\nA = 1\n[m.xy]\nkept = 1\n[m.x.q]\nz = 1",
                "[m.x]\nnew = 1\n",
                "a = 1\n[m.x]\nnew = 1\n\n\n[m.xy]\nkept = 1\n",
            ),
            ("[m.x]", "[m.x]\nn = 1\n", "[m.x]\n\n[m.x]\nn = 1\n"),
        ] {
            assert_eq!(owned_table(text, "m.x", body).unwrap(), want, "{text}");
        }

        let top = tempfile::tempdir().unwrap();
        let top = top.path();
        let echo = script(&top.join("echo"), "cat");
        let home = top.join("first/home");
        let claude = home.join(".claude.json");
        put(
            &claude,
            r#"{"z":1.0,"history":["cut \ud83d","ok \ud83d\ude00 \\ud83d","\u007f é"],"mcpServers":{"o":{"command":"x"}},"f":1e20}"#,
        );
        fs::set_permissions(&claude, fs::Permissions::from_mode(0o600)).unwrap();
        put(home.join(".gemini/settings.json"), "  \n");
        link("mcp.json", home.join(".cursor/mcp.json"));
        put(
            home.join(".codex/config.toml"),
            "model_provider = \"openai\"\r\nbase_url = \"http://127.0.0.1:1/v1\"\r\nmodel = \"kept\"\r\n",
        );
        script(
            &top.join("newer/prefix/npm/bin/opencode"),
            "echo opencode v2.5.1",
        );
        for (base, before, after) in [
            (
                "first",
                r#"{"mcp":{"mios-control":{"old":1},"u":{"type":"local"}},"provider":{"p":{}}}"#,
                r#"{"mcp":{"mios-control":{"command":["/usr/bin/env","/usr/libexec/mios/mios-mcp-server"],"enabled":true,"type":"local"},"u":{"type":"local"}},"provider":{"p":{}}}"#,
            ),
            (
                "newer",
                r#"{"mcp":{"mios-control":{"old":1},"u":{"type":"local"}}}"#,
                r#"{"mcp":{"servers":{"mios-control":{"command":["/usr/bin/env","/usr/libexec/mios/mios-mcp-server"],"type":"local"}},"u":{"type":"local"}}}"#,
            ),
        ] {
            let path = top.join(base).join("home/.config/opencode/opencode.json");
            put(&path, before);
            run(&top.join(base), "true", &echo).unwrap();
            let got = strict_json(&read(path)).unwrap();
            assert_eq!(got, strict_json(after).unwrap(), "{base}");
        }
        assert_eq!(
            read(&claude),
            r#"{
  "env": {
    "OPENAI_API_BASE": "http://127.0.0.1:1/v1",
    "OPENAI_API_KEY": "sk-mios-local",
    "OPENAI_BASE_URL": "http://127.0.0.1:1/v1"
  },
  "f": 1e+20,
  "history": [
    "cut \ud83d",
    "ok \ud83d\ude00 \\ud83d",
    "\u007f \u00e9"
  ],
  "mcpServers": {
    "mios-control": {
      "args": [
        "/usr/libexec/mios/mios-mcp-server"
      ],
      "command": "/usr/bin/env"
    },
    "o": {
      "command": "x"
    }
  },
  "z": 1.0
}
"#
        );
        assert_eq!(mode(&claude), 0o600);
        assert!(read(home.join(".codex/config.toml"))
            .starts_with("model = \"kept\"\n\n[mcp_servers.mios-control]\n"));
        let written = || {
            [
                ".claude.json",
                ".config/opencode/opencode.json",
                ".codex/config.toml",
                ".zcode/cli/config.json",
                ".copilot/mcp-config.json",
            ]
            .map(|f| (f, fs::metadata(home.join(f)).unwrap().modified().unwrap()))
        };
        let first = written();
        run(&top.join("first"), "true", &echo).unwrap();
        assert_eq!(first, written(), "a second launch changes nothing");

        let base = top.join("refused");
        let claude = base.join("home/.claude.json");
        for text in [r#"{"mcpServers":null}"#, "[]", r#"{"a":"#] {
            put(&claude, text);
            let error = run(&base, "true", &echo).unwrap_err().to_string();
            assert!(
                error.starts_with(&claude.display().to_string()),
                "{text}: {error}"
            );
            assert_eq!(read(&claude), text);
        }
        fs::remove_file(&claude).unwrap();
        let broken = script(&top.join("broken"), "echo ' no '>&2; exit 3");
        for (generator, ai_config, what, unwritten) in [
            (&*broken, &echo, "client interaction", ".claude.json"),
            ("true", &broken, "local OpenCode", ".config"),
        ] {
            let want = fail(format!("Native {what} projection failed: no"));
            assert_eq!(run(&base, generator, ai_config), want);
            assert!(!base.join("home").join(unwritten).exists(), "{what}");
        }
        let error = checked(Command::new("/nx/gen"), None, 1, "x").unwrap_err();
        assert!(error.to_string().starts_with("/nx/gen: "), "{error}");
        let mut open = Command::new("sh");
        open.args(["-c", "sleep 6 & exit 0"]);
        assert_eq!(
            checked(open, None, 0, "x"),
            Err(Fail::Timeout("sh timed out".into()))
        );
    }

    #[test]
    fn skills_and_wrappers_replace_only_our_own() {
        let top = tempfile::tempdir().unwrap();
        let base = top.path().canonicalize().unwrap();
        let home = base.join("home");
        let (ours, own, image) = (
            base.join("ws/-dev-loop/skills"),
            home.join("MiOS/.agents/skills"),
            base.join("image"),
        );
        for skill in [
            ours.join("dev-loop"),
            ours.join("verify"),
            own.join("dev-loop"),
            own.join("pipeline"),
            image.join("head"),
        ] {
            put(skill.join("SKILL.md"), "x");
        }
        fs::create_dir_all(ours.join("not-a-skill")).unwrap();
        let (agents, claude) = (home.join(".agents/skills"), home.join(".claude/skills"));
        fs::create_dir_all(claude.join("verify")).unwrap();
        link(&image, home.join(".vibe/skills"));
        link(&base, agents.join("foreign"));
        // Ours although neither the skill nor the checkout exists any more.
        link(home.join("-dev-loop/skills/old"), agents.join("old"));
        let tree = |repo: &str, path: &str| obj! { "repo" => repo, "path" => path };
        let mut cfg = obj! {
            "roots" => arr!["${MIOS_WORKSPACE_ROOT}", "~"],
            "repo_trees" => arr![tree("-dev-loop", "skills"), tree("MiOS", ".agents/skills")],
            "image_trees" => arr![image.display().to_string()],
            "targets" => arr![".agents/skills", ".claude/skills", ".vibe/skills"],
        };
        let exports = BTreeMap::from([(
            "MIOS_WORKSPACE_ROOT".into(),
            base.join("ws").display().to_string(),
        )]);
        let names = |dir: &Path| {
            let rows = fs::read_dir(dir).unwrap();
            let mut names: Vec<_> = rows
                .map(|row| row.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names.join(" ")
        };
        project_agent_skills(&home, Some(&cfg), &exports).unwrap();
        for (dir, want) in [
            (&agents, "dev-loop foreign head pipeline verify"),
            (&claude, "dev-loop head pipeline verify"),
            (&image, "head"),
        ] {
            assert_eq!(names(dir), want, "{}", dir.display());
        }
        for dir in [&agents, &claude] {
            for (name, tree) in [("dev-loop", &ours), ("pipeline", &own)] {
                let chosen = dir.join(name).read_link().unwrap();
                assert_eq!(chosen, tree.join(name));
            }
        }
        assert!(!claude.join("verify").is_symlink());
        fs::remove_dir_all(ours.join("verify")).unwrap();
        project_agent_skills(&home, Some(&cfg), &exports).unwrap();
        assert_eq!(names(&agents), "dev-loop foreign head pipeline");
        assert_eq!(
            project_agent_skills(&home, Some(&cfg), &BTreeMap::new()),
            fail("unresolved reference in '${MIOS_WORKSPACE_ROOT}'")
        );
        cfg.put("enabled", false);
        let other = base.join("other");
        project_agent_skills(&other, Some(&cfg), &exports).unwrap();
        assert!(!other.exists());

        let (bin, local, prefix) = (base.join("bin"), base.join("local"), base.join("prefix"));
        script(&prefix.join("npm/bin/tool"), "");
        script(&prefix.join("native/owned"), "");
        let payload = "lib/node_modules/@v/tool/tool.js";
        put(local.join(payload), "");
        link(Path::new("..").join(payload), local.join("bin/tool"));
        link("/usr/bin/true", local.join("bin/other"));
        put(bin.join("tool"), "old");
        let row = |name: &str, kind: &str| obj! { "name" => name, "kind" => kind, "package" => "@v/tool" };
        let mut owned = row("owned", "native");
        owned.put("system_owned", true);
        let cfg = obj! {
            "linux_prefix" => prefix.display().to_string(),
            "tools" => arr![row("tool", "npm"), row("missing", "python"), row("tool", "cloud"), owned],
        };
        wrap(&cfg, &bin, &local).unwrap();
        assert_eq!(
            read(bin.join("tool")),
            "#!/bin/sh\n# AI-hint: Global SSOT agent entry; caller-owned native MCP configuration.\nexec /usr/libexec/mios/mios-mcp-server --launch-agent tool \"$@\"\n"
        );
        assert_eq!(mode(bin.join("tool")), 0o755);
        assert_eq!(names(&bin), "tool");
        drop_shadowing_cli(&row("other", "npm"), &local).unwrap();
        assert!(!local.join("bin/tool").is_symlink() && local.join("bin/other").is_symlink());
        assert!(local.join(payload).is_file());
    }
}
