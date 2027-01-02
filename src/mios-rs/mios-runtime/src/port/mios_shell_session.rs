// AI-hint: Runs commands in persistent per-chat tmux shells under [shell_session], framing each with a nonce to return its output, exit code and cwd, and reaps idle sessions.
// AI-related: usr/share/mios/mios.toml [shell_session], usr/lib/systemd/system/mios-shell-session-gc.service, usr/share/doc/mios/manual/ch56-persistent-shell-sessions.md
use crate::support::{self, Json};
use mios_resolver::layers;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-shell-session", main)];

const MARKER: &str = "__MIOS_PTY__";
const PREFIX: &str = "mios-";
const LIST: &[&str] = &["list-sessions", "-F", "#{session_name} #{session_activity}"];
/// Echo and prompt off, so a capture is output and not a terminal transcript.
const INIT: &str = "stty -echo 2>/dev/null; PS1=''; PS2=''; clear 2>/dev/null || true\n";

struct Shells {
    cfg: Value,
    socket: String,
    conf: Option<String>,
}

impl Shells {
    fn load() -> Self {
        // A layer this account may not read is left out, and so is one that does not parse.
        let merged = mios_resolver::resolve_merged_readable(None, false)
            .map(|(merged, _)| merged)
            .or_else(|_| {
                let mut paths = layers::resolve_layer_paths(None);
                paths.retain(|path| layers::merge_layer_files(&[path]).is_ok());
                layers::merge_layer_files(&paths)
            })
            .ok();
        let cfg = merged
            .and_then(|all: Value| all.get("shell_session").cloned())
            .unwrap_or(Value::Table(Default::default()));
        let mut shells = Shells {
            cfg,
            socket: String::new(),
            conf: None,
        };
        shells.socket = shells.text("socket_name", "mios");
        shells
    }

    fn text(&self, key: &str, default: &str) -> String {
        let value = self.cfg.get(key).and_then(Value::as_str);
        value.unwrap_or(default).to_owned()
    }

    fn number(&self, key: &str, default: f64) -> f64 {
        match self.cfg.get(key) {
            Some(Value::Integer(n)) => Some(*n as f64),
            Some(Value::Float(n)) => Some(*n),
            Some(Value::String(n)) => n.trim().parse().ok(),
            _ => None,
        }
        .unwrap_or(default)
    }

    fn enabled(&self) -> bool {
        match self.cfg.get("enable") {
            Some(Value::Boolean(on)) => *on,
            Some(Value::Integer(n)) => *n != 0,
            Some(Value::String(s)) => !s.is_empty(),
            _ => false,
        }
    }

    fn state_dir(&self) -> String {
        self.text("state_dir", "/var/lib/mios/shell-sessions")
    }

    /// tmux applies history-limit only to panes made after it is set, so it has to arrive by file.
    fn with_conf(mut self) -> Self {
        let dir = self.state_dir();
        let path = format!("{}/tmux.conf", dir.trim_end_matches('/'));
        let limit = self.number("history_limit", 50000.0) as i64;
        let body = format!("set -g history-limit {limit}\n");
        // An empty state_dir must not become a file in /.
        let ready = !dir.is_empty()
            && fs::create_dir_all(&dir).is_ok()
            && (fs::read(&path).is_ok_and(|old| old == body.as_bytes())
                || fs::write(&path, body).is_ok());
        self.conf = ready.then_some(path);
        self
    }

    /// The command's stdout, or None when tmux is missing, hangs or fails.
    fn tmux(&self, args: &[&str]) -> Option<String> {
        let mut argv = vec!["tmux"];
        if let Some(conf) = &self.conf {
            argv.extend(["-f", conf]);
        }
        argv.extend(["-L", &self.socket]);
        argv.extend(args);
        let done = support::run(&argv, None, Some(Duration::from_secs(10))).ok()?;
        (done.code == 0 && !done.timed_out)
            .then(|| String::from_utf8_lossy(&done.stdout).into_owned())
    }

    fn sessions(&self) -> Option<Vec<(String, String)>> {
        let rows = self.tmux(LIST)?;
        let rows = rows.lines().filter_map(|line| {
            let mut words = line.split_whitespace().map(str::to_owned);
            let name = words.next().filter(|name| name.starts_with(PREFIX))?;
            Some((name, words.next().unwrap_or_default()))
        });
        Some(rows.collect())
    }

    fn ensure(&self, key: &str) -> Result<(), String> {
        if self.tmux(&["has-session", "-t", key]).is_some() {
            return Ok(());
        }
        let cap = match self.number("max_sessions", 8.0) as i64 {
            0 => 8,
            cap => cap,
        };
        if self.sessions().map_or(0, |all| all.len() as i64) >= cap {
            return Err(format!("session cap reached ({cap}); kill one first"));
        }
        let _ = fs::create_dir_all(format!("{}/{key}", self.state_dir().trim_end_matches('/')));
        let shell = self.text("shell", "/bin/bash");
        self.tmux(&["new-session", "-d", "-s", key, &shell])
            .ok_or("tmux could not start the session")?;
        self.tmux(&["send-keys", "-t", key, INIT, "Enter"]);
        sleep(Duration::from_millis(150));
        Ok(())
    }

    fn exec(&self, key: &str, command: &str, timeout: f64) -> Result<Json, Json> {
        let failed = |error: &str| dict(vec![("ok", Json::Bool(false)), ("error", text(error))]);
        self.ensure(key).map_err(|error| failed(&error))?;
        let nonce = nonce().map_err(|error| failed(&format!("no random source: {error}")))?;
        self.tmux(&["send-keys", "-t", key, &framed(command, &nonce), "Enter"]);
        let limit = if timeout == 0.0 {
            self.number("timeout_s", 120.0)
        } else {
            timeout
        };
        let start = Instant::now();
        while start.elapsed().as_secs_f64() < limit {
            match self.tmux(&["capture-pane", "-p", "-J", "-S", "-", "-t", key]) {
                Some(pane) => {
                    if let Some((output, code, cwd)) = parse_result(&pane, &nonce) {
                        let output = elide(
                            output,
                            self.number("max_output_chars", 24000.0) as i64,
                            self.number("max_output_lines", 400.0) as i64,
                        );
                        self.touch(key);
                        return Ok(dict(vec![
                            ("ok", Json::Bool(code == Some(0))),
                            ("output", Json::Str(output)),
                            ("exit_code", code.map_or(Json::Null, Json::Int)),
                            ("cwd", text(cwd)),
                            ("session", text(key)),
                        ]));
                    }
                }
                // The command ended its own shell: no marker will ever come.
                None if self.tmux(&["has-session", "-t", key]).is_none() => {
                    return Err(dict(vec![
                        ("ok", Json::Bool(false)),
                        (
                            "error",
                            text("the session exited while running this command"),
                        ),
                        ("exit_code", Json::Null),
                        ("session", text(key)),
                    ]));
                }
                None => {}
            }
            sleep(Duration::from_millis(200));
        }
        Err(dict(vec![
            ("ok", Json::Bool(false)),
            ("error", text("timed out waiting for the command to finish")),
            ("session", text(key)),
        ]))
    }

    fn touch(&self, key: &str) {
        let dir = format!("{}/{key}", self.state_dir().trim_end_matches('/'));
        if fs::create_dir_all(&dir).is_ok() {
            let _ = fs::write(format!("{dir}/last"), support::float_repr(now()));
        }
    }

    fn gc(&self) -> Json {
        let Some(sessions) = self.sessions() else {
            return dict(vec![
                ("ok", Json::Bool(true)),
                ("reaped", Json::List(vec![])),
                ("note", text("no tmux server")),
            ]);
        };
        let (idle, now) = (self.number("idle_s", 1800.0), now());
        let mut reaped = Vec::new();
        for (name, active) in sessions {
            if is_idle(&active, now, idle) {
                self.tmux(&["kill-session", "-t", &name]);
                reaped.push(Json::Str(name));
            }
        }
        dict(vec![
            ("ok", Json::Bool(true)),
            ("reaped", Json::List(reaped)),
        ])
    }
}

fn text(value: &str) -> Json {
    Json::Str(value.into())
}

fn dict(rows: Vec<(&str, Json)>) -> Json {
    Json::Dict(rows.into_iter().map(|(k, v)| (k.into(), v)).collect())
}

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn nonce() -> std::io::Result<String> {
    let mut bytes = [0; 16];
    fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// The marker is printed in two pieces, so an echo of the command line never reads as one.
fn framed(command: &str, nonce: &str) -> String {
    format!(
        "printf '%s%s\\n' \"{MARKER}\" \"{nonce}-BEGIN\"\n{command}\n\
         printf '%s%s\\n' \"{MARKER}\" \"{nonce} $? $PWD\"\n"
    )
}

/// A missing or unreadable timestamp is not idle: bad bookkeeping never kills a session.
fn is_idle(active: &str, now: f64, idle: f64) -> bool {
    active
        .parse::<f64>()
        .is_ok_and(|last| last > 0.0 && now - last > idle)
}

/// A tmux-safe session name; a cut one keeps a digest so two long ids never share a shell.
fn session_key(id: &str) -> String {
    let words: Vec<_> = id
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .filter(|word| !word.is_empty())
        .collect();
    let joined = words.join("-");
    let clean = joined.trim_matches('-');
    let digest = || format!("{:x}", Sha256::digest(id));
    match clean.len() {
        0 => format!("{PREFIX}{}", &digest()[..16]),
        1..=48 => format!("{PREFIX}{clean}"),
        _ => format!("{PREFIX}{}-{}", &clean[..39], &digest()[..8]),
    }
}

/// (output, exit code, cwd) between this nonce's markers, or None while the command runs.
fn parse_result<'a>(pane: &'a str, nonce: &str) -> Option<(&'a str, Option<i64>, &'a str)> {
    let end = format!("{MARKER}{nonce} ");
    let at = match pane.rfind(&format!("\n{end}")) {
        Some(at) => at + 1,
        None if pane.starts_with(&end) => 0,
        None => return None,
    };
    let line = pane[at + end.len()..].split('\n').next()?;
    let (code, cwd) = line.split_once(' ').unwrap_or((line, ""));
    let mut body = &pane[..at];
    if let Some(begin) = body.rfind(&format!("{MARKER}{nonce}-BEGIN")) {
        body = body[begin..].split_once('\n').map_or("", |cut| cut.1);
    }
    Some((body.trim_matches('\n'), code.parse().ok(), cwd.trim()))
}

/// Keep the head and tail of `text`, and say how much of the middle is gone. A limit of 0 is none.
fn elide(text: &str, max_chars: i64, max_lines: i64) -> String {
    let marker = |kind: &str, n: usize| {
        format!(
            "\n…⟪shell: {n} {kind} OMITTED from the middle — NOT shown. Report ONLY the content \
             shown above and below and say it continues. Do NOT infer, complete, or invent the \
             omitted {kind}, items, PIDs, names, counts, or values.⟫\n"
        )
    };
    let split = |total: usize, max: i64| {
        let head = ((max as f64 * 0.6) as i64).max(1);
        let (head, tail) = (head as usize, (max - head).max(1) as usize);
        (max > 0 && total > max as usize && total > head + tail)
            .then(|| (head, total - tail, total - head - tail))
    };
    let mut text = text.to_owned();
    let lines: Vec<_> = text
        .split_terminator(['\n', '\u{2028}', '\u{2029}'])
        .collect();
    if let Some((head, tail, gone)) = split(lines.len(), max_lines) {
        text = lines[..head].join("\n") + &marker("lines", gone) + &lines[tail..].join("\n");
    }
    let chars: Vec<char> = text.chars().collect();
    if let Some((head, tail, gone)) = split(chars.len(), max_chars) {
        let part = |cut: &[char]| cut.iter().collect::<String>();
        text = part(&chars[..head]).trim_end().to_owned()
            + &marker("characters", gone)
            + part(&chars[tail..]).trim_start();
    }
    text
}

const TOP_USAGE: &str = "usage: mios-shell-session [-h] {exec,gc,list,kill} ...\n";
const HELP_ROW: &str = "show this help message and exit\n";

fn usage(action: &str) -> String {
    match action {
        "exec" => "usage: mios-shell-session exec [-h] [--session SESSION] [--timeout TIMEOUT]\n                               command\n".into(),
        "kill" => "usage: mios-shell-session kill [-h] [--session SESSION]\n".into(),
        "" => TOP_USAGE.into(),
        _ => format!("usage: mios-shell-session {action} [-h]\n"),
    }
}

fn help(action: &str) -> i32 {
    let rows = match action {
        "" => format!("\npersistent shell sessions (SHELL-01)\n\npositional arguments:\n  {{exec,gc,list,kill}}\n\noptions:\n  -h, --help           {HELP_ROW}"),
        "exec" => format!("\npositional arguments:\n  command\n\noptions:\n  -h, --help         {HELP_ROW}  --session SESSION\n  --timeout TIMEOUT\n"),
        "kill" => format!("\noptions:\n  -h, --help         {HELP_ROW}  --session SESSION\n"),
        _ => format!("\noptions:\n  -h, --help  {HELP_ROW}"),
    };
    let _ = write!(std::io::stdout(), "{}{rows}", usage(action));
    0
}

fn refuse(action: &str, error: &str) -> i32 {
    let gap = if action.is_empty() { "" } else { " " };
    let _ = writeln!(
        std::io::stderr(),
        "{}mios-shell-session{gap}{action}: error: {error}",
        usage(action)
    );
    2
}

#[derive(Debug, PartialEq)]
struct Request {
    action: String,
    command: String,
    session: String,
    timeout: f64,
}

/// The option `arg` names, by any unambiguous prefix, and its `=value`.
fn option<'a>(arg: &'a str, action: &str) -> Option<(&'static str, Option<&'a str>)> {
    if arg.starts_with("-h") {
        return Some(("--help", None));
    }
    let (flag, value) = arg
        .split_once('=')
        .map_or((arg, None), |(flag, value)| (flag, Some(value)));
    let known: &[&str] = match action {
        "exec" => &["--help", "--session", "--timeout"],
        "kill" => &["--help", "--session"],
        _ => &["--help"],
    };
    let named = known.iter().find(|name| name.starts_with(flag));
    named.filter(|_| flag.len() > 2).map(|name| (*name, value))
}

/// A dash starts an option unless the text is a negative number or holds a space.
fn is_flag(arg: &str, action: &str) -> bool {
    option(arg, action).is_some()
        || arg.strip_prefix('-').is_some_and(|rest| {
            !rest.is_empty()
                && !rest.contains(' ')
                && !(rest.parse::<f64>().is_ok()
                    && rest.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
        })
}

fn parse(args: &[String]) -> Result<Request, i32> {
    let mut request = Request {
        action: String::new(),
        command: String::new(),
        session: "default".into(),
        timeout: 0.0,
    };
    let (mut command, mut extra, mut literal) = (None, Vec::new(), false);
    let mut rest = args.iter().map(String::as_str).peekable();
    while let Some(arg) = rest.next() {
        let action = request.action.as_str();
        if !literal && arg == "--" {
            // One before the action only ends the top-level options.
            literal = !action.is_empty();
            if literal && action != "exec" {
                extra.push(arg);
            }
        } else if !literal && is_flag(arg, action) {
            let Some((name, value)) = option(arg, action) else {
                extra.push(arg);
                continue;
            };
            if name == "--help" {
                return Err(help(action));
            }
            let value = value.or_else(|| rest.next_if(|next| !is_flag(next, action)));
            let Some(value) = value else {
                let error = format!("argument {name}: expected one argument");
                return Err(refuse(action, &error));
            };
            if name == "--session" {
                request.session = value.into();
            } else {
                request.timeout = value.trim().parse().map_err(|_| {
                    let error = format!("argument --timeout: invalid float value: '{value}'");
                    refuse(action, &error)
                })?;
            }
        } else if action.is_empty() {
            if !["exec", "gc", "list", "kill"].contains(&arg) {
                let error = format!("argument action: invalid choice: '{arg}' (choose from 'exec', 'gc', 'list', 'kill')");
                return Err(refuse("", &error));
            }
            request.action = arg.into();
        } else if action == "exec" && command.is_none() {
            command = Some(arg);
        } else {
            extra.push(arg);
        }
    }
    if request.action == "exec" && command.is_none() {
        let error = "the following arguments are required: command";
        return Err(refuse("exec", error));
    }
    if request.action.is_empty() {
        let error = "the following arguments are required: action";
        return Err(refuse("", error));
    }
    if !extra.is_empty() {
        let error = format!("unrecognized arguments: {}", extra.join(" "));
        return Err(refuse("", &error));
    }
    request.command = command.unwrap_or_default().into();
    Ok(request)
}

/// Exits 0 for every answered request: the JSON carries the outcome, and a status would read as a dispatch failure.
fn main(args: &[String]) -> i32 {
    let request = match parse(args) {
        Ok(request) => request,
        Err(code) => return code,
    };
    let shells = Shells::load();
    let key = session_key(&request.session);
    let answer = match request.action.as_str() {
        "gc" => shells.gc(),
        "exec" if !shells.enabled() => dict(vec![
            ("ok", Json::Bool(false)),
            ("error", text("[shell_session].enable is false")),
        ]),
        "exec" => shells
            .with_conf()
            .exec(&key, &request.command, request.timeout)
            .unwrap_or_else(|failure| failure),
        "list" => {
            let names = shells.with_conf().sessions().unwrap_or_default();
            let names = names.into_iter().map(|row| Json::Str(row.0)).collect();
            dict(vec![
                ("ok", Json::Bool(true)),
                ("sessions", Json::List(names)),
            ])
        }
        _ => {
            let killed = shells.with_conf().tmux(&["kill-session", "-t", &key]);
            dict(vec![
                ("ok", Json::Bool(killed.is_some())),
                ("session", Json::Str(key)),
            ])
        }
    };
    let _ = writeln!(std::io::stdout(), "{}", answer.dumps(false, true));
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_names_and_results_are_read_and_framed() {
        let (long, cut) = ("z".repeat(70), format!("mios-{}-de12288a", "z".repeat(39)));
        // The same first 80 letters, and still two shells.
        let [alpha, beta] = ["-alpha", "-beta"].map(|end| "s".repeat(80) + end);
        let [a, b] = ["5d9fd56e", "fd20febd"].map(|end| format!("mios-{}-{end}", "s".repeat(39)));
        for (id, key) in [
            ("default", "mios-default"),
            ("a/../b", "mios-a-b"),
            ("-a--b_c-", "mios-a--b_c"),
            ("a-/b", "mios-a--b"),
            ("", "mios-e3b0c44298fc1c14"),
            ("日本", "mios-cf2abf0c5be326cb"),
            (&long, &cut),
            (&alpha, &a),
            (&beta, &b),
            ("../../etc/passwd", "mios-etc-passwd"),
            ("a; rm -rf /", "mios-a-rm--rf"),
        ] {
            assert_eq!(session_key(id), key, "{id}");
        }

        let (n, old) = ("ab".repeat(8), "cd".repeat(8));
        let running =
            format!("{MARKER}{old} 0 /old\n{MARKER}{n}-BEGIN\n\nhi\n{MARKER}{old} 0 /x\n");
        let ended = format!("{running}{MARKER}{n} 7 /a b\n\n");
        let output = format!("hi\n{MARKER}{old} 0 /x");
        let echoed = format!("{MARKER}{n} $? $PWD");
        let zero =
            format!("prompt$ x\n{MARKER}{n}-BEGIN\nline one\nline two\n{MARKER}{n} 0 /tmp\n");
        let missing = format!("{MARKER}{n}-BEGIN\nboom\n{MARKER}{n} 127 /home/u\n");
        let twice = format!(
            "{MARKER}{n}-BEGIN\n{MARKER}{n} 1 /old\nmore real output\n{MARKER}{n} 0 /new\n"
        );
        let kept = format!("{MARKER}{n} 1 /old\nmore real output");
        let bare = format!("here is the literal prefix {MARKER} and no nonce\n");
        for (label, pane, result) in [
            ("only another nonce ended", &running, None),
            ("ended", &ended, Some((output.as_str(), Some(7), "/a b"))),
            ("echoed, so no exit code", &echoed, Some(("", None, "$PWD"))),
            (
                "exit 0",
                &zero,
                Some(("line one\nline two", Some(0), "/tmp")),
            ),
            ("exit 127", &missing, Some(("boom", Some(127), "/home/u"))),
            (
                "the last end counts",
                &twice,
                Some((&kept, Some(0), "/new")),
            ),
            ("a prefix without a nonce", &bare, None),
            ("nothing yet", &String::new(), None),
        ] {
            assert_eq!(parse_result(pane, &n), result, "{label}");
        }
        assert_eq!(
            framed("echo hi", &n),
            format!(
                "printf '%s%s\\n' \"{MARKER}\" \"{n}-BEGIN\"\necho hi\n\
                 printf '%s%s\\n' \"{MARKER}\" \"{n} $? $PWD\"\n"
            )
        );
        let [one, two] = [nonce().unwrap(), nonce().unwrap()];
        assert!(one != two && one.len() == 32 && one.chars().all(|c| c.is_ascii_hexdigit()));

        let lines: Vec<_> = (1..=5000).map(|n| n.to_string()).collect();
        let text = elide(&lines.join("\n"), 0, 10);
        assert!(
            text.starts_with("1\n2\n3\n4\n5\n6\n…⟪shell: 4990 lines OMITTED from the middle — ")
        );
        assert!(text.ends_with("or values.⟫\n4997\n4998\n4999\n5000"));
        let text = elide(&"é".repeat(900), 300, 10);
        assert!(text.starts_with(&("é".repeat(180) + "\n…⟪shell: 600 characters")));
        assert!(text.ends_with(&("⟫\n".to_owned() + &"é".repeat(120))));
        assert_eq!(elide("a\nb", 3, 2), "a\nb");

        // A bad timestamp is never idle.
        for active in ["100", "150", "", "x", "0", "-5"] {
            assert_eq!(is_idle(active, 200.0, 99.0), active == "100", "{active}");
        }

        for (args, request) in [
            (
                &["exec", "--sess=a b", "--timeout", "-1", "-x foo"][..],
                Ok(("-x foo", "a b", -1.0)),
            ),
            (&["exec", "--", "-x"][..], Ok(("-x", "default", 0.0))),
            (&["exec"][..], Err(2)),
            (&["exec", "-x"][..], Err(2)),
            (&["exec", "a", "b"][..], Err(2)),
            (&["exec", "--timeout", "x", "a"][..], Err(2)),
            (&["kill", "--session", "-q"][..], Err(2)),
            (&["list", "--"][..], Err(2)),
            (&["bogus"][..], Err(2)),
            (&[][..], Err(2)),
        ] {
            let words: Vec<_> = args.iter().map(|arg| arg.to_string()).collect();
            let read = parse(&words);
            let read = read.as_ref().map(|r| (&*r.command, &*r.session, r.timeout));
            assert_eq!(read.map_err(|code| *code), request, "{args:?}");
        }
    }
}
