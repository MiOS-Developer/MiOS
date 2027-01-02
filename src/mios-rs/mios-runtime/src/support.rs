// AI-hint: What the ported tools share: the merged SSOT, Python-compatible JSON text, --help/--version, HTTP and timed commands.
// AI-related: usr/libexec/mios/mios_cli.py, usr/lib/mios/mios_toml.py
use std::{
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{fs::PermissionsExt, process::CommandExt},
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

pub type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// `mios_toml.load_merged()`: every layer that parses, highest first, the settings only root decides
/// put back, ports derived.
pub fn config() -> Outcome<toml::Value> {
    Ok(mios_resolver::resolve_merged_tolerant(None)?)
}

/// `a.b.c` in `table`.
pub fn at<'a>(table: &'a toml::Value, dotted: &str) -> Option<&'a toml::Value> {
    dotted.split('.').try_fold(table, |node, key| node.get(key))
}

/// The version `mios_cli.version_string()` reports.
pub fn version() -> String {
    let named = std::env::var("MIOS_VERSION_FILE").unwrap_or_default();
    [
        named.as_str(),
        "/usr/share/mios/VERSION",
        "/VERSION",
        "/etc/mios/VERSION",
    ]
    .iter()
    .filter(|path| !path.is_empty())
    .filter_map(|path| std::fs::read_to_string(path).ok())
    .find_map(|text| {
        text.trim()
            .lines()
            .next()
            .map(|line| line.trim().to_owned())
            .filter(|v| !v.is_empty())
    })
    .unwrap_or_else(|| "unknown".into())
}

/// `mios_cli.standard_flags()`: answer an exact --version or --help before any `--`.
pub fn standard_flags(program: &str, doc: &str, args: &[String]) -> Option<i32> {
    let mut asked = args.iter().take_while(|arg| *arg != "--");
    let version_asked = asked.clone().any(|arg| arg == "--version");
    if version_asked {
        println!("{program} {}", version());
        return Some(0);
    }
    asked.any(|arg| arg == "--help").then(|| {
        println!(
            "usage: {program} [--help] [--version] [args...]\n\n{}",
            doc.trim()
        );
        0
    })
}

/// JSON that keeps key order and prints what Python's json.dumps prints.
#[derive(Clone, Debug, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<Json>),
    Dict(Vec<(String, Json)>),
}

impl Json {
    /// `json.loads(text)`, with Python's error text.
    pub fn parse(text: &str) -> Outcome<Json> {
        Ok(crate::json_parse::parse(text)?)
    }
    /// `parse`, refusing what `Json` cannot hold unchanged: for a file that is written back.
    pub fn parse_exact(text: &str) -> Outcome<Json> {
        Ok(crate::json_parse::parse_exact(text)?)
    }
    /// `parse_exact`, refusing an object with one key twice.
    pub fn parse_unique(text: &str) -> Outcome<Json> {
        Ok(crate::json_parse::parse_unique(text)?)
    }
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Dict(rows) => rows.iter().rev().find(|row| row.0 == key).map(|row| &row.1),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(text) => Some(text),
            _ => None,
        }
    }
    /// `json.dumps(value)`; `sort` is sort_keys, `ascii` is ensure_ascii (Python's default is true).
    pub fn dumps(&self, sort: bool, ascii: bool) -> String {
        let mut out = String::new();
        self.write(&mut out, sort, ascii, (", ", ": "), None, 0);
        out
    }
    /// `json.dumps(value, separators=(",", ":"))`
    pub fn compact(&self, sort: bool, ascii: bool) -> String {
        let mut out = String::new();
        self.write(&mut out, sort, ascii, (",", ":"), None, 0);
        out
    }
    /// `json.dumps(value, indent=width)`
    pub fn pretty(&self, width: usize, sort: bool, ascii: bool) -> String {
        let mut out = String::new();
        self.write(&mut out, sort, ascii, (",", ": "), Some(width), 0);
        out
    }
    fn write(
        &self,
        out: &mut String,
        sort: bool,
        ascii: bool,
        sep: (&str, &str),
        indent: Option<usize>,
        depth: usize,
    ) {
        let line = |out: &mut String, depth: usize| {
            if let Some(width) = indent {
                out.push('\n');
                out.push_str(&" ".repeat(width * depth));
            }
        };
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Json::Int(value) => out.push_str(&value.to_string()),
            Json::Float(value) => out.push_str(&float_repr(*value)),
            Json::Str(text) => quote(out, text, ascii),
            Json::List(rows) if rows.is_empty() => out.push_str("[]"),
            Json::Dict(rows) if rows.is_empty() => out.push_str("{}"),
            Json::List(rows) => {
                out.push('[');
                for (index, row) in rows.iter().enumerate() {
                    if index > 0 {
                        out.push_str(sep.0);
                    }
                    line(out, depth + 1);
                    row.write(out, sort, ascii, sep, indent, depth + 1);
                }
                line(out, depth);
                out.push(']');
            }
            Json::Dict(rows) => {
                let mut rows: Vec<_> = rows.iter().collect();
                if sort {
                    rows.sort_by(|a, b| a.0.cmp(&b.0));
                }
                out.push('{');
                for (index, (key, value)) in rows.into_iter().enumerate() {
                    if index > 0 {
                        out.push_str(sep.0);
                    }
                    line(out, depth + 1);
                    quote(out, key, ascii);
                    out.push_str(sep.1);
                    value.write(out, sort, ascii, sep, indent, depth + 1);
                }
                line(out, depth);
                out.push('}');
            }
        }
    }
}

/// Python's repr() of a text: its quotes, backslashes and unprintable characters show.
pub fn repr(text: &str) -> Result<String, regex::Error> {
    let mark = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let hidden = regex::Regex::new(r"[\p{C}\p{Z}--\x20]")?;
    let mut out = String::from(mark);
    for c in text.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            _ if c == '\\' || c == mark => out.extend(['\\', c]),
            _ if hidden.is_match(c.encode_utf8(&mut [0; 4])) => out.push_str(&match c as u32 {
                code @ ..=0xff => format!("\\x{code:02x}"),
                code @ ..=0xffff => format!("\\u{code:04x}"),
                code => format!("\\U{code:08x}"),
            }),
            _ => out.push(c),
        }
    }
    out.push(mark);
    Ok(out)
}

/// Python's repr() of a float: shortest round-trip digits, exponent below 1e-4 and from 1e16.
pub fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "NaN".into();
    }
    if value.is_infinite() {
        return if value > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    let size = value.abs();
    if size != 0.0 && !(1e-4..1e16).contains(&size) {
        let text = format!("{value:e}");
        let places = text
            .split_once('e')
            .and_then(|(digits, _)| digits.split_once('.'));
        let text = even_tie(
            value,
            format!("{value:.*e}", places.map_or(0, |d| d.1.len())),
            text,
        );
        let (digits, power) = text.split_once('e').unwrap_or((&text, "0"));
        let (sign, power) = power.strip_prefix('-').map_or(('+', power), |p| ('-', p));
        return format!("{digits}e{sign}{power:0>2}");
    }
    let text = format!("{value:?}");
    let places = text.split_once('.').map_or(0, |digits| digits.1.len());
    even_tie(value, format!("{value:.places$}"), text)
}

/// Of two shortest texts equally near `value`, the one with the even last digit, as Python picks:
/// 674859749287499.25 prints as …499.2 there and as …499.3 in Rust.
fn even_tie(value: f64, rounded: String, shortest: String) -> String {
    if rounded.parse() == Ok(value) {
        rounded
    } else {
        shortest
    }
}

fn quote(out: &mut String, text: &str, ascii: bool) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (ascii && (c as u32) > 0x7e) => {
                for unit in c.encode_utf16(&mut [0; 2]) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl serde::Serialize for Json {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        match self {
            Json::Null => to.serialize_unit(),
            Json::Bool(value) => to.serialize_bool(*value),
            Json::Int(value) => to.serialize_i64(*value),
            Json::Float(value) => to.serialize_f64(*value),
            Json::Str(value) => to.serialize_str(value),
            Json::List(rows) => to.collect_seq(rows),
            Json::Dict(rows) => to.collect_map(rows.iter().map(|(key, value)| (key, value))),
        }
    }
}

impl<'de> serde::Deserialize<'de> for Json {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        struct Visit;
        impl<'de> serde::de::Visitor<'de> for Visit {
            type Value = Json;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_unit<E>(self) -> Result<Json, E> {
                Ok(Json::Null)
            }
            fn visit_bool<E>(self, value: bool) -> Result<Json, E> {
                Ok(Json::Bool(value))
            }
            fn visit_i64<E>(self, value: i64) -> Result<Json, E> {
                Ok(Json::Int(value))
            }
            fn visit_u64<E>(self, value: u64) -> Result<Json, E> {
                Ok(i64::try_from(value).map_or(Json::Float(value as f64), Json::Int))
            }
            fn visit_f64<E>(self, value: f64) -> Result<Json, E> {
                Ok(Json::Float(value))
            }
            fn visit_str<E>(self, value: &str) -> Result<Json, E> {
                Ok(Json::Str(value.into()))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Json, A::Error> {
                let mut rows = Vec::new();
                while let Some(row) = seq.next_element()? {
                    rows.push(row);
                }
                Ok(Json::List(rows))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Json, A::Error> {
                let mut rows: Vec<(String, Json)> = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, Json>()? {
                    // A repeated key keeps its first place and its last value, as in a Python dict.
                    match rows.iter_mut().find(|row| row.0 == key) {
                        Some(row) => row.1 = value,
                        None => rows.push((key, value)),
                    }
                }
                Ok(Json::Dict(rows))
            }
        }
        from.deserialize_any(Visit)
    }
}

/// `shutil.which(program)`: the file that runs, or None.
pub fn which(program: &str) -> Option<PathBuf> {
    let runnable = |path: &PathBuf| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        return Some(PathBuf::from(program)).filter(runnable);
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    if path.is_empty() {
        return None;
    }
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(runnable)
}

pub struct Finished {
    /// The exit code; minus the signal number when a signal ended it, as subprocess reports.
    pub code: i32,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub timed_out: bool,
}

/// `subprocess.run(argv, input=…, capture_output=True, timeout=…)`; on timeout the child is killed, and
/// what a grandchild still holding the pipes would write is not waited for.
pub fn run(
    argv: &[&str],
    input: Option<&[u8]>,
    timeout: Option<Duration>,
) -> std::io::Result<Finished> {
    let (program, rest) = argv
        .split_first()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "empty command"))?;
    let mut command = Command::new(program);
    command.args(rest);
    run_command(command, input, timeout)
}

/// Reads `pipe` on a thread into bytes that can be taken before the pipe closes.
fn drain(
    pipe: Option<impl Read + Send + 'static>,
) -> (std::thread::JoinHandle<()>, Arc<Mutex<Vec<u8>>>) {
    let kept = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&kept);
    let reader = std::thread::spawn(move || {
        let Some(mut pipe) = pipe else { return };
        let mut chunk = [0; 1 << 16];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => return,
                Ok(size) => into
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .extend_from_slice(&chunk[..size]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    });
    (reader, kept)
}

/// `run` for a command that is already set up.
pub fn run_command(
    mut command: Command,
    input: Option<&[u8]>,
    timeout: Option<Duration>,
) -> std::io::Result<Finished> {
    use std::os::unix::process::ExitStatusExt;
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::inherit()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let feed = child
        .stdin
        .take()
        .zip(input.map(<[u8]>::to_vec))
        .map(|(mut pipe, bytes)| {
            std::thread::spawn(move || {
                let _ = pipe.write_all(&bytes);
            })
        });
    let (out_reader, stdout) = drain(child.stdout.take());
    let (err_reader, stderr) = drain(child.stderr.take());
    let deadline = timeout.map(|limit| Instant::now() + limit);
    let mut timed_out = false;
    let status = loop {
        let ended = child.try_wait()?;
        let closed = out_reader.is_finished()
            && err_reader.is_finished()
            && feed.as_ref().is_none_or(|feed| feed.is_finished());
        if let (Some(status), true) = (ended, closed) {
            break status;
        }
        if deadline.is_some_and(|end| Instant::now() >= end) {
            timed_out = true;
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let taken = |bytes: Arc<Mutex<Vec<u8>>>| {
        std::mem::take(&mut *bytes.lock().unwrap_or_else(PoisonError::into_inner))
    };
    Ok(Finished {
        code: status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        stdout: taken(stdout),
        stderr: taken(stderr),
        timed_out,
    })
}

pub struct Reply {
    pub status: u16,
    pub body: Vec<u8>,
}

/// One HTTP request. An HTTP error status is a Reply; only transport failures are Err.
/// https and proxied requests go through curl, with headers on its stdin so a token never reaches the
/// process list.
pub fn http(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Outcome<Reply> {
    if url.starts_with("https://") {
        return curl(method, url, headers, body, timeout, None);
    }
    if let Some(proxy) = proxy(url) {
        return curl(method, url, headers, body, timeout, Some(&proxy));
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let mut response = match body {
        Some(bytes) => agent.run(request.body(bytes)?)?,
        None => agent.run(request.body(())?)?,
    };
    let status = response.status().as_u16();
    Ok(Reply {
        status,
        body: response
            .body_mut()
            .with_config()
            .limit(256 << 20)
            .read_to_vec()?,
    })
}

/// urllib's rule: http_proxy or https_proxy, as the URL's scheme says, unless no_proxy names the host. A variable in
/// lower case goes before the one in capitals, also when it is empty.
pub fn proxy(url: &str) -> Option<String> {
    let env = |name: &str| {
        let value = std::env::var(name).or_else(|_| std::env::var(name.to_uppercase()));
        value.ok().filter(|value| !value.is_empty())
    };
    let (scheme, host) = url.split_once("://").unwrap_or_default();
    let host = host.split(['/', '?', '#']).next().unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or_default().to_lowercase();
    env(&format!("{}_proxy", scheme.to_lowercase()))
        .filter(|_| !bypasses(&env("no_proxy").unwrap_or_default(), &host))
}

/// `urllib.request.proxy_bypass_environment()` for a lower-case `host[:port]`.
fn bypasses(no_proxy: &str, host: &str) -> bool {
    let bare = match host.rsplit_once(':') {
        Some((name, port)) if port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    no_proxy.split(',').map(str::trim).any(|entry| {
        let entry = entry.trim_start_matches('.').to_lowercase();
        !entry.is_empty()
            && [bare, host]
                .iter()
                .any(|name| entry == "*" || *name == entry || name.ends_with(&format!(".{entry}")))
    })
}

fn curl(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
    proxy: Option<&str>,
) -> Outcome<Reply> {
    let unsafe_text = |text: &str| text.contains(['\n', '\r', '"', '\\']);
    if unsafe_text(url)
        || proxy.is_some_and(unsafe_text)
        || headers
            .iter()
            .any(|h| h.0.contains(['\n', '\r']) || h.1.contains(['\n', '\r']))
    {
        return Err("a header or URL has a line break or quote".into());
    }
    let mut config = String::new();
    for (name, value) in headers {
        let value = value.replace('\\', "\\\\").replace('"', "\\\"");
        config.push_str(&format!("header = \"{name}: {value}\"\n"));
    }
    if let Some(proxy) = proxy {
        config.push_str(&format!("proxy = \"{proxy}\"\nnoproxy = \"\"\n"));
    }
    // The body's file has no name, so nothing is left behind however this program ends.
    let held = body.map(|bytes| -> Outcome<_> {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        file.flush()?;
        config.push_str(&format!(
            "data-binary = \"@/proc/self/fd/{}\"\n",
            file.as_raw_fd()
        ));
        Ok(file)
    });
    let held = held.transpose()?;
    let shared = held.as_ref().map(AsRawFd::as_raw_fd);
    let limit = format!("{:.3}", timeout.as_secs_f64());
    let mut command = Command::new("curl");
    command.args(["-sS", "-X", method, "--max-time", &limit]);
    command.args(["-w", "\n%{http_code}", "-K", "-", "--url", url]);
    // SAFETY: only async-signal-safe calls run between fork and exec, on a descriptor `held` keeps open.
    unsafe {
        command.pre_exec(move || {
            // curl ends with this program instead of finishing the transfer alone.
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            if shared.is_some_and(|fd| libc::fcntl(fd, libc::F_SETFD, 0) < 0) {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        })
    };
    let done = run_command(
        command,
        Some(config.as_bytes()),
        Some(timeout + Duration::from_secs(2)),
    )?;
    if done.code != 0 {
        return Err(String::from_utf8_lossy(&done.stderr)
            .trim()
            .to_owned()
            .into());
    }
    let cut = done
        .stdout
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or("curl gave no status")?;
    let status = String::from_utf8_lossy(&done.stdout[cut + 1..]).parse()?;
    Ok(Reply {
        status,
        body: done.stdout[..cut].to_vec(),
    })
}

/// Replace a file through a temporary one, but only when its text differs: a refresh that changes nothing is then no
/// recorded change of a settings file, and nobody reads a half-written one. It keeps its mode. True when it wrote.
pub fn write_changed(path: &std::path::Path, text: &str) -> std::io::Result<bool> {
    use std::{fs, io::Write, os::unix::fs::PermissionsExt};
    if fs::read(path).is_ok_and(|held| held == text.as_bytes()) {
        return Ok(false);
    }
    let folder = path
        .parent()
        .filter(|folder| !folder.as_os_str().is_empty())
        .unwrap_or(std::path::Path::new("."));
    fs::create_dir_all(folder)?;
    let mode = fs::metadata(path).map_or(0o644, |held| held.permissions().mode() & 0o7777);
    let mut file = tempfile::Builder::new()
        .prefix(".mios-write.")
        .suffix(".tmp")
        .tempfile_in(folder)?;
    file.write_all(text.as_bytes())?;
    file.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    fs::File::open(folder)?.sync_all()?;
    Ok(true)
}

/// The Python interpreter's own behaviour on a closed pipe: die quietly instead of panicking in println!.
pub fn quiet_pipe() {
    // Tests share one process: resetting it there would let any test's broken pipe end the whole run.
    if cfg!(test) {
        return;
    }
    // SAFETY: SIG_DFL is a valid disposition and no other thread runs yet.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_replaced_whole_and_only_when_its_text_differs() {
        use std::{fs, os::unix::fs::MetadataExt};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/list.json");
        let mut held = 0;
        for (text, wrote, mode) in [
            ("a\n", true, 0o644),
            ("a\n", false, 0o600),
            ("b", true, 0o600),
        ] {
            assert_eq!(write_changed(&path, text).unwrap(), wrote, "{text:?}");
            let meta = fs::metadata(&path).unwrap();
            assert_eq!(
                (meta.ino() != held, meta.mode() & 0o777),
                (wrote, if held == 0 { 0o644 } else { mode })
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), text);
            held = meta.ino();
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
                .unwrap();
        }
        assert_eq!(fs::read_dir(dir.path().join("new")).unwrap().count(), 1);
    }

    #[test]
    fn json_floats_and_no_proxy_match_python() {
        let value =
            Json::parse(r#"{"b":[1,2.0,null],"a":"é\n😀","e":{},"f":1e20,"g":0.00001}"#).unwrap();
        assert_eq!(
            value.dumps(false, true),
            r#"{"b": [1, 2.0, null], "a": "\u00e9\n\ud83d\ude00", "e": {}, "f": 1e+20, "g": 1e-05}"#
        );
        assert_eq!(
            value.compact(true, false),
            "{\"a\":\"é\\n😀\",\"b\":[1,2.0,null],\"e\":{},\"f\":1e+20,\"g\":1e-05}"
        );
        assert_eq!(
            Json::parse(r#"{"a":[1]}"#).unwrap().pretty(2, false, true),
            "{\n  \"a\": [\n    1\n  ]\n}"
        );
        // Each text is Python's repr() of the same float.
        for (value, text) in [
            (674859749287499.2, "674859749287499.2"),
            (5.684341886080802e-14, "5.684341886080802e-14"),
            (9007199254740993.0, "9007199254740992.0"),
            (1e16, "1e+16"),
            (1.5e300, "1.5e+300"),
            (5e-324, "5e-324"),
            (0.1 + 0.2, "0.30000000000000004"),
            (-0.0, "-0.0"),
            (100.0, "100.0"),
            (1e22, "1e+22"),
        ] {
            assert_eq!(float_repr(value), text);
        }
        // Each row was checked against urllib.request.proxy_bypass_environment().
        for (list, host, bypass) in [
            ("localhost, .ts.net", "a.ts.net:80", true),
            ("localhost, .ts.net", "ts.net", true),
            ("localhost", "127.0.0.1:8500", false),
            ("127.0.0.1:8500", "127.0.0.1:8500", true),
            ("net", "ts.net", true),
            ("s.net", "ts.net", false),
            ("*", "x", true),
            ("", "x", false),
        ] {
            assert_eq!(bypasses(list, host), bypass, "{list} {host}");
        }
    }

    #[test]
    fn commands_and_http_requests_report_how_they_ended() {
        // No code is expected where the timeout ends the command.
        for (script, input, limit, want) in [
            ("cat; exit 3", Some("hi"), None, (Some(3), "hi")),
            ("kill -9 $$", None, None, (Some(-9), "")),
            ("exec sleep 9", None, Some(50), (None, "")),
            // The grandchild holds the pipe open; what came before it is kept.
            (
                "echo kept; sleep 8 & exit 0",
                None,
                Some(300),
                (None, "kept\n"),
            ),
        ] {
            let begun = Instant::now();
            let done = run(
                &["sh", "-c", script],
                input.map(str::as_bytes),
                limit.map(Duration::from_millis),
            )
            .unwrap();
            assert!(begun.elapsed() < Duration::from_secs(4), "{script}");
            let code = (!done.timed_out).then_some(done.code);
            let stdout = String::from_utf8(done.stdout).unwrap();
            assert_eq!((code, stdout.as_str()), want, "{script}");
        }

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let address = format!("http://{}", server.server_addr());
        let worker = std::thread::spawn(move || {
            [(200u16, "ok"), (404, "no")].map(|(status, text)| {
                let mut request = server.recv().unwrap();
                let mut body = String::new();
                request.as_reader().read_to_string(&mut body).unwrap();
                let seen = (request.url().to_owned(), body);
                let reply = tiny_http::Response::from_string(text).with_status_code(status);
                request.respond(reply).unwrap();
                seen
            })
        });
        let limit = Duration::from_secs(5);
        // The server as a proxy: the target host is never looked up.
        let url = "http://nowhere.invalid/x?y=1";
        let reply = curl("POST", url, &[], Some(b"a\0b"), limit, Some(&address)).unwrap();
        assert_eq!((reply.status, reply.body), (200, b"ok".to_vec()));
        // An HTTP error is a reply.
        let url = format!("{address}/x");
        let reply = http("POST", &url, &[("X-A", "b")], Some(b"{}"), limit).unwrap();
        assert_eq!((reply.status, reply.body), (404, b"no".to_vec()));
        let [(proxied, proxied_body), direct] = worker.join().unwrap();
        assert!(proxied.ends_with("/x?y=1"), "{proxied}");
        assert_eq!(proxied_body, "a\0b");
        assert_eq!(direct, ("/x".to_owned(), "{}".to_owned()));
    }
}
