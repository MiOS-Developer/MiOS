// AI-hint: How each agent CLI is started: head brief, launch flags, argument scanning and the native defaults.
// AI-related: usr/libexec/mios/mios-mcp-server
use super::common::*;
use mios_runtime::support::Json;
use std::{
    collections::BTreeSet,
    io::{ErrorKind, Write},
    path::Path,
};

/// Arguments and environment variables for a launch.
pub type Launch = (Vec<String>, Vec<(String, String)>);

const HEAD: &str = "[mcp.tmux.workspace.head]";

fn head_env(head: &Json) -> Res<Vec<(String, String)>> {
    let path = brief_path(head)?;
    let prefix = head
        .get("relay_id_prefix")
        .map_or(Some("head-"), Json::as_str)
        .filter(|prefix| matches("[a-z][a-z0-9-]*", prefix))
        .ok_or_else(|| format!("{HEAD}.relay_id_prefix is invalid"))?;
    let node = std::fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let host: String = match node.trim_end().split('.').next() {
        None | Some("" | "unknown") => "node".into(),
        Some(short) => short
            .to_lowercase()
            .chars()
            .map(|c| match c {
                'a'..='z' | '0'..='9' => c,
                _ => '-',
            })
            .collect(),
    };
    let role = match head.get("role") {
        None => "orchestrator".into(),
        Some(Json::Str(role)) => role.clone(),
        // As str() of the value: callers compare the text.
        Some(Json::Bool(role)) => if *role { "True" } else { "False" }.into(),
        Some(other) => other.dumps(false, false),
    };
    let mut env = vec![
        ("MIOS_AGENT_ROLE".into(), "head".into()),
        ("MIOS_HEAD_BRIEF_FILE".into(), path.into()),
        ("MIOS_HEAD_RELAY_ID".into(), format!("{prefix}{host}")),
        ("MIOS_HEAD_ROLE".into(), role),
    ];
    if head.s("skill_file").starts_with('/') {
        env.push((
            "MIOS_WORKSPACE_HEAD_SKILL".into(),
            head.s("skill_file").into(),
        ));
    }
    Ok(env)
}

fn brief_path(head: &Json) -> Res<&str> {
    match head.s("prompt_file") {
        path if path.starts_with('/') => Ok(path),
        _ => fail(format!("{HEAD}.prompt_file must be an absolute path")),
    }
}

/// The file's text with line ends as `\n`, or the error kind and its text naming the file.
fn read_text(path: &Path) -> Result<String, (ErrorKind, String)> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text.replace("\r\n", "\n").replace('\r', "\n")),
        Err(error) => {
            let text = error.to_string();
            let text = match (error.raw_os_error(), text.split_once(" (os error")) {
                (Some(code), Some((reason, _))) => {
                    format!("[Errno {code}] {reason}: '{}'", path.display())
                }
                _ => format!("{text}: '{}'", path.display()),
            };
            Err((error.kind(), text))
        }
    }
}

/// The head brief with the shared workspace contract filled in; None, said on stderr, when unreadable.
pub(super) fn load_head_brief(head: &Json) -> Res<Option<String>> {
    let path = Path::new(brief_path(head)?);
    let brief = match read_text(path) {
        Ok(text) => text.trim().to_string(),
        // Not text, or not a path at all: the configuration is wrong, not the file missing.
        Err((ErrorKind::InvalidData | ErrorKind::InvalidInput, text)) => return fail(text),
        Err((_, text)) => {
            let _ = writeln!(
                std::io::stderr(),
                "[mios-workspace] warning: head brief {} unreadable ({text}); the head starts without it",
                head.s("prompt_file")
            );
            return Ok(None);
        }
    };
    let marker = "<!-- mios:shared-workspace -->";
    if !brief.contains(marker) {
        return Ok(Some(brief));
    }
    let root = path
        .parent()
        .filter(|dir| dir.ends_with("usr/share/mios/ai"))
        .and_then(|dir| dir.ancestors().nth(4))
        .ok_or("Shared workspace prompt requires the canonical MiOS prompt directory")?;
    let identity = match read_text(&root.join("MiOS.md")) {
        Ok(text) => text,
        // A host without /MiOS.md keeps the rest of the brief.
        Err((ErrorKind::NotFound, _)) => {
            return Ok(Some(brief.replace(marker, "").trim().into()));
        }
        Err((_, text)) => return fail(text),
    };
    let (start, end) = (
        "<!-- mios:shared-workspace:start -->",
        "<!-- mios:shared-workspace:end -->",
    );
    let once = |text: &str, mark| text.matches(mark).count() == 1;
    if !(once(&brief, marker) && once(&identity, start) && once(&identity, end)) {
        return fail("Invalid shared MiOS workspace contract markers");
    }
    let after = identity.split_once(start).map_or("", |cut| cut.1);
    let workspace = after.split_once(end).map_or(after, |cut| cut.0).trim();
    if workspace.is_empty() {
        return fail("Empty shared MiOS workspace contract");
    }
    Ok(Some(brief.replace(marker, workspace)))
}

fn strings(value: &Json) -> Option<Vec<String>> {
    match value {
        Json::List(rows) => rows.iter().map(|r| r.as_str().map(Into::into)).collect(),
        _ => None,
    }
}
/// NAME's entry in the KEY table; anything else there is refused, not ignored.
fn cli_entry<'a>(head: &'a Json, key: &str, name: &str) -> Res<Option<&'a Json>> {
    match head.get(key) {
        Some(rows @ Json::Dict(_)) => Ok(rows.get(name)),
        Some(other) if other.truthy() => fail(format!("{HEAD}.{key} must be a table")),
        _ => Ok(None),
    }
}
fn launch_args(head: &Json, name: &str) -> Res<Vec<String>> {
    match cli_entry(head, "launch_args", name)? {
        None => Ok(Vec::new()),
        Some(value) => strings(value)
            .filter(|args| !args.iter().any(|a| a.contains("{prompt}")))
            .ok_or_else(|| {
                format!("{HEAD}.launch_args.{name} must be a list of strings without {{prompt}}")
                    .into()
            }),
    }
}
fn prompt_args(head: &Json, name: &str) -> Res<Vec<String>> {
    match cli_entry(head, "prompt_args", name)? {
        None => Ok(Vec::new()),
        Some(value) => strings(value)
            .ok_or_else(|| format!("{HEAD}.prompt_args.{name} must be a list of strings").into()),
    }
}
fn render(template: &[String], brief: &str) -> Vec<String> {
    template
        .iter()
        .map(|a| a.replace("{prompt}", brief))
        .collect()
}

/// (extra arguments, environment) for the head brief.
/// Arguments come only for a bare launch; the environment always does.
pub fn head_brief_args(name: &str, head: &Json, user_args: &[String]) -> Res<Launch> {
    let env = head_env(head)?;
    let template = cli_entry(head, "prompt_args", name)?;
    if !user_args.is_empty() || !template.is_some_and(Json::truthy) {
        return Ok((Vec::new(), env));
    }
    let template = prompt_args(head, name)?;
    let Some(brief) = load_head_brief(head)? else {
        return Ok((Vec::new(), env));
    };
    let mut args = launch_args(head, name)?;
    args.extend(render(&template, &brief));
    Ok((args, env))
}

/// A CLI's grammar; each list is space-separated words.
struct Spec {
    subcommands: &'static str,
    value_opts: &'static str,
    variadic_opts: &'static str,
    optional_value_opts: &'static str,
    headless_flags: &'static str,
    prompt_flag: Option<&'static str>,
    interactive_prompt_flags: &'static str,
    version_short_v: bool,
}
const NO_SPEC: Spec = Spec {
    subcommands: "",
    value_opts: "",
    variadic_opts: "",
    optional_value_opts: "",
    headless_flags: "",
    prompt_flag: None,
    interactive_prompt_flags: "",
    version_short_v: true,
};
fn has(words: &str, word: &str) -> bool {
    words.split_whitespace().any(|w| w == word)
}

fn spec(name: &str) -> Option<Spec> {
    Some(match name {
        "agy" => Spec {
            subcommands: "acp agent agents agentview changelog conversations help install login \
                logout mcp mic-serve models plugin plugins remote-control server update usage",
            value_opts: "--add-dir --agent --conversation -r --resume --effort --hub-port \
                --input-format --json-schema --log-file --mode --model --output-format \
                --print-timeout --project -p --print --prompt -i --prompt-interactive --settings",
            headless_flags: "-p --print --prompt",
            prompt_flag: Some("-i"),
            interactive_prompt_flags: "-i --prompt-interactive",
            ..NO_SPEC
        },
        "claude" => Spec {
            subcommands: "agents auth doctor install logs mcp plugin plugins remote-control \
                setup-token update",
            value_opts: "--agent --agents --append-system-prompt --append-system-prompt-file \
                --autocompact --effort --fallback-model --input-format --max-budget-usd \
                --max-turns --mcp-config --model --output-format --permission-mode \
                --permission-prompts --plugin-dir --remote-control-session-name-prefix -r \
                --resume --session-id --settings --setting-sources --system-prompt \
                --system-prompt-file",
            variadic_opts: "--add-dir --allowedTools --allowed-tools --disallowedTools \
                --disallowed-tools --tools",
            optional_value_opts: "--remote-control",
            headless_flags: "-p --print",
            ..NO_SPEC
        },
        "codex" => Spec {
            subcommands: "agents exec e review login logout mcp plugin app-server remote-control \
                completion update doctor sandbox debug resume queue archive delete \
                migrate-rollouts migrate-nfs-db unarchive fork",
            value_opts: "-c --config -m --model -p --profile -a --ask-for-approval -s --sandbox \
                -C --cd --add-dir -i --image --local-provider --enable --disable",
            version_short_v: false,
            ..NO_SPEC
        },
        "gemini" => Spec {
            subcommands: "mcp extensions extension skills skill hooks hook gemma models",
            value_opts: "-m --model -p --prompt -i --prompt-interactive -w --worktree \
                --approval-mode -r --resume --session-file --session-id --delete-session -o \
                --output-format",
            variadic_opts: "--policy --admin-policy --allowed-mcp-server-names --allowed-tools \
                -e --extensions --include-directories",
            headless_flags: "-p --prompt",
            prompt_flag: Some("-i"),
            interactive_prompt_flags: "-i --prompt-interactive",
            ..NO_SPEC
        },
        "opencode" => Spec {
            subcommands: "run upgrade update uninstall acp api debug auth mcp plugin models",
            value_opts: "--server --session -s --prompt -p --log-level --completions -m --model",
            prompt_flag: Some("--prompt"),
            interactive_prompt_flags: "-p --prompt",
            ..NO_SPEC
        },
        "copilot" => Spec {
            subcommands: "app login help init config update version workflow sessions memories \
                plugin mcp skill instruction lsp sandbox completion",
            value_opts: "--add-dir --allow-tool --deny-tool --allow-url --deny-url --model \
                --agent -i --interactive -p --prompt --resume --share \
                --max-autopilot-continues --config-dir",
            headless_flags: "-p --prompt",
            prompt_flag: Some("-i"),
            interactive_prompt_flags: "-i --interactive",
            ..NO_SPEC
        },
        "vibe" => Spec {
            subcommands: "mcp config logout help",
            value_opts: "--workdir --resume --session-id -p --prompt --output --max-turns \
                --max-price --max-tokens --agent --enabled-tools",
            headless_flags: "-p --prompt",
            version_short_v: false,
            ..NO_SPEC
        },
        "zcode" => Spec {
            subcommands: "app-server commands doctor login logout plugins plugin skills tui \
                version",
            value_opts: "-p --prompt --browser-use --surface --browser-executable --attach --cwd \
                --force-mcs --locale --mode --resume --target",
            variadic_opts: "--disallowed-tools --disallowedTools",
            headless_flags: "-p --prompt --target",
            ..NO_SPEC
        },
        "grok" => Spec {
            subcommands: "about agent agent-host ah automations bedrock clone cloud completions \
                dashboard doctor du disk-usage env export generate-rule rule help inspect leader \
                login logout mcp memory models persist plugin sessions setup team trace update \
                usage version v whoami worker worktree wrap",
            value_opts: "--add-dir --agent --agents --allow --allowedTools --allowed-tools --cwd \
                --debug-file --deny --disallowedTools --disallowed-tools --fork --model -p --print \
                --output-format --resume --worktree --worktree-ref --ref",
            optional_value_opts: "--fork",
            headless_flags: "-p --print",
            ..NO_SPEC
        },
        "cursor-agent" => Spec {
            subcommands: "login logout mcp status models help update",
            value_opts: "--api-key --api-key-file -H --header -e --endpoint -p --print \
                --output-format --mode --resume --model",
            variadic_opts: "-H --header",
            optional_value_opts: "--resume",
            headless_flags: "-p --print",
            ..NO_SPEC
        },
        _ => return None,
    })
}

const REPEATABLE: &str =
    "-c --config --add-dir --allow-tool --deny-tool --allow-url --deny-url --disable --enable";

fn is_slash_command(text: &str) -> bool {
    matches(r"/[A-Za-z][A-Za-z0-9_:-]*(?:\s(?s:.*))?", text.trim_start())
}

/// The arguments before a `--`, and the rest from it on.
fn split_options(args: &[String]) -> (&[String], &[String]) {
    args.split_at(args.iter().position(|a| a == "--").unwrap_or(args.len()))
}

pub fn is_inspection_args(name: &str, options: &[String]) -> bool {
    options.iter().any(|a| has("--help -h --version -V", a))
        || options == ["-v"]
        || options.iter().any(|a| a == "-v") && spec(name).is_some_and(|s| s.version_short_v)
}

fn head_prompt(prompt: &str, brief: &str) -> String {
    if is_slash_command(prompt) {
        format!("{}\n\n{brief}", prompt.trim_start())
    } else {
        format!("{brief}\n\nOperator instruction:\n{prompt}")
    }
}

#[derive(Default)]
struct Scan<'a> {
    headless: bool,
    subcommand: Option<&'a str>,
    flags: BTreeSet<&'a str>,
    pairs: BTreeSet<(&'a str, &'a str)>,
    /// Where prompts given by flag are; true for one written `--flag=prompt`.
    slots: Vec<(bool, usize)>,
    positional: Vec<usize>,
}

/// `--flag=value`
fn long_pair(tok: &str) -> Option<(&str, &str)> {
    tok.split_once('=').filter(|_| tok.starts_with("--"))
}
/// The value in `-cVALUE`, for FLAG `-c`.
fn attached<'a>(tok: &'a str, flag: &str) -> Option<&'a str> {
    tok.strip_prefix(flag).filter(|rest| !rest.is_empty())
}

fn scan<'a>(name: &str, spec: &Spec, options: &'a [String]) -> Scan<'a> {
    let mut found = Scan::default();
    let mut i = 0;
    while let Some(tok) = options.get(i).map(String::as_str) {
        let next = options.get(i + 1).map(String::as_str);
        i += 1;
        if has(spec.headless_flags, long_pair(tok).map_or(tok, |p| p.0))
            || has(spec.headless_flags, "-p") && attached(tok, "-p").is_some()
        {
            found.headless = true;
            return found;
        }
        if !tok.starts_with('-') || tok == "-" {
            if found.positional.is_empty() && found.slots.is_empty() && has(spec.subcommands, tok) {
                found.subcommand = Some(tok);
                return found;
            }
            if name != "opencode" || !Path::new(tok).is_dir() {
                found.positional.push(i - 1);
            }
        } else if let Some((flag, value)) = long_pair(tok) {
            found.flags.insert(flag);
            found.pairs.insert((flag, value));
            if flag == "--model" {
                found.flags.insert("-m");
            }
            if has(spec.interactive_prompt_flags, flag) {
                found.slots.push((true, i - 1));
            }
        } else if name == "codex" && attached(tok, "-c").is_some() {
            found.flags.insert("-c");
            found.pairs.insert(("-c", &tok[2..]));
        } else {
            found.flags.insert(tok);
            if has(spec.optional_value_opts, tok) {
                if let Some(value) =
                    next.filter(|n| !n.starts_with(['-', '/']) && !n.contains(char::is_whitespace))
                {
                    found.pairs.insert((tok, value));
                    i += 1;
                }
            } else if has(spec.variadic_opts, tok) {
                let dirs = has("--add-dir --include-directories", tok);
                let paths = dirs || has("--policy --admin-policy", tok);
                let first = i;
                while let Some(value) = options.get(i).map(String::as_str) {
                    let path = Path::new(value);
                    let is_path = paths && if dirs { path.is_dir() } else { path.exists() };
                    // A path option's list ends at the first word that is no path: that is the prompt.
                    if value.starts_with('-')
                        || !is_path && (is_slash_command(value) || paths && i > first)
                    {
                        break;
                    }
                    found.pairs.insert((tok, value));
                    i += 1;
                }
            } else if has(spec.value_opts, tok) {
                match tok {
                    "-m" => found.flags.insert("--model"),
                    "--model" => found.flags.insert("-m"),
                    _ => false,
                };
                if let Some(value) = next {
                    found.pairs.insert((tok, value));
                    if has(spec.interactive_prompt_flags, tok) {
                        found.slots.push((false, i));
                    }
                    i += 1;
                }
            }
        }
    }
    found
}

/// LAUNCH without the flags the caller already gave; a repeatable flag goes only with the same value.
fn dedupe(launch: &[String], given: &Scan, value_opts: &str) -> Vec<String> {
    let mut kept = Vec::new();
    let mut rest = launch;
    while let Some(tok) = rest.first() {
        let mut size = 1;
        let mut skip = false;
        if tok.starts_with('-') && tok != "-" {
            let (flag, value) = match long_pair(tok) {
                Some((flag, value)) => (flag, Some(value)),
                None => {
                    let value = rest
                        .get(1)
                        .filter(|v| has(value_opts, tok) && !v.starts_with('-'));
                    size += usize::from(value.is_some());
                    (tok.as_str(), value.map(String::as_str))
                }
            };
            skip = if has(REPEATABLE, flag) {
                value.is_some_and(|value| given.pairs.contains(&(flag, value)))
            } else {
                given.flags.contains(flag)
            };
        }
        let (item, after) = rest.split_at(size);
        if !skip {
            kept.extend_from_slice(item);
        }
        rest = after;
    }
    kept
}

pub fn is_headless_invocation(name: &str, user_args: &[String]) -> bool {
    let Some(spec) = spec(name) else {
        return false;
    };
    let found = scan(name, &spec, split_options(user_args).0);
    found.headless
        || match name {
            "opencode" => found.subcommand == Some("run"),
            "codex" => found
                .subcommand
                .is_some_and(|sub| has("exec e app-server review", sub)),
            _ => false,
        }
}

/// (final arguments, head environment)
pub fn prepare_agent_launch_argv(
    name: &str,
    _row: &Json,
    user_args: &[String],
    head_cfg: &Json,
    is_head: bool,
) -> Res<Launch> {
    let env = if is_head {
        head_env(head_cfg)?
    } else {
        Vec::new()
    };
    let args = user_args.to_vec();
    let (options, tail) = split_options(user_args);
    if is_inspection_args(name, options) {
        return Ok((args, env));
    }
    let Some(spec) = spec(name) else {
        if is_head && args.is_empty() {
            return head_brief_args(name, head_cfg, &args);
        }
        return Ok((args, env));
    };
    let found = scan(name, &spec, options);
    let prompted = !found.positional.is_empty() || !found.slots.is_empty();
    if found.headless || found.subcommand.is_some() || !tail.is_empty() && !prompted {
        return Ok((args, env));
    }
    let words: Vec<&str> = found
        .positional
        .iter()
        .map(|at| options[*at].as_str())
        .collect();
    let prompt = words.join(" ");
    // OPTIONS with PUT where the first prompt word was and the other prompt words gone.
    let in_place = |put: Vec<String>| {
        let mut put = Some(put);
        let mut out = Vec::new();
        for (at, tok) in options.iter().enumerate() {
            if found.positional.contains(&at) {
                out.extend(put.take().unwrap_or_default());
            } else {
                out.push(tok.clone());
            }
        }
        [&out, tail].concat()
    };
    let unbriefed = || match spec.prompt_flag {
        Some(flag) if !found.positional.is_empty() && found.slots.is_empty() => {
            in_place(vec![flag.into(), prompt.clone()])
        }
        _ => args.clone(),
    };
    if !is_head {
        return Ok((unbriefed(), env));
    }

    let mut launch = launch_args(head_cfg, name)?;
    let template = prompt_args(head_cfg, name)?;
    if let Some((last, before)) = template.split_last() {
        if prompted && last == "{prompt}" && before != ["-i"] && before != ["--prompt"] {
            launch.extend(before.iter().filter(|a| !a.contains("{prompt}")).cloned());
        }
    }
    let mut launch = dedupe(&launch, &found, spec.value_opts);
    let Some(brief) = load_head_brief(head_cfg)? else {
        return Ok((unbriefed(), env));
    };
    let argv = if !prompted {
        [options, &launch, &render(&template, &brief), tail].concat()
    } else if name == "claude" {
        if !found.flags.contains("--append-system-prompt")
            && !found.flags.contains("--system-prompt")
        {
            launch.extend(["--append-system-prompt".into(), brief]);
        }
        let (before, after) = options.split_at(found.positional[0]);
        [before, &launch, after, tail].concat()
    } else if !has("agy codex gemini opencode copilot", name) {
        [options, &launch, tail].concat()
    } else if found.slots.is_empty() {
        launch.extend(spec.prompt_flag.map(Into::into));
        launch.push(head_prompt(&prompt, &brief));
        in_place(launch)
    } else {
        let mut options = options.to_vec();
        for (joined, at) in &found.slots {
            options[*at] = match long_pair(&options[*at]).filter(|_| *joined) {
                Some((flag, value)) => format!("{flag}={}", head_prompt(value, &brief)),
                None => head_prompt(&options[*at], &brief),
            };
        }
        [&options, &launch, tail].concat()
    };
    Ok((argv, env))
}

/// The cloud selector opens its own task browser, which must never get the local head brief as text.
pub fn interactive_cloud_args(name: &str, argv: &[String], head_args: &[String]) -> Vec<String> {
    if name != "codex-cloud" {
        return [argv, head_args].concat();
    }
    match argv {
        [only] if has("--version -v -V", only) => argv.to_vec(),
        [first, ..] if first == "cloud" => argv.to_vec(),
        _ => [&["cloud".to_string()], argv].concat(),
    }
}

/// (backend, arguments): native unless the arguments or the configuration choose MiOS.
pub fn codex_launch_policy(
    name: &str,
    argv: &[String],
    configured_provider: Option<&str>,
    default_model: &str,
) -> Res<(String, Vec<String>)> {
    if !has("codex codex-cloud", name) {
        return fail("Codex policy called for another harness");
    }
    let options = split_options(argv).0;
    let (mut model, mut provider, mut subcommand) = (None, None, None);
    let mut i = 0;
    while let Some(item) = options.get(i).map(String::as_str) {
        let next = options.get(i + 1);
        i += 1;
        let pair =
            if let (true, Some(value)) = (has("-c --config -m --model -p --profile", item), next) {
                i += 1;
                Some((item, value.as_str()))
            } else if let Some(value) = attached(item, "-c") {
                Some(("-c", value))
            } else {
                long_pair(item)
            };
        match pair {
            Some(("-c" | "--config", setting)) => {
                if let Some((key, raw)) = setting.split_once('=') {
                    let value = raw.trim().trim_matches(['"', '\'']);
                    match key.trim() {
                        "model" => model = Some(value),
                        "model_provider" => provider = Some(value),
                        _ => {}
                    }
                }
            }
            Some(("-m" | "--model", value)) => model = Some(value),
            None if !item.starts_with('-') => {
                subcommand.get_or_insert(item);
            }
            _ => {}
        }
    }
    let oss = options
        .iter()
        .any(|a| has("--oss --local-provider", a) || a.starts_with("--local-provider="));
    if name == "codex-cloud" || subcommand == Some("cloud") || oss {
        return Ok(("native".into(), argv.to_vec()));
    }
    let mut argv = argv.to_vec();
    if provider.is_none()
        && model.is_some_and(|m| m == "mios-ai" || m == "MiOS AI" || m == default_model)
    {
        argv.splice(0..0, ["-c".into(), r#"model_provider="mios""#.into()]);
        provider = Some("mios");
    }
    let chosen = provider.filter(|p| !p.is_empty()).or(configured_provider);
    let backend = if chosen == Some("mios") {
        "local"
    } else {
        "native"
    };
    Ok((backend.into(), argv))
}

/// Drops OPENAI_BASE_URL and OPENAI_API_BASE from this process when they name ENDPOINT.
/// An endpoint set to anything else is the operator's and stays.
pub fn clear_mios_openai_override(endpoint: &str) {
    for key in ["OPENAI_BASE_URL", "OPENAI_API_BASE"] {
        if env(key).is_some_and(|v| v.trim_end_matches('/') == endpoint.trim_end_matches('/')) {
            std::env::remove_var(key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obj;

    /// The words of a list written with "|" between them.
    fn words(list: &str) -> Vec<String> {
        let words = list.split('|').filter(|word| !word.is_empty());
        words.map(String::from).collect()
    }
    fn rows(table: &str) -> Vec<Vec<Json>> {
        let Json::List(rows) = strict_json(table).unwrap() else {
            panic!("not a list")
        };
        let cells = |row| match row {
            Json::List(cells) => cells,
            _ => panic!("not a row"),
        };
        rows.into_iter().map(cells).collect()
    }
    fn head(path: &Path) -> Json {
        obj! {
            "prompt_file" => path.display().to_string(),
            "skill_file" => "/s.md",
            "launch_args" => obj! {
                "claude" => ["--model", "fable", "--effort", "high", "--remote-control"],
                "opencode" => ["-m", "o"],
            },
            "prompt_args" => obj! {
                "agy" => ["-i", "{prompt}"],
                "codex" => ["--disable", "daemon_auto_start", "{prompt}"],
                "claude" => ["--append-system-prompt", "{prompt}", "Go"],
                "gemini" => ["-i", "{prompt}"],
                "opencode" => ["--prompt", "{prompt}"],
                "copilot" => ["-i", "{prompt}"],
            },
        }
    }

    /// [CLI, is head, arguments, what the Python launched]
    const LAUNCHES: &str = r#"[
["agy", true, [], ["-i", "BRIEF"]],
["claude", true, [], ["--model", "fable", "--effort", "high", "--remote-control", "--append-system-prompt", "BRIEF", "Go"]],
["vibe", true, ["fix"], ["fix"]],
["agy", true, ["--remote-control"], ["--remote-control", "-i", "BRIEF"]],
["claude", true, ["--model=o", "fix", "it"], ["--model=o", "--effort", "high", "--remote-control", "--append-system-prompt", "BRIEF", "fix", "it"]],
["claude", true, ["--add-dir", "/tmp", "Fix it"], ["--add-dir", "/tmp", "--model", "fable", "--effort", "high", "--remote-control", "--append-system-prompt", "BRIEF", "Fix it"]],
["claude", true, ["--append-system-prompt", "c", "--remote-control", "s", "/go x"], ["--append-system-prompt", "c", "--remote-control", "s", "--model", "fable", "--effort", "high", "/go x"]],
["codex", true, ["--disable", "daemon_auto_start", "/go x"], ["--disable", "daemon_auto_start", "/go x\n\nBRIEF"]],
["codex", true, ["fix", "-m", "x", "it", "--", "z"], ["--disable", "daemon_auto_start", "BRIEF\n\nOperator instruction:\nfix it", "-m", "x", "--", "z"]],
["codex", true, ["-m", "x", "--", "--help"], ["-m", "x", "--", "--help"]],
["gemini", true, ["--policy", "/tmp", "/go x"], ["--policy", "/tmp", "-i", "/go x\n\nBRIEF"]],
["opencode", true, ["/tmp"], ["/tmp", "-m", "o", "--prompt", "BRIEF"]],
["opencode", true, ["--model", "x"], ["--model", "x", "--prompt", "BRIEF"]],
["claude", true, ["--remote-control", "/go"], ["--remote-control", "--model", "fable", "--effort", "high", "--append-system-prompt", "BRIEF", "/go"]],
["agy", true, ["-i", "fix", "models"], ["-i", "BRIEF\n\nOperator instruction:\nfix", "models"]],
["opencode", false, ["/tmp", "/go x"], ["/tmp", "--prompt", "/go x"]],
["opencode", false, ["/tmp"], ["/tmp"]],
["opencode", false, ["/go x"], ["--prompt", "/go x"]],
["opencode", false, ["--model", "x", "/go x"], ["--model", "x", "--prompt", "/go x"]],
["agy", false, ["--model", "x", "/go x"], ["--model", "x", "-i", "/go x"]],
["gemini", false, ["--model", "x", "/go x"], ["--model", "x", "-i", "/go x"]],
["copilot", false, ["--model", "x", "/go x"], ["--model", "x", "-i", "/go x"]],
["gemini", false, ["--include-directories", "/tmp", "/go x"], ["--include-directories", "/tmp", "-i", "/go x"]],
["gemini", false, ["--policy", "/dev/null", "/go x"], ["--policy", "/dev/null", "-i", "/go x"]],
["agy", false, ["--model", "x", "fix", "--mode", "y", "it"], ["--model", "x", "-i", "fix it", "--mode", "y"]],
["copilot", true, ["--interactive=/go x"], ["--interactive=/go x\n\nBRIEF"]],
["copilot", true, ["-i", "fix"], ["-i", "BRIEF\n\nOperator instruction:\nfix"]],
["agy", true, ["-pfoo"], ["-pfoo"]],
["gemini", false, ["mcp", "list"], ["mcp", "list"]],
["other", true, ["x"], ["x"]],
["agy", true, ["-v", "x"], ["-v", "x"]]
]"#;

    /// With the shipped head. [CLI, is head, arguments, first words, runs of words that occur once, last words]
    const SHIPPED: &str = r#"[
["agy", true, [], ["-i", "BRIEF"], [], []],
["claude", true, [], [], [["--remote-control"], ["--append-system-prompt", "BRIEF"]], []],
["codex", true, [], [], [["BRIEF"]], []],
["gemini", true, [], [], [["BRIEF"]], []],
["opencode", true, [], [], [["BRIEF"]], []],
["copilot", true, [], [], [["BRIEF"]], []],
["agy", true, ["--remote-control"], ["--remote-control", "-i"], [["BRIEF"], ["--remote-control"]], []],
["claude", true, ["--remote-control"], [], [["BRIEF"], ["--append-system-prompt"], ["--remote-control"]], []],
["codex", true, ["--model", "o3"], [], [["BRIEF"], ["--model"], ["o3"]], []],
["gemini", true, ["--model", "pro"], [], [["BRIEF"], ["--model"], ["pro"]], []],
["opencode", true, ["--model", "local/x"], [], [["BRIEF"], ["--model"], ["local/x"]], []],
["copilot", true, ["--allow-all"], [], [["BRIEF"], ["--allow-all"]], []],
["agy", true, ["/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["agy", true, ["-i", "/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["gemini", true, ["/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["gemini", true, ["-i", "/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["copilot", true, ["/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["copilot", true, ["-i", "/go x"], [], [["-i", "/go x\n\nBRIEF"]], []],
["opencode", true, ["/go x"], [], [["--prompt", "/go x\n\nBRIEF"]], []],
["opencode", true, ["--prompt", "/go x"], [], [["--prompt", "/go x\n\nBRIEF"]], []],
["codex", true, ["/go x"], ["--disable", "daemon_auto_start", "/go x\n\nBRIEF"], [], ["/go x\n\nBRIEF"]],
["codex", true, ["--disable", "daemon_auto_start", "/go x"], ["--disable", "daemon_auto_start", "/go x\n\nBRIEF"], [["--disable"], ["daemon_auto_start"]], []],
["agy", true, ["Fix plain bug"], ["-i", "BRIEF\n\nOperator instruction:\nFix plain bug"], [], []],
["claude", true, ["/go x"], [], [["--append-system-prompt", "BRIEF"]], ["/go x"]],
["claude", true, ["--append-system-prompt", "custom", "/go x"], [], [["--append-system-prompt"], ["--append-system-prompt", "custom"]], ["/go x"]],
["claude", true, ["--add-dir", "/tmp", "/usr", "--tools", "Read", "Edit", "--remote-control", "/go x"], [], [["--remote-control"], ["--append-system-prompt"]], ["/go x"]],
["claude", true, ["--remote-control", "my-session", "/go x"], ["--remote-control", "my-session"], [["--remote-control"], ["--append-system-prompt"]], ["/go x"]],
["claude", true, ["--add-dir", "/tmp", "Fix it"], ["--add-dir", "/tmp"], [["--append-system-prompt"]], ["Fix it"]],
["gemini", true, ["--include-directories", "/tmp", "/go x"], ["--include-directories", "/tmp", "-i", "/go x\n\nBRIEF"], [], []],
["gemini", true, ["--policy", "FILE", "/go x"], ["--policy", "FILE", "-i", "/go x\n\nBRIEF"], [], []]
]"#;
    /// Launched as given, by a head and by a worker.
    const UNCHANGED: &str = "agy|--prompt|headless
agy|-p|headless
agy|-v
agy|remote-control
gemini|--prompt|headless
copilot|--prompt|headless
claude|-p|headless
claude|--help
opencode|run|task
codex|exec|task
agy|--|--help
agy|--|/go
codex|-m|x|--|--help";

    /// [key of the head's table, value, why it is refused]
    const REFUSED: &str = r#"[
["prompt_file", ["x"], "prompt_file must be an absolute path"],
["prompt_file", "relative.md", "prompt_file must be an absolute path"],
["relay_id_prefix", "Bad x", "relay_id_prefix is invalid"],
["prompt_args", {"agy": "{prompt}"}, "prompt_args.agy must be a list of strings"],
["prompt_args", ["-i"], "prompt_args must be a table"],
["launch_args", ["--x"], "launch_args must be a table"],
["launch_args", {"agy": "--model x"}, "launch_args.agy must be a list of strings without {prompt}"],
["launch_args", {"agy": ["{prompt}"]}, "launch_args.agy must be a list of strings without {prompt}"]
]"#;

    #[test]
    fn launches_match_the_python_and_a_bad_head_is_refused() {
        the_shipped_head_settings_seed_every_catalogued_cli();
        let root = tempfile::tempdir().unwrap();
        let stray = root.path().join("head.md");
        std::fs::write(&stray, " BRIEF\r\n").unwrap();
        let launch = |name: &str, args: &[String], head: &Json, is_head| {
            prepare_agent_launch_argv(name, &Json::Null, args, head, is_head)
        };
        for row in rows(LAUNCHES) {
            let (name, is_head) = (row[0].as_str().unwrap(), row[1].truthy());
            let args = strings(&row[2]).unwrap();
            let (argv, env) = launch(name, &args, &head(&stray), is_head).unwrap();
            assert_eq!(argv, strings(&row[3]).unwrap(), "{name} {args:?}");
            let keys: Vec<&str> = env.iter().map(|(key, _)| key.as_str()).collect();
            let all = [
                "MIOS_AGENT_ROLE",
                "MIOS_HEAD_BRIEF_FILE",
                "MIOS_HEAD_RELAY_ID",
                "MIOS_HEAD_ROLE",
                "MIOS_WORKSPACE_HEAD_SKILL",
            ];
            let want = if is_head { &all[..] } else { &[] };
            assert_eq!(keys, want, "{name} {args:?}");
        }

        let prompts = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../usr/share/mios/ai");
        let prompts = std::fs::canonicalize(prompts).unwrap();
        let file = prompts.join("head-orchestrator.md").display().to_string();
        let shipped = vendor("mcp.tmux.workspace.head").with(&obj! { "prompt_file" => &file });
        let brief = load_head_brief(&shipped).unwrap().unwrap();
        for row in rows(SHIPPED) {
            let (name, is_head) = (row[0].as_str().unwrap(), row[1].truthy());
            let list = |list: &Json| -> Vec<String> {
                let words = strings(list).unwrap().into_iter();
                words
                    .map(|w| w.replace("BRIEF", &brief).replace("FILE", &file))
                    .collect()
            };
            let args = list(&row[2]);
            let (argv, env) = launch(name, &args, &shipped, is_head).unwrap();
            let marks = ["MIOS_AGENT_ROLE", "MIOS_HEAD_BRIEF_FILE"].map(|key| {
                env.iter()
                    .find(|row| row.0 == key)
                    .map(|row| row.1.as_str())
            });
            assert_eq!(marks, [Some("head"), Some(&*file)], "{name} {args:?}");
            assert!(
                argv.starts_with(&list(&row[3])),
                "{name} {args:?}: {argv:?}"
            );
            assert!(argv.ends_with(&list(&row[5])), "{name} {args:?}: {argv:?}");
            let Json::List(runs) = &row[4] else {
                panic!("not a list")
            };
            for run in runs {
                let run = list(run);
                let seen = argv
                    .windows(run.len())
                    .filter(|words| *words == run)
                    .count();
                assert_eq!(seen, 1, "{name} {args:?}: {run:?} in {argv:?}");
            }
        }
        let folder = words("/tmp");
        let briefed = launch("opencode", &folder, &shipped, true).unwrap().0;
        assert_eq!(briefed, ["/tmp", "--prompt", &brief]);
        for row in UNCHANGED.lines() {
            let (name, args) = row.split_once('|').unwrap();
            let args = words(args);
            for is_head in [true, false] {
                let argv = launch(name, &args, &shipped, is_head).unwrap().0;
                assert_eq!(argv, args, "{row} {is_head}");
            }
        }

        // The shared contract is filled in from MiOS.md, which the first row does not have.
        let dir = root.path().join("usr/share/mios/ai");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("head.md");
        std::fs::write(&path, "A <!-- mios:shared-workspace -->").unwrap();
        let load = |path: &Path| load_head_brief(&head(path)).map_err(|e| e.to_string());
        for (identity, want) in [
            ("", Ok("A")),
            ("x<S> shared\n<E>y", Ok("A shared")),
            (
                "<S><S>a<E>",
                Err("Invalid shared MiOS workspace contract markers"),
            ),
            ("<S> <E>", Err("Empty shared MiOS workspace contract")),
        ] {
            if !identity.is_empty() {
                let text = identity
                    .replace("<S>", "<!-- mios:shared-workspace:start -->")
                    .replace("<E>", "<!-- mios:shared-workspace:end -->");
                std::fs::write(root.path().join("MiOS.md"), text).unwrap();
            }
            let want = want.map(|brief| Some(brief.into())).map_err(String::from);
            assert_eq!(load(&path), want, "{identity}");
        }
        std::fs::copy(&path, &stray).unwrap();
        let why = load(&stray).unwrap_err();
        assert!(why.contains("canonical MiOS prompt directory"), "{why}");
        std::fs::write(&stray, b"\xff").unwrap();
        assert!(load(&stray).is_err(), "not UTF-8");

        // Without a brief the environment is still set.
        let gone = head(Path::new("/nonexistent/brief.md"));
        let (args, env) = head_brief_args("claude", &gone, &[]).unwrap();
        assert!(args.is_empty() && env[0] == ("MIOS_AGENT_ROLE".into(), "head".into()));
        let fix = words("fix|it");
        assert_eq!(
            launch("agy", &fix, &gone, true).unwrap().0,
            ["-i", "fix it"]
        );
        for row in rows(REFUSED) {
            let (key, want) = (row[0].as_str().unwrap(), row[2].as_str().unwrap());
            let mut bad = gone.clone();
            bad.put(key, row[1].clone());
            let why = launch("agy", &[], &bad, true).unwrap_err().to_string();
            assert_eq!(why, format!("{HEAD}.{want}"), "{key}");
            // The same with a brief that can be read.
            let mut bad = head(Path::new(&file));
            bad.put(key, row[1].clone());
            let why = head_brief_args("agy", &bad, &[]).unwrap_err().to_string();
            assert_eq!(why, format!("{HEAD}.{want}"), "{key}");
        }
        let mut odd = gone.clone();
        odd.put("role", true);
        let (_, env) = head_brief_args("", &odd, &fix).unwrap();
        assert!(env.contains(&("MIOS_HEAD_ROLE".into(), "True".into())));
        odd.put("prompt_file", "/x\0y");
        assert!(launch("agy", &fix, &odd, true).is_err(), "NUL in the path");
    }

    /// Any catalogued CLI can be the head, and the shipped settings give each its brief.
    fn the_shipped_head_settings_seed_every_catalogued_cli() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml")).unwrap();
        let vendor = from_toml(&toml::from_str(&text).unwrap());
        let space = vendor.at("mcp.tmux.workspace").unwrap();
        let mut head = space.get("head").unwrap().clone();
        let file = root.join(head.s("prompt_file").trim_start_matches('/'));
        let brief = std::fs::read_to_string(&file).unwrap().trim().to_owned();
        head.put("prompt_file", file.display().to_string());
        assert_eq!(head.s("role"), "orchestrator");
        let tools = vendor.at("agent_cli").unwrap().list("tools");
        let seeded = head.get("prompt_args").unwrap();
        for (name, _) in seeded.rows() {
            assert!(tools.iter().any(|row| row.s("name") == name), "{name}");
        }
        let help = words("--help");
        for row in tools {
            let name = row.s("name");
            let bare = head_brief_args(name, &head, &[]).unwrap();
            let get = |key: &str| &bare.1.iter().find(|(k, _)| k == key).unwrap().1;
            assert_eq!(get("MIOS_AGENT_ROLE"), "head", "{name}");
            assert!(get("MIOS_HEAD_RELAY_ID").starts_with(head.s("relay_id_prefix")));
            assert_eq!(get("MIOS_HEAD_BRIEF_FILE"), head.s("prompt_file"), "{name}");
            assert_eq!(bare.0.contains(&brief), seeded.has(name), "{name}");
            assert_eq!(bare.0.is_empty(), !seeded.has(name), "{name}");
            let launch = |args: &[String]| prepare_agent_launch_argv(name, row, args, &head, true);
            assert_eq!(launch(&[]).unwrap(), bare, "{name}");
            // An explicit `mios agent NAME ARGS` is never rewritten.
            assert!(head_brief_args(name, &head, &help).unwrap().0.is_empty());
            assert_eq!(launch(&help).unwrap().0, help, "{name}");
        }
        let launch = |args: &[String]| {
            let (args, _) =
                prepare_agent_launch_argv("agy", &Json::Null, args, &head, true).unwrap();
            args
        };
        let connected = launch(&words("--remote-control"));
        assert_eq!(connected, ["--remote-control", "-i", &brief]);
        let team = launch(&words("/teamwork Fix it"));
        assert_eq!(team[0], "-i");
        assert!(team[1].starts_with(&format!("/teamwork Fix it\n\n{brief}")));

        // This head takes its brief as a system prompt and then a first turn; its workers do not.
        let (args, _) = head_brief_args("claude", &head, &[]).unwrap();
        let flags = launch_args(&head, "claude").unwrap();
        assert_eq!(flags[..2], ["--model", "fable"]);
        let rest = args.strip_prefix(&flags[..]).unwrap();
        assert_eq!(rest[..2], ["--append-system-prompt", &brief]);
        assert!(rest.len() == 3 && !rest[2].contains("{prompt}"));
        let worker = strings(space.at("worker_prompt_args.claude").unwrap()).unwrap();
        assert_eq!(worker, ["{prompt}"]);
        assert_ne!(prompt_args(&head, "claude").unwrap(), worker);
    }

    /// Runs again in a child of its own for the last part, which changes the process environment.
    #[test]
    fn arguments_choose_the_mode_and_the_route() {
        if env("ARGV_TEST_CHILD").is_some() {
            clear_mios_openai_override("http://127.0.0.1:1/v1");
            assert_eq!(env("OPENAI_BASE_URL"), None);
            let other = env("OPENAI_API_BASE");
            assert_eq!(other.as_deref(), Some("http://127.0.0.1:2/v1"));
            let gone = head(Path::new("/nonexistent/brief.md"));
            head_brief_args("claude", &gone, &[]).unwrap();
            return;
        }
        for (name, args, headless, inspection) in [
            ("agy", "--add-dir|-p|-px", true, false),
            ("codex", "-p|work|exec", true, false),
            ("codex", "fix|exec", false, false),
            ("opencode", "-p|x", false, false),
            ("codex", "-v|x", false, false),
            ("agy", "-v|x", false, true),
            ("other", "-p|--help", false, true),
        ] {
            let list = words(args);
            let found = (
                is_headless_invocation(name, &list),
                is_inspection_args(name, &list),
            );
            assert_eq!(found, (headless, inspection), "{name} {args}");
        }
        let mios = r#"-c|model_provider="mios"|"#;
        for (args, configured, backend, added) in [
            ("-m|mios-ai|hi", None, "local", mios),
            (
                r#"-cmodel="def"|-c|model_provider=x"#,
                Some("mios"),
                "native",
                "",
            ),
            ("hi", Some("mios"), "local", ""),
            ("--oss", Some("mios"), "native", ""),
            ("--|-m|def", None, "native", ""),
            ("--config=model_provider = 'mios'", None, "local", ""),
        ] {
            let (chose, argv) =
                codex_launch_policy("codex", &words(args), configured, "def").unwrap();
            let want = words(&format!("{added}{args}"));
            assert_eq!((chose.as_str(), argv), (backend, want), "{args}");
        }
        assert!(codex_launch_policy("agy", &[], None, "def").is_err());
        for (name, args, want) in [
            ("codex-cloud", "-V", "-V"),
            ("codex-cloud", "cloud|x", "cloud|x"),
            ("codex-cloud", "", "cloud"),
            ("c", "a", "a|H"),
        ] {
            let argv = interactive_cloud_args(name, &words(args), &words("H"));
            assert_eq!(argv, words(want), "{name} {args}");
        }

        // Only an inherited MiOS route is dropped.
        let own = "front::argv::tests::arguments_choose_the_mode_and_the_route";
        let done = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", own])
            .env("ARGV_TEST_CHILD", "1")
            .env("OPENAI_BASE_URL", "http://127.0.0.1:1/v1/")
            .env("OPENAI_API_BASE", "http://127.0.0.1:2/v1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&done.stdout);
        assert!(done.status.success() && text.contains("1 passed"), "{text}");
        let said = String::from_utf8_lossy(&done.stderr);
        assert!(
            said.contains("head brief /nonexistent/brief.md unreadable"),
            "{said}"
        );
    }
}
