// AI-hint: Runs an agent-supplied snippet inside the conversation's podman coderun sandbox and prints a bounded JSON result; refuses rather than run it anywhere else.
// AI-related: usr/libexec/mios/mios-coderun-codemode, usr/libexec/mios/mios-coderun-session, usr/lib/mios/agent-pipe/mios_pipe/routing/codemode.py, usr/lib/mios/agent-pipe/mios_pipe/routing/jsonsalvage.py
use crate::support::{self, Json};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    io::{self, IsTerminal, Read},
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

pub const TOOLS: &[crate::Tool] = &[("mios-coderun-codemode", main)];

const USAGE: &str = "usage: mios-coderun-codemode [-h] [--code CODE] [--session SESSION] [--lang LANG] [--net] [--timeout TIMEOUT]";
const MAX_CODE_CHARS: usize = 64_000;
const DEFAULT_OUTPUT_CHARS: usize = 8000;

/// A refusal: the reason for the JSON reply, and the exit status.
type Refused = (String, i32);

fn main(args: &[String]) -> i32 {
    support::quiet_pipe();
    // An empty MIOS_* variable means unset, as in agent-pipe: an empty init must not drop the init.
    for (name, _) in env::vars_os()
        .filter(|(name, value)| value.is_empty() && name.as_bytes().starts_with(b"MIOS_"))
    {
        env::remove_var(name);
    }
    let options = match Options::parse(args) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}\n\nThe snippet comes from --code, else from stdin.");
            return 0;
        }
        Err(why) => {
            eprintln!("{USAGE}\nmios-coderun-codemode: error: {why}");
            return 2;
        }
    };
    let done = support::config()
        .map_err(|e| (format!("mios.toml unreadable -- refusing to run: {e}"), 126))
        .and_then(|config| {
            let env = |name: &str| env::var(name).ok();
            execute(options, &config, env, env::home_dir().as_deref())
        });
    done.unwrap_or_else(|(reason, code)| {
        println!("{}", refusal(reason));
        code
    })
}

/// The reply on stdout when no code ran.
fn refusal(reason: String) -> String {
    let reply = Json::Dict(vec![
        ("ok".into(), Json::Bool(false)),
        ("error".into(), Json::Str(reason)),
        ("sandboxed".into(), Json::Bool(true)),
    ]);
    reply.dumps(false, true)
}

#[derive(Debug, Default, PartialEq)]
struct Options {
    code: String,
    session: String,
    lang: String,
    net: bool,
    timeout: u64,
}

impl Options {
    /// argparse's rules: `--name value`, `--name=value`, unique prefixes; None asks for help.
    fn parse(args: &[String]) -> Result<Option<Self>, String> {
        const NAMES: [&str; 6] = [
            "--code",
            "--session",
            "--lang",
            "--net",
            "--timeout",
            "--help",
        ];
        let mut options = Options {
            timeout: 60,
            ..Default::default()
        };
        let mut rest = args.iter();
        while let Some(arg) = rest.next() {
            let (flag, inline) = arg
                .split_once('=')
                .map_or((&**arg, None), |(f, v)| (f, Some(v)));
            let mut named = NAMES
                .iter()
                .filter(|name| flag.len() > 2 && name.starts_with(flag));
            let name = match (flag, named.next(), named.next()) {
                ("-h", ..) => "--help",
                (_, Some(name), None) => name,
                _ => return Err(format!("unrecognized arguments: {arg}")),
            };
            if matches!(name, "--net" | "--help") {
                if inline.is_some() {
                    return Err(format!("argument {name}: ignored explicit argument"));
                }
                if name == "--help" {
                    return Ok(None);
                }
                options.net = true;
                continue;
            }
            let value = inline
                .or_else(|| {
                    let next = rest.next()?;
                    let option = next.len() > 1 && next.starts_with('-') && !next.contains(' ');
                    let negative = next.parse::<f64>().is_ok()
                        && next[1..].chars().all(|c| c == '.' || c.is_ascii_digit());
                    (!option || negative).then_some(next)
                })
                .ok_or_else(|| format!("argument {name}: expected one argument"))?
                .to_owned();
            match name {
                "--code" => options.code = value,
                "--session" => options.session = value,
                "--lang" => options.lang = value,
                _ => {
                    options.timeout = value
                        .trim()
                        .parse::<i128>()
                        .map_err(|_| format!("argument --timeout: invalid int value: '{value}'"))?
                        .clamp(1, 600) as u64
                }
            }
        }
        Ok(Some(options))
    }
}

fn execute(
    options: Options,
    config: &toml::Value,
    env: impl Fn(&str) -> Option<String>,
    home: Option<&Path>,
) -> Result<i32, Refused> {
    let podman = env("MIOS_PODMAN_BIN").unwrap_or_else(|| "podman".into());
    let podman_found = on_path(&podman);
    let required = support::at(config, "migration.codemode_require_sandbox")
        .is_none_or(|v| !["false", "0", "no", "off"].contains(&&*plain(v).trim().to_lowercase()));
    if required && !podman_found {
        let why = "sandbox unavailable; refusing to run model code";
        return Err((format!("{podman} not on PATH -- {why}"), 126));
    }
    let setting = |key: &str| support::at(config, &format!("code_mode.{key}"));
    if !setting("enable").is_some_and(truthy) {
        let why = "code_mode disabled ([code_mode].enable not set)";
        return Err((why.into(), 0));
    }

    let mut code = options.code;
    if code.is_empty() && !std::io::stdin().is_terminal() {
        let mut bytes = Vec::new();
        std::io::stdin()
            .read_to_end(&mut bytes)
            .map_err(|e| (format!("snippet read failed: {e}"), 1))?;
        code = String::from_utf8(bytes).map_err(|_| ("snippet is not UTF-8".to_owned(), 1))?;
    }
    match strip(&code).chars().count() {
        0 => return Err(("no code provided (expected `code`/`source`)".into(), 2)),
        n if n > MAX_CODE_CHARS => {
            return Err((format!("code too large ({n} > {MAX_CODE_CHARS} chars)"), 2))
        }
        _ => {}
    }
    if !podman_found {
        let why = format!("{podman} not on PATH -- podman sandbox unavailable");
        return Err((why, 126));
    }

    let conversation = Some(options.session)
        .filter(|s| !s.is_empty())
        .or_else(|| env("MIOS_CONVERSATION_ID"))
        .unwrap_or_default();
    let sid = session_id(&conversation);
    // The only container a snippet can reach: the name is always this prefix and a digest.
    let container = format!("mios-coderun-sandbox-{sid}");

    let set = |value: Option<String>| value.filter(|v| !v.is_empty());
    let root = set(env("MIOS_CODEMODE_WORKSPACE_ROOT"))
        .or_else(|| set(env("MIOS_CODERUN_WORKSPACE_ROOT")))
        .or_else(|| set(setting("workspace_root").map(plain)))
        .or_else(|| set(support::at(config, "paths.coderun_workspace_root").map(plain)))
        .unwrap_or_else(|| "~/coderuns".into());
    let root = workspace_root(&root, home)?;
    let workdir = Path::new(&root).join(&sid);
    fs::create_dir_all(&workdir).map_err(|e| (format!("workspace mkdir failed: {e}"), 1))?;
    let (lang, interpreter, file) = language(&options.lang);
    fs::write(workdir.join(file), &code).map_err(|e| (format!("snippet write failed: {e}"), 1))?;

    let session = env("MIOS_CODERUN_SESSION_BIN");
    let session = session.as_deref().unwrap_or("mios-coderun-session");
    if on_path(session) {
        let shared_root = format!("MIOS_CODERUN_WORKSPACE_ROOT={root}");
        // A failed start shows up in the inspection below.
        let start = ["env", &shared_root, session, "start", &sid];
        let _ = run(&start, Duration::from_secs(40));
    }
    let format = "{{.State.Running}}";
    let inspect = [&*podman, "container", "inspect", "-f", format, &container];
    let running = run(&inspect, Duration::from_secs(15)).is_ok_and(|done| {
        done.is_some_and(|(status, out, err)| {
            let state = decode(err).and(decode(out)).unwrap_or_default();
            status == 0 && state.to_lowercase().contains("true")
        })
    });
    if !running {
        let why = "not running -- cannot exec; refusing unsandboxed run";
        return Err((format!("sandbox container {container} {why}"), 126));
    }

    let init = env("MIOS_CODERUN_INIT").unwrap_or_else(|| "/usr/local/bin/exec-init".into());
    let source = format!("/work/{file}");
    let mut argv = vec![&*podman, "exec", "-i", &container];
    if !["", "none", "off"].contains(&&*init.to_lowercase()) {
        argv.push(&init);
    }
    argv.extend([interpreter, &source]);
    let limit = Duration::from_secs(options.timeout + 15);
    let done = run(&argv, limit).map_err(|e| (e.to_string(), 1))?;
    let (status, stdout, stderr) = done.ok_or_else(|| ("timeout".to_owned(), 1))?;
    let (Some(stdout), Some(stderr)) = (decode(stdout), decode(stderr)) else {
        return Err(("snippet output is not UTF-8".into(), 1));
    };

    let max = setting("max_output_chars").map_or(DEFAULT_OUTPUT_CHARS, output_limit);
    let mut reply = envelope(&stdout, &stderr, status, max);
    let net = options.net && setting("allow_net").is_some_and(truthy);
    reply.push(("lang".into(), Json::Str(lang.into())));
    reply.push(("net".into(), Json::Bool(net)));
    println!("{}", expose(&Json::Dict(reply).dumps(false, false)));
    Ok((status != 0).into())
}

/// Exit status (minus the signal), stdout and stderr.
type Ended = (i32, Vec<u8>, Vec<u8>);

/// How the command ended; None once `limit` passes. Unlike
/// support::run, the limit also covers a descendant that keeps the output pipes open.
fn run(argv: &[&str], limit: Duration) -> io::Result<Option<Ended>> {
    let deadline = Instant::now() + limit;
    let mut child = Command::new(argv[0])
        .args(&argv[1..])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let left = || deadline.saturating_duration_since(Instant::now());
    let output = stdout
        .recv_timeout(left())
        .and_then(|out| Ok((out, stderr.recv_timeout(left())?)));
    let status = loop {
        match child.try_wait()? {
            Some(status) if output.is_ok() => break status,
            None if output.is_ok() && !left().is_zero() => {}
            _ => {
                let _ = child.kill();
                child.wait()?;
                return Ok(None);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let code = status.code().or(status.signal().map(|n| -n)).unwrap_or(1);
    Ok(output.ok().map(|(out, err)| (code, out, err)))
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        let _ = send.send(bytes);
    });
    receive
}

/// Python's str.strip(): the four ASCII separators count as space.
fn strip(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
}

/// Marks a number `Json` would not carry exactly, taken through the parser as a string:
/// an integer beyond 64 bits, or a fraction, which serde_json may round to a neighbour.
const EXACT: char = '\u{10ffff}';

fn shield(text: &str, exponents: bool) -> String {
    let token = r#""(?:[^"\\]|\\.)*"|-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?"#;
    match Regex::new(token) {
        Ok(token) if !text.contains(EXACT) => token
            .replace_all(text, |hit: &regex::Captures| {
                let number = &hit[0];
                let digits = number.trim_start_matches('-').as_bytes();
                let padded = digits.len() > 1 && digits[0] == b'0' && digits[1].is_ascii_digit();
                let exponent = number.contains(['e', 'E']);
                if padded || number.starts_with('"') || (exponent && !exponents) {
                    return number.to_owned();
                }
                match (number.parse::<i64>(), number.parse::<f64>()) {
                    (Ok(whole), _) => whole.to_string(),
                    (_, Ok(value)) if exponent && value.is_infinite() => "null".into(),
                    (_, Ok(value)) if exponent || number.contains('.') => {
                        format!("\"{EXACT}{}\"", support::float_repr(value))
                    }
                    _ => format!("\"{EXACT}{number}\""),
                }
            })
            .into_owned(),
        _ => text.to_owned(),
    }
}

fn expose(reply: &str) -> String {
    match Regex::new(&format!("\"{EXACT}([^\"]+)\"")) {
        Ok(marked) => marked.replace_all(reply, "$1").into_owned(),
        Err(_) => reply.to_owned(),
    }
}

/// (reported name, interpreter, snippet file); an unknown language is Python.
fn language(asked: &str) -> (&'static str, &'static str, &'static str) {
    match &*asked.trim().to_lowercase() {
        "bash" | "shell" | "/bin/bash" => ("bash", "bash", "snippet.sh"),
        "sh" => ("sh", "sh", "snippet.sh"),
        _ => ("python", "python3", "snippet.py"),
    }
}

/// One conversation always maps to one warm sandbox, by a name that is safe as a unit instance.
fn session_id(conversation: &str) -> String {
    let raw = Some(strip(conversation)).filter(|raw| !raw.is_empty());
    let digest = format!("{:x}", Sha256::digest(raw.unwrap_or("default")));
    format!("cm-{}", &digest[..16])
}

fn workspace_root(value: &str, home: Option<&Path>) -> Result<String, Refused> {
    let path = match (value.strip_prefix('~'), home.and_then(Path::to_str)) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            format!("{}{rest}", home.trim_end_matches('/'))
        }
        _ => value.to_owned(),
    };
    if !path.starts_with('/') || path.contains(['\n', '\r', ':']) {
        let why = "workspace path must be absolute or start with ~/";
        return Err((why.into(), 2));
    }
    Ok(path)
}

fn plain(value: &toml::Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn truthy(value: &toml::Value) -> bool {
    match value {
        toml::Value::Integer(n) => *n != 0,
        toml::Value::Float(n) => *n != 0.0,
        other => ["true", "1", "yes", "on"].contains(&&*plain(other).trim().to_lowercase()),
    }
}

fn output_limit(value: &toml::Value) -> usize {
    let whole = value.as_float().map(|n| n as usize);
    whole
        .or_else(|| plain(value).trim().parse().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_OUTPUT_CHARS)
}

fn on_path(program: &str) -> bool {
    let runnable = |path: &Path| {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes());
        // SAFETY: `name` is a NUL-terminated string that outlives the call.
        path.is_file() && name.is_ok_and(|n| unsafe { libc::access(n.as_ptr(), libc::X_OK) } == 0)
    };
    if program.is_empty() || program.contains('/') {
        return runnable(Path::new(program));
    }
    let path = env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    env::split_paths(&path).any(|dir| runnable(&dir.join(program)))
}

/// Command output: strict UTF-8 with every line ending as `\n`.
fn decode(bytes: Vec<u8>) -> Option<String> {
    let text = String::from_utf8(bytes).ok()?;
    Some(text.replace("\r\n", "\n").replace('\r', "\n"))
}

fn envelope(stdout: &str, stderr: &str, code: i32, max: usize) -> Vec<(String, Json)> {
    let head = |text: &str| Json::Str(text.chars().take(max).collect());
    let mut reply = vec![
        ("ok".into(), Json::Bool(code == 0)),
        ("exit_code".into(), Json::Int(code.into())),
        ("stdout".into(), head(stdout)),
        ("stderr".into(), head(stderr)),
        ("sandboxed".into(), Json::Bool(true)),
    ];
    // A snippet reports its filtered result as JSON on its last line, untruncated here.
    let breaks = |c| matches!(c, '\n' | '\u{b}'..='\r' | '\u{1c}'..='\u{1e}' | '\u{85}' | '\u{2028}' | '\u{2029}');
    let last = stdout.rsplit(breaks).map(strip).find(|l| !l.is_empty());
    let result = last
        .filter(|l| {
            (l.starts_with('{') && l.ends_with('}')) || (l.starts_with('[') && l.ends_with(']'))
        })
        .and_then(salvage);
    reply.extend(result.map(|rows| ("result".into(), Json::Dict(rows))));
    reply
}

/// The object in `text`, repaired where a small model wrote almost-JSON. Simple keys found
/// anywhere in it, nested ones too, fill whatever the top level lacks.
fn salvage(text: &str) -> Option<Vec<(String, Json)>> {
    let regex = |pattern: &str| Regex::new(pattern).ok();
    let base = regex(r"(?s)\{.*\}")?
        .find(text)
        .map_or(text, |m| m.as_str());
    // The scan for simple values below reads only the digits before an exponent, as the Python did.
    let (base, scanned) = (shield(base, true), shield(base, false));
    let mut fixed = base.clone();
    for (pattern, with) in [
        (r"(?s)/\*.*?\*/", ""),
        (r"//.*", ""),
        (r"\bTrue\b", "true"),
        (r"\bFalse\b", "false"),
        (r"\b(?:None|NaN|Undefined|undefined)\b", "null"),
        (r":\s*([,}\]])", ": null$1"),
        (r",\s*([}\]])", "$1"),
    ] {
        fixed = regex(pattern)?.replace_all(&fixed, with).into_owned();
    }
    let closed = |text: &str| {
        let lacking = |open, close| {
            text.matches(open)
                .count()
                .saturating_sub(text.matches(close).count())
        };
        let brackets = "]".repeat(lacking('[', ']'));
        format!("{text}{brackets}{}", "}".repeat(lacking('{', '}')))
    };
    // Last resort: everything before the entry that does not parse.
    let cut = serde_json::from_str::<Json>(&fixed)
        .err()
        .and_then(|error| {
            let head = fixed.get(..error_offset(&fixed, &error))?;
            let end = head.rfind([',', '{']).filter(|end| *end > 0)?;
            Some(closed(head[..end].trim_end().trim_end_matches(',')))
        });
    let repaired = closed(&fixed);
    let rows = [Some(base.clone()), Some(fixed), Some(repaired), cut]
        .iter()
        .flatten()
        .find_map(|text| match Json::parse(text) {
            Ok(Json::Dict(rows)) => Some(rows),
            _ => None,
        });

    let mut found: Vec<(String, Json)> = Vec::new();
    let mut places: HashMap<&str, usize> = HashMap::new();
    for (pattern, latest_wins) in [
        (r#""([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*(\[[^\[\]]*\])"#, true),
        (
            r#""([A-Za-z_][A-Za-z0-9_]*)"\s*:\s*("(?:[^"\\]|\\.)*"|true|false|null|-?[0-9]+(?:\.[0-9]+)?)"#,
            false,
        ),
    ] {
        for hit in regex(pattern)?.captures_iter(if latest_wins { &base } else { &scanned }) {
            let (_, [key, value]) = hit.extract();
            let Ok(value) = Json::parse(value) else {
                continue;
            };
            match places.get(key) {
                Some(at) if latest_wins => found[*at].1 = value,
                Some(_) => {}
                None => {
                    places.insert(key, found.len());
                    found.push((key.to_owned(), value));
                }
            }
        }
    }
    let Some(mut rows) = rows else {
        return Some(found).filter(|found| !found.is_empty());
    };
    let known: HashSet<String> = rows.iter().map(|row| row.0.clone()).collect();
    rows.extend(found.into_iter().filter(|row| !known.contains(&row.0)));
    Some(rows)
}

/// Where the text stops being JSON; an unterminated string counts from its opening quote.
fn error_offset(text: &str, error: &serde_json::Error) -> usize {
    if !error.is_eof() {
        return error.column().saturating_sub(1);
    }
    let (mut opened, mut escaped) = (None, false);
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            _ if escaped => escaped = false,
            b'\\' if opened.is_some() => escaped = true,
            b'"' => opened = opened.is_none().then_some(at),
            _ => {}
        }
    }
    opened.unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(line: &str) -> String {
        salvage(line).map_or("None".into(), |rows| {
            expose(&Json::Dict(rows).dumps(false, false))
        })
    }

    #[test]
    fn salvaged_results_match_the_python() {
        for (line, expected) in [
            (r#"{"a": {"b": 1}}"#, r#"{"a": {"b": 1}, "b": 1}"#),
            (r#"[{"a": 1}]"#, r#"{"a": 1}"#),
            ("[1, 2]", "None"),
            ("{'a': 1}", "None"),
            (
                r#"{"a": True, "b": , "c": [1,2,],}"#,
                r#"{"a": true, "b": null, "c": [1, 2]}"#,
            ),
            (r#"{"a": 1, "b": xyz, "c": 3}"#, r#"{"a": 1, "c": 3}"#),
            (r#"{"a": 1, "b": "x, y}"#, r#"{"a": 1}"#),
            (
                r#"{"a": [18446744073709551615, "18446744073709551615"], "b": -99999999999999999999, "c": 0.30000000000000004, "d": -0, "e": 1e400,}"#,
                r#"{"a": [18446744073709551615, "18446744073709551615"], "b": -99999999999999999999, "c": 0.30000000000000004, "d": 0, "e": null}"#,
            ),
        ] {
            assert_eq!(result(line), expected, "{line}");
        }
    }

    #[test]
    fn the_limit_holds_while_a_descendant_keeps_the_pipes() {
        let started = Instant::now();
        let limit = Duration::from_millis(300);
        for script in ["sleep 5 & exit 0", "sleep 5; exit 0"] {
            assert_eq!(run(&["sh", "-c", script], limit).unwrap(), None);
        }
        assert!(started.elapsed() < Duration::from_secs(4));
        let done = run(&["sh", "-c", "echo a; echo b >&2; kill -9 $$"], limit * 10).unwrap();
        assert_eq!(done, Some((-9, b"a\n".to_vec(), b"b\n".to_vec())));
    }

    #[test]
    fn output_is_cut_but_the_result_line_is_whole() {
        let reply = envelope("héllo\n{\"n\": 1}\n\n", "boom", 3, 2);
        assert_eq!(
            Json::Dict(reply).dumps(false, false),
            r#"{"ok": false, "exit_code": 3, "stdout": "hé", "stderr": "bo", "sandboxed": true, "result": {"n": 1}}"#
        );
    }

    #[test]
    fn sessions_and_workspaces_are_named_as_before() {
        assert_eq!(session_id(" "), session_id("default"));
        assert_eq!(session_id("default"), "cm-37a8eec1ce19687d");
        let home = Some(Path::new("/home/x"));
        assert_eq!(workspace_root("~/runs", home).unwrap(), "/home/x/runs");
        for bad in ["runs", "/a:b", "/a\nb", "/a\rb"] {
            assert_eq!(workspace_root(bad, home).unwrap_err().1, 2, "{bad:?}");
        }
    }

    #[test]
    fn arguments_follow_argparse() {
        let parse =
            |args: &[&str]| Options::parse(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let options = parse(&["--code", "- x", "--time=9999", "--net", "--sess", "s"])
            .unwrap()
            .unwrap();
        assert_eq!(
            (
                &*options.code,
                options.timeout,
                options.net,
                &*options.session
            ),
            ("- x", 600, true, "s")
        );
        assert!(parse(&["--code", "--net"]).is_err());
        assert!(parse(&["--timeout", "soon"]).is_err());
        assert_eq!(parse(&["--session", "s", "-h"]), Ok(None));
    }

    #[test]
    fn from_test_mios_fleet_runtime() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name).to_str().unwrap().to_owned();
        let (session, shared) = (at("session"), at("shared"));
        // A child writes the stub: a descriptor open here could leak into another test's fork
        // and make the stub "text file busy".
        let stub = r#"printf '#!/bin/sh\nprintf %%s "$MIOS_CODERUN_WORKSPACE_ROOT" > "%s"\n' "$2" > "$1"; chmod +x "$1""#;
        let made = Command::new("sh")
            .args(["-c", stub, "sh", &session, &shared])
            .status();
        assert!(made.unwrap().success());

        let paths = "[paths]\ncoderun_workspace_root = \"~/custom\"\n[code_mode]\nenable = true\n";
        let configured = format!("{paths}workspace_root = \"{}\"\n", at("config"));
        let (coderun, codemode) = (
            "MIOS_CODERUN_WORKSPACE_ROOT",
            "MIOS_CODEMODE_WORKSPACE_ROOT",
        );
        let refused = "refusing unsandboxed run";
        let invalid = "workspace path must be absolute";
        // (mios.toml, environment, workspace root or None, exit status, reason)
        for (config, vars, root, code, reason) in [
            (paths, vec![], Some(at("home/custom")), 126, refused),
            (&configured, vec![], Some(at("config")), 126, refused),
            (
                &configured,
                vec![(coderun, at("override"))],
                Some(at("override")),
                126,
                refused,
            ),
            (
                &configured,
                vec![(coderun, at("shared-root")), (codemode, at("own"))],
                Some(at("own")),
                126,
                refused,
            ),
            (paths, vec![(coderun, "relative".into())], None, 2, invalid),
            (paths, vec![(coderun, at("bad\npath"))], None, 2, invalid),
            (paths, vec![(coderun, at("bad\rpath"))], None, 2, invalid),
            (paths, vec![(coderun, at("bad:option"))], None, 2, invalid),
        ] {
            let _ = fs::remove_file(&shared);
            let options = Options {
                code: "print(1)".into(),
                session: "proof".into(),
                timeout: 60,
                ..Default::default()
            };
            let env = |name: &str| match name {
                // Its container inspection fails: the sandbox never runs.
                "MIOS_PODMAN_BIN" => Some("false".into()),
                "MIOS_CODERUN_SESSION_BIN" => Some(session.clone()),
                _ => Some(vars.iter().find(|var| var.0 == name)?.1.clone()),
            };
            let home = at("home");
            let ended = execute(
                options,
                &config.parse::<toml::Table>().unwrap().into(),
                env,
                Some(Path::new(&home)),
            );
            let (why, status) = ended.unwrap_err();
            assert_eq!(status, code, "{vars:?}: {why}");
            assert!(why.contains(reason), "{vars:?}: {why}");
            let reply: serde_json::Value = serde_json::from_str(&refusal(why.clone())).unwrap();
            assert_eq!(
                reply,
                serde_json::json!({"ok": false, "error": why, "sandboxed": true})
            );
            assert_eq!(fs::read_to_string(&shared).ok(), root, "{vars:?}");
            if let Some(root) = root {
                let snippet = Path::new(&root)
                    .join(session_id("proof"))
                    .join("snippet.py");
                assert_eq!(fs::read_to_string(snippet).unwrap(), "print(1)");
            }
        }
        let bad = fs::read_dir(dir.path()).unwrap().flatten();
        assert_eq!(
            bad.filter(|e| e.file_name().as_bytes().starts_with(b"bad"))
                .count(),
            0
        );
    }
}
