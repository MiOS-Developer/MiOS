// AI-hint: Turns a tool name and its arguments into the shell command line the launcher broker runs, confined when its verb asks for that.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py, src/mios-rs/mios-agent-pipe/src/dispatch/mod.rs, src/mios-rs/mios-agent-pipe/src/context/template.rs, src/mios-rs/mios-agent-pipe/src/access/sandbox.rs
use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::Stdio,
    sync::{Arc, LazyLock},
};

use base64::{engine::general_purpose::STANDARD, Engine};
use regex::{Captures, Regex};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use super::verbcatalog::VerbCatalog;
use crate::{
    access::sandbox::{
        resolve_profile, sandbox_exec_prefix, sanitize_child_env, workspace_path, SandboxProfile,
    },
    app::App,
    argval::{arg_with_synonyms, strip},
    context::template::template_to_cmd,
    kernel::config::env_str,
    py,
    server::settings::Settings,
};

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|e| unreachable!("a fixed pattern: {e}"))
}

/// `shlex.quote`
fn quote(text: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(safe) {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r#"'"'"'"#))
    }
}

/// How the verb is confined: by its permission tier, unless it names a `sandbox_profile`.
pub(crate) fn sandbox_profile(app: &Arc<App>, tool: &str) -> SandboxProfile {
    let catalog = app.part::<VerbCatalog>();
    let verb = &catalog.verbs[tool];
    let tier = verb
        .get("permission")
        .map_or_else(|| "read".to_owned(), |tier| py::str(tier).to_lowercase());
    let explicit = py::str_or_empty(&verb["sandbox_profile"]);
    resolve_profile(&tier, Some(explicit.as_str()).filter(|e| !e.is_empty()))
}

/// The command as the broker gets it: in the session's own runtime directory when that is switched on, and behind
/// `mios-sandbox-exec` only when enforcement is on and the verb itself asks for a profile. Its tier alone must not:
/// that would break launching and window control.
pub(crate) async fn sandbox_wrap_cmd(
    app: &Arc<App>,
    tool: &str,
    mut cmd: String,
    profile: &SandboxProfile,
    session_id: Option<&str>,
) -> String {
    let settings = app.part::<Settings>();
    let catalog = app.part::<VerbCatalog>();
    let verb = &catalog.verbs[tool];
    // Judge the command itself, never its arguments: an agent chooses those.
    let own_text = match py::str_or_empty(&verb["cmd"]) {
        template if template.is_empty() => cmd.split_whitespace().next().unwrap_or("").to_owned(),
        template => template,
    };
    let self_confined = settings
        .sandbox_self_confined
        .iter()
        .any(|own| own_text.contains(*own));
    let cephfs = env_str(app, "MIOS_STORAGE_CEPHFS_ENABLE", "false").to_lowercase();
    if ["true", "1", "yes", "on"].contains(&cephfs.as_str()) {
        let dir = session_runtime_dir(app, session_id).await;
        cmd = format!("XDG_RUNTIME_DIR={dir} {cmd}");
    }
    if !settings.sandbox_enforce
        || !py::truthy(&verb["sandbox_profile"])
        || !profile.confined()
        || self_confined
    {
        return cmd;
    }
    let workspace = workspace_path(tool, &py::uuid_hex());
    // One shell inside the sandbox runs the whole line; appended bare, only the first command of a pipe or list
    // would be confined.
    let mut line = sandbox_exec_prefix(profile, Some(&workspace));
    line.extend(["bash".into(), "-c".into(), cmd]);
    let line: Vec<String> = line.iter().map(|part| quote(part)).collect();
    line.join(" ")
}

/// Named by a digest, so that no session id can reach outside it or into the shell line.
async fn session_runtime_dir(app: &Arc<App>, session_id: Option<&str>) -> String {
    let session = session_id
        .filter(|id| !id.is_empty())
        .map_or_else(py::uuid_hex, str::to_owned);
    let digest = format!("{:x}", Sha256::digest(session));
    let name = format!("session-{}", &digest[..32]);
    // SAFETY: getuid has no failure mode.
    let dir = format!("/run/user/{}/{name}", unsafe { libc::getuid() });
    let made = tokio::process::Command::new("systemd-run")
        .args(["--user", "--scope", "-p"])
        .arg(format!("RuntimeDirectory={name}"))
        .arg("true")
        .env_clear()
        .envs(sanitize_child_env(app.env()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await;
    if made.is_err() && tokio::fs::create_dir_all(&dir).await.is_ok() {
        let private = std::fs::Permissions::from_mode(0o700);
        let _ = tokio::fs::set_permissions(&dir, private).await;
    }
    dir
}

/// Container commands in a script as this host runs them: podman, the agents' container, no terminal, and `true` in
/// place of an interactive shell, which would wait for ever.
fn normalize_container_exec(script: &str) -> String {
    static DOCKER: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\bdocker(\.exe)?\b"));
    static EDITOR: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)\b(mios-)?code-server\b"));
    static FLAGS: LazyLock<Regex> =
        LazyLock::new(|| regex(r"(?i)\b(podman)\s+exec\s+(-[a-zA-Z]+|--tty\b)"));
    static SHELL: LazyLock<Regex> = LazyLock::new(|| {
        regex(
            r"(?im)\b(podman\s+exec\s+(?:-[a-zA-Z\d\-]+(?:\s+[^-\s]\S*)?\s+)*[\w\-.]+)\s+(?:bash|sh|zsh|/bin/bash|/bin/sh|/bin/zsh)(?:\s+-[a-zA-Z\d\-]+)*\s*$",
        )
    });
    let script = DOCKER.replace_all(script, "podman");
    let script = EDITOR.replace_all(&script, "mios-agents");
    let script = FLAGS.replace_all(&script, |found: &Captures| {
        let flags = if found[2].starts_with("--") {
            String::new()
        } else {
            found[2].replace(['t', 'T'], "")
        };
        match flags.as_str() {
            "" | "-" => format!("{} exec", &found[1]),
            flags => format!("{} exec {flags}", &found[1]),
        }
    });
    SHELL.replace_all(&script, "$1 true").into_owned()
}

fn or_text(args: &Value, key: &str, default: &str) -> String {
    args.get(key).map_or_else(|| default.to_owned(), py::str)
}

/// `int(args.get(key, default))`
fn int_arg(args: &Value, key: &str, default: i64) -> Result<i64, String> {
    let Some(value) = args.get(key) else {
        return Ok(default);
    };
    py::int(value).ok_or_else(|| format!("{key} must be a whole number, not {}", py::repr(value)))
}

/// The argument under its own name or a synonym, without the space around it.
fn named(app: &Arc<App>, tool: &str, name: &str, args: &Value) -> Result<String, String> {
    match arg_with_synonyms(app, tool, name, args) {
        Value::Array(_) => Err(format!("{name} must be text, not a list")),
        value => Ok(strip(&py::str_or_empty(&value)).to_owned()),
    }
}

/// `args` with some values replaced, the others in their order.
fn with(args: &Value, changes: &[(&str, &str)]) -> Value {
    let mut changed: Map<String, Value> = args.as_object().cloned().unwrap_or_default();
    for (key, value) in changes {
        changed.insert((*key).to_owned(), (*value).into());
    }
    Value::Object(changed)
}

/// The program a path names: its last part, without the ending a launcher adds.
fn program_of(path: &str) -> String {
    let trimmed = path.trim_end_matches(['/', '\\']);
    let separators: &[char] = if trimmed.contains('\\') {
        &['/', '\\']
    } else {
        &['/']
    };
    // `\\server\share` alone names no program.
    let is_share = separators.len() == 2
        && trimmed.starts_with(|c| separators.contains(&c))
        && trimmed[1..].starts_with(|c| separators.contains(&c))
        && trimmed[2..].matches(separators).count() < 2;
    let base = if is_share {
        ""
    } else {
        trimmed.rsplit(separators).next().unwrap_or_default()
    };
    let base = if base.is_empty() { path } else { base };
    [".exe", ".desktop", ".lnk"]
        .iter()
        .find_map(|ending| {
            let at = base.len().checked_sub(ending.len())?;
            let found = base.get(at..)?.eq_ignore_ascii_case(ending);
            found.then(|| base[..at].to_owned())
        })
        .unwrap_or_else(|| base.to_owned())
}

/// Whether a model gave a verb's name where an app's belongs.
fn names_a_verb(verbs: &Value, name: &str) -> bool {
    let name = name.to_lowercase().replace('-', "_");
    let name = name.trim_end_matches('s');
    let short = name.trim_end_matches('_');
    verbs.get(name).is_some()
        || verbs
            .as_object()
            .into_iter()
            .flat_map(Map::keys)
            .any(|verb| verb.replace('-', "_").trim_end_matches('s') == short)
}

fn open_app(app: &Arc<App>, tool: &str, args: &Value) -> Result<Option<String>, String> {
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| regex(r"^[A-Za-z][A-Za-z0-9+.-]+:"));
    let mut name = named(app, tool, "name", args)?;
    let is_uri = name.contains("://") || SCHEME.is_match(&name);
    let catalog = app.part::<VerbCatalog>();
    if !is_uri {
        let is_path = name.contains(['/', '\\']);
        name = name
            .replace(
                [
                    '\u{2010}', '\u{2011}', '\u{2012}', '\u{2013}', '\u{2014}', '\u{2015}',
                    '\u{2212}', '\u{fe58}', '\u{fe63}', '\u{ff0d}',
                ],
                "-",
            )
            .replace('\u{ad}', "");
        if is_path {
            name = program_of(&name);
        }
        if name.is_empty() || (!is_path && names_a_verb(&catalog.verbs, &name)) {
            return Ok(None);
        }
    }
    let verb = &catalog.verbs[tool];
    let mut template = &verb["cmd"];
    if py::truthy(&args["args"]) && py::truthy(&verb["cmd_args"]) {
        template = &verb["cmd_args"];
    }
    Ok(render(app, tool, template, &with(args, &[("name", &name)])))
}

fn render(app: &Arc<App>, tool: &str, template: &Value, args: &Value) -> Option<String> {
    let template = template.as_str().filter(|text| !text.is_empty())?;
    template_to_cmd(app, tool, template, args)
}

fn window_op(app: &Arc<App>, args: &Value) -> Result<Option<String>, String> {
    let template = match or_text(args, "op", "focus").to_lowercase().as_str() {
        "focus" => match or_text(args, "position", "default").to_lowercase().as_str() {
            "as-is" | "default" | "" => "cmd",
            _ => "cmd_positioned",
        },
        "move-pixel" => "cmd_pixel",
        "resize" => {
            let (width, height) = (int_arg(args, "width", 0)?, int_arg(args, "height", 0)?);
            if width <= 0 || height <= 0 {
                return Ok(None);
            }
            "cmd_resize"
        }
        _ => "cmd",
    };
    let catalog = app.part::<VerbCatalog>();
    let template = &catalog.verbs["window_op"][template];
    Ok(render(app, "window_op", template, args))
}

fn os_recipe(app: &Arc<App>, args: &Value) -> Result<Option<String>, String> {
    let name = named(app, "os_recipe", "name", args)?;
    if name.is_empty() {
        return Ok(None);
    }
    let mut system = strip(&py::str_or_empty(&args["os"])).to_lowercase();
    let on_windows = ["show-network", "disk-usage", "list-drives", "show-process"];
    if system.is_empty()
        && on_windows.contains(&name.as_str())
        && Path::new("/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe").exists()
    {
        system = "windows".into();
    }
    let mut cmd = "mios-os-recipe --json ".to_owned();
    if ["linux", "windows"].contains(&system.as_str()) {
        cmd += &format!("--os {system} ");
    }
    cmd += &quote(&name);
    for (key, value) in args["params"].as_object().into_iter().flatten() {
        cmd += &format!(" {}={}", quote(key), quote(&py::str(value)));
    }
    Ok(Some(cmd))
}

/// `pkg` as the verb of the package manager it means.
fn package_verb(app: &Arc<App>, args: &Value) -> Result<Option<String>, String> {
    let action = strip(&py::str_or_empty(&args["action"])).to_lowercase();
    let mut backend = match py::str_or_empty(&args["backend"]).as_str() {
        "" => "auto".into(),
        set => strip(set).to_lowercase(),
    };
    let id = named(app, "pkg", "id", args)?;
    let query = named(app, "pkg", "query", args)?;
    if backend == "auto" {
        let wanted = if id.is_empty() { &query } else { &id };
        let flatpak = wanted.contains('/') || wanted.starts_with("org.");
        backend = if flatpak { "flatpak" } else { "winget" }.into();
    }
    if !["winget", "flatpak"].contains(&backend.as_str()) {
        return Ok(None);
    }
    let verb = match action.as_str() {
        "search" | "list" | "show" | "install" | "upgrade" | "uninstall" => {
            format!("{backend}_{action}")
        }
        "preflight" => "flatpak_preflight".into(), // winget has none
        _ => return Ok(None),
    };
    let mut changes = Vec::new();
    if action == "search" && !query.is_empty() {
        changes.push(("query", query.as_str()));
    }
    if !id.is_empty() {
        changes.push(("id", id.as_str()));
    }
    build_dispatch_cmd(app, &verb, &mut with(args, &changes))
}

/// The command line, or `Ok(None)` for an unknown tool or refused arguments; `Err` when an argument that must be a
/// number is not one. Null `args` stand for arguments nobody could read: `Err` unless the tool uses none.
/// Container commands inside a script argument are rewritten in `args` itself.
pub fn build_dispatch_cmd(
    app: &Arc<App>,
    tool: &str,
    args: &mut Value,
) -> Result<Option<String>, String> {
    if ["powershell_run", "run_code", "code_mode"].contains(&tool) {
        for key in ["script", "code"] {
            if let Some(Value::String(script)) = args.get_mut(key) {
                *script = normalize_container_exec(script);
            }
        }
    }
    let args = &*args;
    let catalog = app.part::<VerbCatalog>();
    let coded_only = ["launch_app", "open_app", "window_op"].contains(&tool);
    if !coded_only {
        if let Some(cmd) = render(app, tool, &catalog.verbs[tool]["cmd"], args) {
            return Ok(Some(cmd));
        }
    }
    if args.is_null() {
        let known = coded_only || catalog.verbs.get(tool).is_some();
        let why = "the arguments of the call are not a JSON object";
        return if known { Err(why.into()) } else { Ok(None) };
    }
    // Text goes through base64, so that no quoting in it reaches the shell.
    let coded = |key: &str| STANDARD.encode(or_text(args, key, ""));
    let piped = |text: &str| format!("echo {} | base64 -d", quote(text));
    let path = || quote(&or_text(args, "path", ""));
    Ok(Some(match tool {
        "launch_app" | "open_app" => return open_app(app, tool, args),
        "window_op" => return window_op(app, args),
        "os_recipe" => return os_recipe(app, args),
        "pkg" => return package_verb(app, args),
        "pc_key" => {
            let key = or_text(args, "key", "");
            let key = strip(&key);
            let kind = if key.contains('+') {
                "key-combo"
            } else {
                "key"
            };
            format!("mios-pc-control {kind} {}", quote(key))
        }
        "pc_click" => {
            let (x, y) = (int_arg(args, "x", 0)?, int_arg(args, "y", 0)?);
            let button = or_text(args, "button", "left").to_lowercase();
            let button = match button.as_str() {
                "right" | "middle" => button.as_str(),
                _ => "left",
            };
            format!("mios-pc-control click {x} {y} {button}")
        }
        "text_create" => format!(
            "{} | mios-text-edit create {} --content -",
            piped(&coded("content")),
            path()
        ),
        "text_str_replace" => format!(
            "_old=$(mktemp); _new=$(mktemp); {} > $_old; {} > $_new; \
             mios-text-edit str_replace {} --old @$_old --new @$_new; \
             _rc=$?; rm -f $_old $_new; exit $_rc",
            piped(&coded("old")),
            piped(&coded("new")),
            path()
        ),
        "text_insert" => format!(
            "{} | mios-text-edit insert {} --line {} --content -",
            piped(&coded("content")),
            path(),
            int_arg(args, "line", 0)?
        ),
        "powershell_run" => {
            let script = or_text(args, "script", "");
            if strip(&script).is_empty() {
                return Ok(None);
            }
            let script = STANDARD.encode(normalize_container_exec(&script));
            let timeout = int_arg(args, "timeout", 30)?;
            let mut cmd = format!(
                "{} | mios-powershell --timeout {timeout} --json",
                piped(&script)
            );
            let folder = or_text(args, "work_dir", "");
            let folder = strip(&folder);
            if !folder.is_empty() {
                cmd += &format!(" --work-dir {}", quote(folder));
            }
            if py::truthy(&args["elevate"]) {
                cmd += " --elevate";
            }
            cmd + " -"
        }
        _ => return Ok(None),
    }))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::routing::verbcatalog::VerbCatalog;
    use serde_json::json;

    /// An App whose catalog also holds the fields of `[verbs]` that the loader leaves out of a row on purpose
    /// (`cmd_args`, `cmd_positioned`...), to reach the code that reads them.
    pub(crate) fn app_with_every_field(toml: &str, env: &[(&str, &str)]) -> Arc<App> {
        let app = App::for_test(toml, env);
        let loaded = App::for_test(toml, env).part::<VerbCatalog>();
        let Ok(mut catalog) = Arc::try_unwrap(loaded) else {
            panic!("the catalog is still in use");
        };
        let declared = &app.test_toml().unwrap()["verbs"];
        for (name, row) in catalog.verbs.as_object_mut().unwrap() {
            for (key, value) in declared[name].as_object().unwrap() {
                let row = row.as_object_mut().unwrap();
                row.entry(key).or_insert_with(|| value.clone());
            }
        }
        assert!(app.preset(catalog));
        app
    }

    #[test]
    fn commands_are_those_of_the_python_builder() {
        let app = app_with_every_field(
            r#"
            [verbs]
            _defaults.section = "Test"
            web_search.cmd = "mios-web-search -n {limit=5} {query!}"
            open_app = {cmd = "mios-launch {name!}", cmd_args = "mios-launch {name!}{args*}"}
            mios_apps.cmd = "mios-apps"
            window_op = {cmd = "win {op!}", cmd_positioned = "win at {position!}", cmd_pixel = "win to {x!} {y!}", cmd_resize = "win size {width!} {height!}"}
            winget_install.cmd = "winget-install {id!}"
            flatpak_search.cmd = "flatpak-search {query!}"
            pc_key.desc = "Press a key"
            text_create.desc = "Write a file"
            "#,
            &[],
        );
        let script = json!({"script": "docker exec -it code-server bash\nls",
                            "work_dir": " C:\\x ", "elevate": true});
        for (tool, args, wanted) in [
            ("web_search", json!({"query": "it's"}), Some(r#"mios-web-search -n 5 'it'"'"'s'"#)),
            ("web_search", json!({}), None),
            ("open_app", json!({"name": "C:\\Program Files\\Notepad.EXE"}), Some("mios-launch Notepad")),
            ("open_app", json!({"name": "/usr/bin/mios-apps/"}), Some("mios-launch mios-apps")),
            ("open_app", json!({"name": "mios-apps"}), None),
            (
                "open_app",
                json!({"name": "dark\u{2011}theme editor", "args": ["a file", "$(id)"]}),
                Some("mios-launch 'dark-theme editor' 'a file' '$(id)'"),
            ),
            (
                "open_app",
                json!({"name": "steam://rungameid/284160"}),
                Some("mios-launch steam://rungameid/284160"),
            ),
            ("open_app", json!({"name": "\\\\srv\\share"}), Some("mios-launch '\\\\srv\\share'")),
            ("window_op", json!({"position": "left"}), Some("win at left")),
            ("window_op", json!({"op": "move-pixel", "x": -4, "y": "0"}), Some("win to -4 0")),
            ("window_op", json!({"op": "resize", "width": "800", "height": 0}), None),
            ("window_op", json!({"op": "resize", "width": "800", "height": 600}), Some("win size 800 600")),
            ("pkg", json!({"action": "install", "id": "Foo.Bar"}), Some("winget-install Foo.Bar")),
            (
                "pkg",
                json!({"action": "search", "query": " org.gnome.Maps "}),
                Some("flatpak-search org.gnome.Maps"),
            ),
            ("pkg", json!({"action": "install", "backend": " "}), None),
            (
                "os_recipe",
                json!({"name": "disk", "os": "Linux", "params": {"path": "a b", "n": 2}}),
                Some("mios-os-recipe --json --os linux disk path='a b' n=2"),
            ),
            ("pc_key", json!({"key": "\u{1f}Ctrl+S "}), Some("mios-pc-control key-combo Ctrl+S")),
            ("pc_click", json!({"x": "10", "y": 2.9, "button": "paw"}), Some("mios-pc-control click 10 2 left")),
            (
                "text_create",
                json!({"path": "/tmp/a b", "content": "é\n"}),
                Some("echo w6kK | base64 -d | mios-text-edit create '/tmp/a b' --content -"),
            ),
            (
                "text_str_replace",
                json!({"path": "p", "old": "", "new": "x"}),
                Some(
                    "_old=$(mktemp); _new=$(mktemp); echo '' | base64 -d > $_old; echo eA== | base64 -d > $_new; \
                     mios-text-edit str_replace p --old @$_old --new @$_new; _rc=$?; rm -f $_old $_new; exit $_rc",
                ),
            ),
            (
                "text_insert",
                json!({"path": "p", "line": 3, "content": "x"}),
                Some("echo eA== | base64 -d | mios-text-edit insert p --line 3 --content -"),
            ),
            (
                "powershell_run",
                script.clone(),
                Some(
                    "echo cG9kbWFuIGV4ZWMgLWkgbWlvcy1hZ2VudHMgdHJ1ZQpscw== | base64 -d | mios-powershell \
                     --timeout 30 --json --work-dir 'C:\\x' --elevate -",
                ),
            ),
            ("powershell_run", json!({"script": " "}), None),
            ("nope", json!({}), None),
        ] {
            let cmd = build_dispatch_cmd(&app, tool, &mut args.clone()).unwrap();
            assert_eq!(cmd.as_deref(), wanted, "{tool} {args}");
        }
        for tool in [
            "open_app",
            "window_op",
            "web_search",
            "pc_key",
            "text_create",
        ] {
            let unread = build_dispatch_cmd(&app, tool, &mut Value::Null);
            assert!(unread.is_err(), "{tool} ran without its arguments");
        }
        let plain = build_dispatch_cmd(&app, "mios_apps", &mut Value::Null);
        assert_eq!(plain.unwrap().as_deref(), Some("mios-apps"));
        assert_eq!(build_dispatch_cmd(&app, "nope", &mut Value::Null), Ok(None));
        let mut wide = json!({"op": "resize", "width": "wide"});
        assert!(build_dispatch_cmd(&app, "window_op", &mut wide).is_err());
        let mut run = script;
        build_dispatch_cmd(&app, "powershell_run", &mut run).unwrap();
        assert_eq!(run["script"], "podman exec -i mios-agents true\nls");
    }

    #[test]
    fn container_commands_fit_this_host_and_never_wait_for_a_shell() {
        for (script, wanted) in [
            ("docker.exe exec -T c sh", "podman exec c true"),
            ("podman exec --TTY c true", "podman exec c true"),
            (
                "podman exec -t -i -e A=b c /bin/bash -l  ",
                "podman exec -i -e A=b c true",
            ),
            (
                "podman exec -i --user 1000 mios-ai /bin/bash",
                "podman exec -i --user 1000 mios-ai true",
            ),
            (
                "podman exec -it c bash -c 'ls'",
                "podman exec -i c bash -c 'ls'",
            ),
            ("dockerd run; my-docker ps", "dockerd run; my-podman ps"),
        ] {
            assert_eq!(normalize_container_exec(script), wanted);
        }
        // A pattern that backtracks would need minutes for this.
        let long = format!("podman exec {}!", "-- ".repeat(20_000));
        let started = std::time::Instant::now();
        assert_eq!(normalize_container_exec(&long), long);
        assert!(started.elapsed().as_secs() < 2);
    }

    #[tokio::test]
    async fn only_a_verb_that_asks_for_it_is_confined() {
        let toml = r#"
            [verbs]
            _defaults.section = "Test"
            own = {cmd = "x", permission = "write", sandbox_profile = "strict"}
            tier = {cmd = "x", permission = "write"}
            coderun = {cmd = "mios-coderun {code!}", permission = "write", sandbox_profile = "strict"}
            bare = {permission = "write", sandbox_profile = "strict"}
        "#;
        let on = app_with_every_field(toml, &[("MIOS_SANDBOX_ENFORCE", "1")]);
        let off = app_with_every_field(toml, &[]);
        for (app, tool, cmd, confined) in [
            (&on, "own", "echo hi | tee y", true),
            (&on, "own", "x mios-coderun", true),
            (&on, "coderun", "mios-coderun hi", false),
            (&on, "bare", "mios-coderun hi", false),
            (&on, "bare", "echo mios-coderun", true),
            (&on, "tier", "echo hi", false),
            (&off, "own", "echo hi", false),
        ] {
            let profile = sandbox_profile(app, tool);
            assert!(profile.confined(), "an unknown tier is strict");
            let got = sandbox_wrap_cmd(app, tool, cmd.into(), &profile, None).await;
            if confined {
                assert!(got.starts_with("mios-sandbox-exec --level enforce "));
                assert!(got.contains(" --workspace /var/lib/mios/ai/dispatch/"));
                assert!(got.ends_with(&format!(" -- bash -c '{cmd}'")));
            } else {
                assert_eq!(got, cmd);
            }
        }
        assert!(sandbox_profile(&on, "no such verb").tier == "read");
    }

    #[tokio::test]
    async fn a_session_gets_a_runtime_directory_no_id_can_steer() {
        let folder = tempfile::tempdir().unwrap();
        let stub = folder.path().join("systemd-run");
        let calls = folder.path().join("calls");
        let text = format!(
            "#!/bin/sh\necho \"$@ ${{GH_TOKEN-none}}\" >> {}\n",
            calls.display()
        );
        std::fs::write(&stub, text).unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let app = App::for_test(
            "[verbs]\n",
            &[
                ("MIOS_STORAGE_CEPHFS_ENABLE", "On"),
                ("PATH", folder.path().to_str().unwrap()),
                ("GH_TOKEN", "secret"),
            ],
        );
        let profile = sandbox_profile(&app, "x");
        let session = Some("../a; id");
        let cmd = sandbox_wrap_cmd(&app, "x", "echo hi".into(), &profile, session).await;
        // sha256("../a; id")
        let name = "session-d0251c1cdb40fbd2c0a62d68a6d65685";
        // SAFETY: getuid has no failure mode.
        let uid = unsafe { libc::getuid() };
        assert_eq!(
            cmd,
            format!("XDG_RUNTIME_DIR=/run/user/{uid}/{name} echo hi")
        );
        assert_eq!(
            std::fs::read_to_string(calls).unwrap(),
            format!("--user --scope -p RuntimeDirectory={name} true none\n")
        );
    }
}
