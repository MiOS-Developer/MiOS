// AI-hint: Runs one named, allowlisted OS command recipe from the merged [recipes] tables with its parameters kept out of shell syntax.
// AI-related: usr/share/mios/mios.toml, usr/libexec/mios/mios-os-control, usr/lib/mios/agent-pipe/mios_pipe/routing/dispatch_cmd.py
use crate::support::{quiet_pipe, standard_flags, Json};
use mios_resolver::merge::deep_merge_table;
use regex::{Captures, Regex};
use std::{
    collections::HashMap,
    env,
    io::{Error, Read, Result, Write},
    os::unix::process::ExitStatusExt,
    process::{Command, Stdio},
    sync::mpsc::{sync_channel, RecvTimeoutError},
    time::{Duration, Instant},
};
use toml::{Table, Value};

pub const TOOLS: &[crate::Tool] = &[("mios-os-recipe", main)];

const DOC: &str = "\
/usr/libexec/mios/mios-os-recipe [--json] [--os linux|windows] <name> [key=value ...]
/usr/libexec/mios/mios-os-recipe list

Executes a named, allowlisted OS command declared in mios.toml under
[recipes.<name>], using its linux or windows template.

Hardening:
  * Only recipes present in mios.toml [recipes.*] are executable.
  * Only keys in the recipe's `args` list reach the template.
  * `permission = \"write\"` recipes require MIOS_OS_RECIPE_WRITE=1.
  * Every {placeholder} value is passed as an argument, never as shell text.
  * `wsl_paths` values are converted with wslpath -w for a windows template.

Output: --json prints {success, recipe, target_os, template, exit_code,
stdout, stderr}; otherwise stdout and stderr are printed as they are. The exit
status is the recipe's own; 124 means it ran past MIOS_OS_RECIPE_TIMEOUT
seconds (30).
";

/// The vendor and host files only: a per-user layer must not be able to add a recipe.
fn load_recipes() -> Table {
    let vendor = env::var("MIOS_TOML").unwrap_or_else(|_| "/usr/share/mios/mios.toml".into());
    let mut merged = Table::new();
    for path in [vendor.as_str(), "/etc/mios/mios.toml"] {
        let layer = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| text.parse().ok());
        deep_merge_table(&mut merged, layer.unwrap_or_default());
    }
    match merged.remove("recipes") {
        Some(Value::Table(recipes)) => recipes,
        _ => Table::new(),
    }
}

fn text<'a>(spec: &'a Table, key: &str) -> Option<&'a str> {
    spec.get(key)?.as_str()
}

fn names<'a>(spec: &'a Table, key: &str) -> Vec<&'a str> {
    let list = spec.get(key).and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect()
}

fn template<'a>(spec: &'a Table, os: &str) -> Option<&'a str> {
    ["linux", "windows"]
        .contains(&os)
        .then(|| text(spec, os).filter(|t| !t.is_empty()))?
}

/// Python's shlex with punctuation_chars and whitespace_split: runs of shell punctuation are
/// tokens of their own and `#` starts a comment. None when a quote or escape is left open.
fn lex(template: &str) -> Option<Vec<String>> {
    let mut tokens: Vec<String> = Vec::new();
    // Whether the token still being read is punctuation; None between tokens.
    let mut open = None;
    let mut chars = template.chars();
    while let Some(c) = chars.next() {
        if " \t\r\n#".contains(c) {
            open = None;
            if c == '#' {
                chars.by_ref().find(|c| *c == '\n');
            }
            continue;
        }
        let punctuation = "();<>|&".contains(c);
        if open != Some(punctuation) {
            tokens.push(String::new());
            open = Some(punctuation);
        }
        let token = tokens.last_mut()?;
        match c {
            '\\' => token.push(chars.next()?),
            '\'' | '"' => loop {
                match chars.next()? {
                    end if end == c => break,
                    '\\' if c == '"' => {
                        let next = chars.next()?;
                        if !"\\\"".contains(next) {
                            token.push('\\');
                        }
                        token.push(next);
                    }
                    other => token.push(other),
                }
            },
            _ => token.push(c),
        }
    }
    Some(tokens)
}

/// The command for `template`. Shell syntax in a linux template gets a shell whose script holds
/// only "$1", "$2"…; everything else runs without one.
fn build_argv(
    template: &str,
    params: &HashMap<&str, String>,
    declared: &[&str],
    windows: bool,
) -> std::result::Result<Vec<String>, String> {
    let placeholder = Regex::new(r"\{([a-zA-Z_][a-zA-Z0-9_]*)\}").map_err(|e| e.to_string())?;
    let wanted: Vec<&str> = placeholder
        .captures_iter(template)
        .filter_map(|found| found.get(1))
        .map(|key| key.as_str())
        .collect();
    let without = |known: &dyn Fn(&str) -> bool| {
        let rest: Vec<&str> = wanted.iter().copied().filter(|key| !known(key)).collect();
        (!rest.is_empty()).then(|| rest.join(","))
    };
    if let Some(keys) = without(&|key| declared.contains(&key)) {
        return Err(format!(
            "template contains undeclared placeholder(s): {keys}"
        ));
    }
    if let Some(keys) = without(&|key| params.contains_key(key)) {
        return Err(format!("missing required arg(s): {keys}"));
    }

    let tokens = lex(template).unwrap_or_default();
    let shell_tokens = ["|", ";", "&&", "||", "&", ">", ">>", "<", "(", ")"];
    let shell = tokens
        .iter()
        .any(|token| shell_tokens.contains(&token.as_str()))
        || ["$(", "`", "2>", "&>"]
            .iter()
            .any(|part| template.contains(part));
    if !shell || windows {
        let fill = |found: &Captures| params.get(&found[1]).unwrap_or(&found[0].into()).clone();
        return Ok(tokens
            .iter()
            .map(|token| placeholder.replace_all(token, fill).into_owned())
            .collect());
    }
    let mut order: Vec<&str> = Vec::new();
    for key in wanted {
        if !order.contains(&key) {
            order.push(key);
        }
    }
    let script = placeholder.replace_all(template, |found: &Captures| {
        let place = order.iter().take_while(|key| **key != &found[1]).count();
        format!("\"${}\"", place + 1)
    });
    let mut argv = vec![
        "/bin/bash".into(),
        "-c".into(),
        script.into_owned(),
        "mios-os-recipe".into(),
    ];
    argv.extend(order.iter().filter_map(|key| params.get(key).cloned()));
    Ok(argv)
}

/// The command as a person would type it (`shlex.join`).
fn display(argv: &[String]) -> String {
    let quote = |arg: &String| {
        let plain = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
        if !arg.is_empty() && arg.chars().all(plain) {
            arg.clone()
        } else {
            format!("'{}'", arg.replace('\'', "'\"'\"'"))
        }
    };
    argv.iter().map(quote).collect::<Vec<_>>().join(" ")
}

/// Exit code, stdout and stderr of `argv`. The limit also covers a pipe that a background
/// grandchild holds open, which `support::run` would wait on for as long as that process lives.
fn capture(argv: &[String], limit: Duration) -> Result<(i32, String, String)> {
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| Error::other("the template is not a complete command"))?;
    let mut child = Command::new(program)
        .args(rest)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| Error::other(format!("{program}: {error}")))?;
    let end = Instant::now().checked_add(limit);
    let left = || {
        end.map_or(Duration::MAX, |end| {
            end.saturating_duration_since(Instant::now())
        })
    };
    let (send, chunks) = sync_channel(16);
    let pipes: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|pipe| Box::new(pipe) as _),
        child.stderr.take().map(|pipe| Box::new(pipe) as _),
    ];
    for (stream, mut pipe) in pipes.into_iter().flatten().enumerate() {
        let send = send.clone();
        std::thread::spawn(move || {
            let mut chunk = [0; 8192];
            while let Ok(size @ 1..) = pipe.read(&mut chunk) {
                if send.send((stream, chunk[..size].to_vec())).is_err() {
                    break;
                }
            }
        });
    }
    drop(send);
    let mut output = [Vec::new(), Vec::new()];
    let mut late = loop {
        // Checked here too: a command that never stops writing always has a chunk ready.
        if left().is_zero() {
            break true;
        }
        match chunks.recv_timeout(left()) {
            Ok((stream, chunk)) => output[stream].extend(chunk),
            Err(error) => break error == RecvTimeoutError::Timeout,
        }
    };
    while !late && child.try_wait()?.is_none() {
        std::thread::sleep(Duration::from_millis(1));
        late = left().is_zero();
    }
    if late {
        let _ = child.kill();
    }
    let status = child.wait()?;
    let [stdout, mut stderr] = output.map(|bytes| {
        String::from_utf8_lossy(&bytes)
            .replace("\r\n", "\n")
            .replace('\r', "\n")
    });
    if late {
        stderr.push_str("\n<timeout>");
        return Ok((124, stdout, stderr));
    }
    let code = status
        .code()
        .unwrap_or_else(|| -status.signal().unwrap_or(0));
    Ok((code, stdout, stderr))
}

fn wsl_to_windows(path: &str) -> String {
    let argv = ["wslpath", "-w", path].map(String::from);
    match capture(&argv, Duration::from_secs(4)) {
        Ok((0, out, _)) if !out.trim().is_empty() => out.trim().into(),
        _ => path.into(),
    }
}

fn execute(argv: &[String]) -> Result<(i32, String, String)> {
    let limit = env::var("MIOS_OS_RECIPE_TIMEOUT").unwrap_or_else(|_| "30".into());
    let seconds: i64 = limit.trim().parse().map_err(|_| {
        Error::other(format!(
            "MIOS_OS_RECIPE_TIMEOUT is not a whole number: '{limit}'"
        ))
    })?;
    capture(argv, Duration::from_secs(seconds.max(0) as u64))
}

/// The recipe's exit status, or the tool's own status and what to say about it.
fn run(
    recipes: &Table,
    mut name: String,
    pairs: &[String],
    json: bool,
    os: &str,
) -> std::result::Result<i32, (i32, String)> {
    let mut given = HashMap::new();
    for pair in pairs {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| (2, format!("arg without '=' : '{pair}'")))?;
        given.insert(key.trim(), value.to_owned());
    }

    let find = |name: &str| recipes.get(name).and_then(Value::as_table);
    let dashed = name.replace('_', "-");
    let spec = match (find(&name), find(&dashed)) {
        (Some(spec), _) => spec,
        (None, Some(spec)) => {
            name = dashed;
            spec
        }
        (None, None) => {
            let hint = format!("(declare under [recipes.{name}] in mios.toml)");
            return Err((2, format!("unknown recipe '{name}' {hint}")));
        }
    };
    let declared = names(spec, "args");
    given.retain(|key, _| declared.contains(key));

    let write = text(spec, "permission").is_some_and(|p| p.to_lowercase() == "write");
    if write && env::var("MIOS_OS_RECIPE_WRITE").as_deref() != Ok("1") {
        let hint = "requires permission='write' -- set MIOS_OS_RECIPE_WRITE=1 to authorise";
        return Err((4, format!("recipe '{name}' {hint}")));
    }

    let windows = os == "windows";
    let Some(chosen) = template(spec, os) else {
        let other = if os == "linux" { "windows" } else { "linux" };
        let why = match template(spec, other) {
            Some(_) => format!("has no {os} template (only {other}); re-run with --os {other}"),
            None => "has no executable template".into(),
        };
        return Err((5, format!("recipe '{name}' {why}")));
    };
    if windows {
        for key in names(spec, "wsl_paths") {
            if let Some(path) = given.get_mut(key) {
                *path = wsl_to_windows(path);
            }
        }
    }

    let argv = build_argv(chosen, &given, &declared, windows).map_err(|why| (2, why))?;
    let (code, stdout, stderr) = execute(&argv)
        .unwrap_or_else(|error| (1, String::new(), format!("mios-os-recipe: {error}\n")));
    if json {
        let report = [
            ("success", Json::Bool(code == 0)),
            ("recipe", Json::Str(name)),
            ("target_os", Json::Str(os.into())),
            ("template", Json::Str(display(&argv))),
            ("exit_code", Json::Int(code.into())),
            ("stdout", Json::Str(stdout)),
            ("stderr", Json::Str(stderr)),
        ];
        let report = report.map(|(key, value)| (key.to_owned(), value));
        println!("{}", Json::Dict(report.into()).dumps(false, true));
    } else {
        let mut out = std::io::stdout();
        let _ = out
            .write_all(stdout.as_bytes())
            .and_then(|()| out.flush())
            .and_then(|()| std::io::stderr().write_all(stderr.as_bytes()));
    }
    Ok(code)
}

fn list() {
    let recipes = load_recipes();
    let mut rows: Vec<_> = recipes
        .iter()
        .filter_map(|(name, spec)| Some((name, spec.as_table()?)))
        .collect();
    rows.sort_by_key(|row| row.0);
    for (name, spec) in rows {
        let mut systems = vec!["linux", "windows"];
        systems.retain(|os| template(spec, os).is_some());
        println!(
            "  {name:<24} [{:<13}] perm={:<5} args=({})  {}",
            systems.join(","),
            text(spec, "permission").unwrap_or("read"),
            names(spec, "args").join(","),
            text(spec, "description").unwrap_or_default()
        );
    }
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    if let Some(code) = standard_flags("mios-os-recipe", DOC, args) {
        return code;
    }
    match args.first().map(String::as_str) {
        None | Some("-h" | "help") => {
            println!("{DOC}");
            return 0;
        }
        Some("list") => {
            list();
            return 0;
        }
        _ => {}
    }
    let mut args = args;
    let mut json = false;
    if let [first, rest @ ..] = args {
        if first == "--json" {
            (json, args) = (true, rest);
        }
    }
    let mut os = "";
    while let Some((value, rest)) = args
        .split_first()
        .and_then(|(first, rest)| Some((first.strip_prefix("--os=")?, rest)))
    {
        (os, args) = (value, rest);
    }
    if let [flag, value, rest @ ..] = args {
        if flag == "--os" {
            (os, args) = (value, rest);
        }
    }
    let os = if os.is_empty() { "linux" } else { os };
    let outcome = match args {
        [] => Err((2, "missing <name>".into())),
        [name, pairs @ ..] => run(&load_recipes(), name.clone(), pairs, json, os),
    };
    outcome.unwrap_or_else(|(code, why)| {
        eprintln!("mios-os-recipe: {why}");
        code
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(template: &str, value: &str, windows: bool) -> Vec<String> {
        let params = HashMap::from([("x", value.to_owned())]);
        build_argv(template, &params, &["x"], windows).unwrap()
    }

    /// A value the shell would run if it ever read it.
    const HOSTILE: &str = "a'; id $(id)";

    #[test]
    fn recipes_become_commands_or_are_refused() {
        // Split as Python's shlex splits it.
        let template = r#"printf %s\n a"b \" \n"c a\ b "" ''q w''{x} (y);k z#c"#;
        let shown = r#"printf %sn 'ab " \nc' 'a b' '' q 'w{x} 2' '(' y ');' k z"#;
        assert_eq!(display(&build(template, "{x} 2", true)), shown);
        assert_eq!(lex("echo 'x"), None);
        let plain = build("echo -n {x}", HOSTILE, false);
        assert_eq!(plain, ["echo", "-n", HOSTILE]);
        // A semicolon needs no space before it to mean a second command.
        let two = build("systemctl is-active {x}; systemctl show {x}", "u", false);
        assert_eq!(two[..2], ["/bin/bash", "-c"]);

        let undeclared = "template contains undeclared placeholder(s): b,b";
        for (template, why) in [
            ("echo {a} {b} {b}", undeclared),
            ("echo {a}", "missing required arg(s): a"),
        ] {
            let built = build_argv(template, &HashMap::new(), &["a"], false);
            assert_eq!(built, Err(why.to_owned()), "{template}");
        }

        let recipes: Table = r#"
            [off]
            permission = "Write"
            linux = "no-such-program-x"
            [far-away]
            windows = "no-such-program-x"
        "#
        .parse()
        .unwrap();
        for (name, os, code) in [
            ("off", "linux", 4),
            ("far_away", "linux", 5),
            ("far-away", "permission", 5),
            ("other", "linux", 2),
        ] {
            let refused = run(&recipes, name.into(), &[], false, os).unwrap_err();
            assert_eq!(refused.0, code, "{name} on {os}: {}", refused.1);
        }
    }

    #[test]
    fn commands_are_captured_as_text_within_their_limit() {
        let shouted = build("printf '%s|' {x} {x} | tr a-z A-Z; exit 3", HOSTILE, false);
        let killed = ["sh", "-c", r"printf 'a\r\nb\rc\n'; kill -9 $$"].map(String::from);
        let slack = Duration::from_millis(3500);
        // The sleep holds the pipe open after its shell has ended.
        let held = build("echo hi; sleep 5 &", "", false);
        for (argv, ms, code, stdout, stderr) in [
            (&shouted[..], 10_000, 3, "A'; ID $(ID)|A'; ID $(ID)|", ""),
            (&held[..], 500, 124, "hi\n", "\n<timeout>"),
            (&killed[..], 10_000, -9, "a\nb\nc\n", ""),
        ] {
            let (start, limit) = (Instant::now(), Duration::from_millis(ms));
            let done = capture(argv, limit).unwrap();
            assert_eq!(done, (code, stdout.into(), stderr.into()), "{argv:?}");
            assert!(start.elapsed() < limit + slack, "{argv:?}");
        }
        let limit = Duration::from_secs(10);
        let error = capture(&["no-such-program-x".into()], limit).unwrap_err();
        assert!(error.to_string().starts_with("no-such-program-x: "));
        assert!(capture(&[], limit).is_err());
    }

    #[test]
    fn from_test_mios_fleet_runtime() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let ssot: Table = std::fs::read_to_string(path).unwrap().parse().unwrap();
        let spec = ssot["recipes"]["service-status"].as_table().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let sentinel = dir.path().join("injected");
        // Bash takes an exported function before the program on PATH.
        let stub = "BASH_FUNC_systemctl%%=() { printf '<%s>' \"$@\"; echo; [ \"$1 $2\" != 'is-active mios-inactive' ]; }";
        for unit in [
            "mios-agent-pipe".to_owned(),
            "mios-agent-pipe.service".into(),
            "mios-inactive".into(),
            format!("mios-agent-pipe; touch {}", sentinel.display()),
            "literal unit with spaces".into(),
        ] {
            let params = HashMap::from([("service", unit.clone())]);
            let recipe = template(spec, "linux").unwrap();
            let argv = build_argv(recipe, &params, &names(spec, "args"), false).unwrap();
            let argv = [vec!["env".into(), stub.into()], argv].concat();
            let (code, stdout, stderr) = capture(&argv, Duration::from_secs(10)).unwrap();
            assert_eq!((code, stderr.as_str()), (0, ""), "{unit}");
            let calls: Vec<&str> = stdout.lines().collect();
            assert_eq!(calls.len(), 2, "{unit}: {stdout}");
            assert_eq!(calls[0], format!("<is-active><{unit}>"));
            assert!(
                calls[1].starts_with(&format!("<show><{unit}><")),
                "{stdout}"
            );
            assert!(!sentinel.exists(), "{unit}");
        }
    }
}
