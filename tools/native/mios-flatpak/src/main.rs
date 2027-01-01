// AI-hint: Native agent-facing flatpak CLI; shells `flatpak` and emits the same JSON envelopes as the bash predecessor, byte for byte (Python json.dumps layout).
// AI-related: usr/libexec/mios/mios-flatpak, usr/libexec/mios/mios-flatpak-run, usr/share/mios/mios.toml [flatpak]
// AI-functions: json_str, Json, emit_envelope, emit_json_error, resolve_scope, resolve_install_id, ssot_flatpak, main

use std::collections::HashSet;
use std::env;
use std::os::unix::fs::MetadataExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode, Stdio};

const USAGE: &str = "AI-hint: Agent-facing JSON-wrapped CLI for managing flatpak packages (search, install, upgrade, run) providing structured output for automated lifecycle management and non-interactive installation.\nAI-related: /usr/libexec/mios/mios-flatpak, /etc/mios/mios.toml, /usr/share/mios/mios.toml, mios-flatpaks, mios-launch, mios-fp-out-XXXXXX, mios-fp-err-XXXXXX\nAI-functions: usage, _run_flatpak, _emit_envelope, _emit_json_error, _resolve_scope\nset -euo pipefail\nset -u";

/// Minimal JSON value rendered exactly like Python's json.dumps defaults.
enum Json {
    Null,
    Bool(bool),
    Int(i64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e && (c as u32) != 0x7f => {
                let mut buf = [0u16; 2];
                for u in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

impl Json {
    fn render(&self, out: &mut String) {
        match self {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(i) => out.push_str(&i.to_string()),
            Json::Str(s) => json_str(s, out),
            Json::Arr(a) => {
                out.push('[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    v.render(out);
                }
                out.push(']');
            }
            Json::Obj(o) => {
                out.push('{');
                for (i, (k, v)) in o.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    json_str(k, out);
                    out.push_str(": ");
                    v.render(out);
                }
                out.push('}');
            }
        }
    }
    fn line(&self) -> String {
        let mut s = String::new();
        self.render(&mut s);
        s
    }
}

fn s(v: &str) -> Json {
    Json::Str(v.to_string())
}

struct Run {
    rc: i32,
    out: String,
    err: String,
}

struct Ctx {
    max_bytes: usize,
    default_scope: String,
    ssot: Option<toml::Table>,
}

/// First readable SSOT layer wins, as the bash predecessor did; MIOS_FLATPAK_SSOT (colon list) overrides the layers.
fn ssot_flatpak() -> Option<toml::Table> {
    let paths: Vec<String> = match env::var("MIOS_FLATPAK_SSOT") {
        Ok(v) if !v.is_empty() => v.split(':').map(String::from).collect(),
        _ => vec![
            "/etc/mios/mios.toml".into(),
            "/usr/share/mios/mios.toml".into(),
        ],
    };
    for p in paths {
        if let Ok(text) = std::fs::read_to_string(&p) {
            if let Ok(t) = text.parse::<toml::Table>() {
                return Some(
                    t.get("flatpak")
                        .and_then(|v| v.as_table())
                        .cloned()
                        .unwrap_or_default(),
                );
            }
        }
    }
    None
}

fn truncate(mut b: Vec<u8>, cap: usize) -> String {
    if b.len() > cap {
        let extra = b.len() - cap;
        b.truncate(cap);
        b.extend_from_slice(format!("\n... [truncated {} bytes; cap {}]\n", extra, cap).as_bytes());
    }
    // `$(cat file)` drops trailing newlines.
    let mut t = String::from_utf8_lossy(&b).into_owned();
    while t.ends_with('\n') {
        t.pop();
    }
    t
}

fn run_capture(ctx: &Ctx, prog: &str, args: &[String]) -> Run {
    match Command::new(prog)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
    {
        Ok(o) => Run {
            rc: o.status.code().unwrap_or(128),
            out: truncate(o.stdout, ctx.max_bytes),
            err: truncate(o.stderr, ctx.max_bytes),
        },
        Err(e) => Run {
            rc: 127,
            out: String::new(),
            err: format!("{}: {}", prog, e),
        },
    }
}

fn run_flatpak(ctx: &Ctx, args: &[String]) -> Run {
    if args.first().map(String::as_str) == Some("run") {
        let bin = env::var("MIOS_FLATPAK_RUN_BIN")
            .unwrap_or_else(|_| "/usr/libexec/mios/mios-flatpak-run".into());
        // This program reads both pipes to the end, so the adapter must not close them.
        env::set_var("MIOS_KEEP_STDIO", "1");
        run_capture(ctx, &bin, &args[1..])
    } else {
        run_capture(ctx, "flatpak", args)
    }
}

fn emit_envelope(verb: &str, id: &str, r: &Run) {
    let o = Json::Obj(vec![
        ("ok", Json::Bool(r.rc == 0)),
        ("verb", s(verb)),
        ("id", if id.is_empty() { Json::Null } else { s(id) }),
        ("exit_code", Json::Int(r.rc as i64)),
        ("stdout", s(&r.out)),
        ("stderr", s(&r.err)),
    ]);
    println!("{}", o.line());
}

fn emit_json_error(verb: &str, msg: &str) {
    println!(
        "{}",
        Json::Obj(vec![
            ("ok", Json::Bool(false)),
            ("verb", s(verb)),
            ("error", s(msg))
        ])
        .line()
    );
}

fn resolve_scope(ctx: &Ctx, a: Option<&String>) -> &'static str {
    match a.map(String::as_str) {
        Some("--system") | Some("system") => "--system",
        Some("--user") | Some("user") => "--user",
        _ => {
            if ctx.default_scope == "user" {
                "--user"
            } else {
                "--system"
            }
        }
    }
}

fn is_root() -> bool {
    std::fs::metadata("/proc/self")
        .map(|m| m.uid() == 0)
        .unwrap_or(false)
}

fn sudo_reexec(args: &[String]) -> ! {
    let me: PathBuf =
        mios_resolver::folded::own_path().unwrap_or_else(|_| PathBuf::from("mios-flatpak"));
    let e = Command::new("sudo").arg("-E").arg(me).args(args).exec();
    emit_json_error("sudo", &format!("exec failed: {}", e));
    std::process::exit(1)
}

fn word_chars(asked: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in asked.chars().chain(std::iter::once(' ')) {
        if c.is_alphanumeric() || c == '_' || c == '-' {
            cur.push(c);
        } else if !cur.is_empty() {
            if !parts.contains(&cur) {
                parts.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    parts.sort_by_key(|p| std::cmp::Reverse(p.chars().count()));
    parts
}

/// Ok(id) to install, or Err(error envelope line) when the ID is unknown and not uniquely guessable.
fn resolve_install_id(id: &str) -> Result<String, String> {
    let remote = env::var("FLATPAK_REMOTE")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "flathub".into());
    let known = Command::new("flatpak")
        .args(["remote-info", &remote, id])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false);
    if known {
        return Ok(id.to_string());
    }
    let asked = id.to_lowercase();
    let parts = word_chars(&asked);
    let mut queries = vec![asked.clone()];
    for p in &parts {
        if !queries.contains(p) {
            queries.push(p.clone());
        }
    }
    let mut rows: Vec<(String, String)> = Vec::new();
    for q in &queries {
        let out = Command::new("flatpak")
            .args(["search", "--columns=application,name", q])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(o) = out {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                if line.contains('\t') {
                    let mut f = line.split('\t');
                    rows.push((
                        f.next().unwrap_or("").to_string(),
                        f.next().unwrap_or("").to_string(),
                    ));
                }
            }
        }
    }
    let wanted: HashSet<String> = std::iter::once(asked.clone())
        .chain(parts.iter().cloned())
        .collect();
    let mut exact: Vec<&String> = Vec::new();
    for (i, n) in &rows {
        if wanted.contains(&n.to_lowercase()) && !exact.contains(&i) {
            exact.push(i);
        }
    }
    if exact.len() == 1 {
        return Ok(exact[0].clone());
    }
    let mut offers: Vec<(String, String)> = Vec::new();
    for (i, n) in &rows {
        if !exact.is_empty() && !exact.contains(&i) {
            continue;
        }
        match offers.iter_mut().find(|(k, _)| k == i) {
            Some(slot) => slot.1 = n.clone(),
            None => offers.push((i.clone(), n.clone())),
        }
    }
    let dym = Json::Arr(
        offers
            .iter()
            .take(8)
            .map(|(i, n)| Json::Obj(vec![("id", s(i)), ("name", s(n))]))
            .collect(),
    );
    Err(Json::Obj(vec![
        ("ok", Json::Bool(false)),
        ("verb", s("install")),
        ("id", s(id)),
        ("error", s("no app with this ID; nothing was installed")),
        ("did_you_mean", dym),
    ])
    .line())
}

fn install_remote(ctx: &Ctx, id: &str) -> String {
    let fp = ctx.ssot.clone().unwrap_or_default();
    let prefer_beta = fp
        .get("prefer_beta")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let default_remote = fp
        .get("default_remote")
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .unwrap_or("flathub")
        .to_string();
    if prefer_beta {
        let ok = Command::new("flatpak")
            .args(["remote-info", "flathub-beta", id])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|st| st.success())
            .unwrap_or(false);
        if ok {
            return "flathub-beta".into();
        }
    }
    default_remote
}

fn flatpak_on_path() -> bool {
    env::var_os("PATH")
        .map(|p| {
            env::split_paths(&p).any(|d| {
                std::fs::metadata(d.join("flatpak"))
                    .map(|m| m.is_file() && m.mode() & 0o111 != 0)
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn v(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

pub fn main() -> ExitCode {
    let argv: Vec<String> = env::args().skip(1).collect();
    if is_root() {
        if let Ok(x) = env::var("XDG_RUNTIME_DIR") {
            if !x.is_empty() && std::fs::metadata(&x).map(|m| m.uid() != 0).unwrap_or(false) {
                env::remove_var("XDG_RUNTIME_DIR");
                if std::path::Path::new("/run/user/0").is_dir() {
                    env::set_var("XDG_RUNTIME_DIR", "/run/user/0");
                }
            }
        }
    }
    let ssot = ssot_flatpak();
    let default_scope = env::var("MIOS_FLATPAK_DEFAULT_SCOPE")
        .ok()
        .or_else(|| {
            ssot.as_ref()
                .and_then(|t| t.get("default_scope"))
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .unwrap_or_else(|| "system".into());
    let ctx = Ctx {
        max_bytes: env::var("MIOS_FLATPAK_MAX_OUTPUT_BYTES")
            .ok()
            .and_then(|x| x.parse().ok())
            .unwrap_or(262144),
        default_scope,
        ssot,
    };
    if !flatpak_on_path() {
        let verb = argv.first().map(String::as_str).unwrap_or("help");
        println!(
            "{{\"ok\":false,\"verb\":\"{}\",\"error\":\"flatpak not on PATH\"}}",
            verb
        );
        return ExitCode::from(1);
    }
    let sub = match argv.first().map(String::as_str) {
        None | Some("-h") | Some("--help") | Some("help") => {
            println!("{}", USAGE);
            return ExitCode::SUCCESS;
        }
        Some(x) => x,
    };
    let rest = &argv[1..];
    let first = rest.first().map(String::as_str).unwrap_or("");
    match sub {
        "search" => {
            if first.is_empty() {
                emit_json_error("search", "query required");
                return ExitCode::from(2);
            }
            let mut limit: usize = 10;
            let mut plain = false;
            let mut i = 1;
            while i < rest.len() {
                match rest[i].as_str() {
                    "-n" if i + 1 < rest.len() => {
                        limit = rest[i + 1].parse().unwrap_or(10);
                        i += 2;
                    }
                    "--plain" => {
                        plain = true;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let r = run_flatpak(
                &ctx,
                &v(&[
                    "search",
                    "--columns=application,name,description,version,branch,remotes",
                    first,
                ]),
            );
            if plain {
                println!("{}", r.out);
                if !r.err.is_empty() {
                    eprintln!("{}", r.err);
                }
                return ExitCode::from(r.rc as u8);
            }
            let mut rows = Vec::new();
            for line in r.out.split('\n') {
                let p: Vec<&str> = line.split('\t').collect();
                if p.len() < 6 || p[0] == "Application" || p[0] == "application" {
                    continue;
                }
                rows.push(Json::Obj(vec![
                    ("Application", s(p[0])),
                    ("Name", s(p[1])),
                    ("Description", s(p[2])),
                    ("Version", s(p[3])),
                    ("Branches", s(p[4])),
                    ("Remotes", s(p[5])),
                ]));
                if rows.len() >= limit {
                    break;
                }
            }
            println!(
                "{}",
                Json::Obj(vec![
                    ("ok", Json::Bool(r.rc == 0)),
                    ("verb", s("search")),
                    ("query", s(first)),
                    ("count", Json::Int(rows.len() as i64)),
                    ("results", Json::Arr(rows)),
                ])
                .line()
            );
        }
        "list" | "ls" => {
            let mut a = v(&["list"]);
            if first == "--system" || first == "--user" {
                a.push(first.to_string());
            }
            a.push("--columns=application,version,branch,origin,installation".into());
            emit_envelope("list", "", &run_flatpak(&ctx, &a));
        }
        "show" | "info" => {
            if first.is_empty() {
                emit_json_error("show", "id required");
                return ExitCode::from(2);
            }
            emit_envelope("show", first, &run_flatpak(&ctx, &v(&["info", first])));
        }
        "install" => {
            if first.is_empty() {
                emit_json_error("install", "id required");
                return ExitCode::from(2);
            }
            let id = match resolve_install_id(first) {
                Ok(i) => i,
                Err(line) => {
                    println!("{}", line);
                    return ExitCode::from(1);
                }
            };
            let scope = resolve_scope(&ctx, rest.get(1));
            if scope == "--system" && !is_root() {
                sudo_reexec(&v(&["install", &id, scope]));
            }
            let remote = install_remote(&ctx, &id);
            let a = v(&[
                "install",
                scope,
                "--noninteractive",
                "--assumeyes",
                &remote,
                &id,
            ]);
            emit_envelope("install", &id, &run_flatpak(&ctx, &a));
        }
        "upgrade" | "update" => {
            if first.is_empty() || first == "--all" || first.eq_ignore_ascii_case("all") {
                if !is_root() {
                    sudo_reexec(&v(&["upgrade", "--all"]));
                }
                let r = run_flatpak(&ctx, &v(&["update", "--noninteractive", "--assumeyes"]));
                emit_envelope("upgrade", "ALL", &r);
            } else {
                let scope = resolve_scope(&ctx, rest.get(1));
                if scope == "--system" && !is_root() {
                    sudo_reexec(&v(&["upgrade", first, scope]));
                }
                let r = run_flatpak(
                    &ctx,
                    &v(&["update", scope, "--noninteractive", "--assumeyes", first]),
                );
                emit_envelope("upgrade", first, &r);
            }
        }
        "uninstall" | "remove" | "rm" => {
            if first.is_empty() {
                emit_json_error("uninstall", "id required");
                return ExitCode::from(2);
            }
            let scope = resolve_scope(&ctx, rest.get(1));
            if scope == "--system" && !is_root() {
                sudo_reexec(&v(&["uninstall", first, scope]));
            }
            let r = run_flatpak(
                &ctx,
                &v(&["uninstall", scope, "--noninteractive", "--assumeyes", first]),
            );
            emit_envelope("uninstall", first, &r);
        }
        "remotes" | "remote" => {
            emit_envelope(
                "remotes",
                "",
                &run_flatpak(&ctx, &v(&["remotes", "--columns=name,url,filter"])),
            );
        }
        "run" | "launch" => {
            if first.is_empty() {
                emit_json_error("run", "id required");
                return ExitCode::from(2);
            }
            let mut a = v(&["run"]);
            a.extend(rest.iter().cloned());
            emit_envelope("run", first, &run_flatpak(&ctx, &a));
        }
        other => {
            emit_json_error(other, "unknown subcommand");
            return ExitCode::from(64);
        }
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_envelope_reads_like_python_wrote_it() {
        let rows = [
            (Json::Null, "null"),
            (
                Json::Arr(vec![Json::Bool(true), Json::Int(-1)]),
                "[true, -1]",
            ),
            (
                Json::Obj(vec![("ok", Json::Bool(false)), ("id", s("a"))]),
                r#"{"ok": false, "id": "a"}"#,
            ),
            (
                s("\"\\\n\r\t\u{8}\u{c}\u{1}\u{7f}"),
                "\"\\\"\\\\\\n\\r\\t\\b\\f\\u0001\u{7f}\"",
            ),
            (s("\u{e9}\u{1f680}"), r#""\u00e9\ud83d\ude80""#),
        ];
        for (value, want) in rows {
            assert_eq!(value.line(), want);
        }
    }

    #[test]
    fn output_words_and_scope_are_read_as_documented() {
        assert_eq!(truncate(b"ab\n\n".to_vec(), 9), "ab");
        assert_eq!(
            truncate(b"abcdef".to_vec(), 4),
            "abcd\n... [truncated 2 bytes; cap 4]"
        );
        assert_eq!(
            word_chars("org.videolan.vlc org"),
            ["videolan", "org", "vlc"]
        );
        for (default, asked, want) in [
            ("system", None, "--system"),
            ("user", None, "--user"),
            ("user", Some("system"), "--system"),
            ("system", Some("--user"), "--user"),
            ("system", Some("else"), "--system"),
        ] {
            let ctx = Ctx {
                max_bytes: 1,
                default_scope: default.into(),
                ssot: None,
            };
            assert_eq!(
                resolve_scope(&ctx, asked.map(String::from).as_ref()),
                want,
                "{default} {asked:?}"
            );
        }
    }
}
