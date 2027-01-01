// AI-hint: Fast native static CLI for querying the layered mios.toml SSOT.
// AI-related: usr/libexec/mios/mios-toml-get, usr/lib/mios/mios_toml.py
// AI-functions: main, get_section, format_scalar, merged_for_caller, strict_mode, run

use std::env;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use toml::Value;

const USAGE: &str = "usage: mios-toml-get [--vendor] <section[.sub]> <key> [default]   # scalar\n       mios-toml-get [--vendor] --section <a.b>                    # sub-table as JSON\n       mios-toml-get [--vendor] --dump <a.b> <key> [<key> ...]     # k=v lines\n\
       mios-toml-get [--vendor | --from FILE] --value PATH [DEFAULT]              # one value\n\
       mios-toml-get [--vendor | --from FILE] --lines PATH                        # list items or table names, one per line\n\
       mios-toml-get [--vendor | --from FILE] --rows PATH KEY... [--where KEY=V]  # list or table of tables, tab-separated\n\
       mios-toml-get [--vendor | --from FILE] --count PATH                        # how many items or names\n\
       mios-toml-get [--vendor] hermes-config --src IN --dst OUT [--endpoint URL] [--model NAME]\n\
       mios-toml-get --quote | --percent                                          # stdin as a JSON string | as part of a URL\n\
       mios-toml-get --object KEY=TEXT KEY:=JSON...                               # a JSON object, for a request\n\
FILE is TOML, or JSON when it is - (stdin) or ends in .json. A PATH like a.b.0.c may name a list item.\n\
The modes that take a PATH fail when a PATH or KEY is missing; a trailing ? makes it empty instead. KEY @ is the row's own name.\n";

fn get_section<'a>(data: &'a Value, path: &str) -> Option<&'a toml::Table> {
    let mut current = data;
    for part in path.split('.') {
        match current {
            Value::Table(t) => {
                current = t.get(part)?;
            }
            _ => return None,
        }
    }
    current.as_table()
}

fn format_scalar(v: Option<&Value>) -> String {
    match v {
        None => String::new(),
        Some(Value::Boolean(b)) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Some(Value::String(s)) => s.clone(),
        Some(Value::Integer(i)) => i.to_string(),
        Some(Value::Float(f)) => f.to_string(),
        Some(Value::Datetime(dt)) => dt.to_string(),
        Some(Value::Array(_) | Value::Table(_)) => {
            serde_json::to_string(v.unwrap()).unwrap_or_default()
        }
    }
}

fn load_vendor_data(root: Option<&Path>) -> Result<Value, String> {
    let (vendor_path, _, _, _, _, _) = mios_resolver::layers::resolve_tier_dirs(root);
    if vendor_path.is_file() {
        let text = fs::read_to_string(&vendor_path)
            .map_err(|e| format!("cannot read {}: {}", vendor_path.display(), e))?;
        text.parse::<Value>()
            .map_err(|e| format!("cannot parse {}: {}", vendor_path.display(), e))
    } else {
        Ok(Value::Table(toml::Table::new()))
    }
}

/// Every tier this caller may read. An account that is refused a host-tier fragment (secrets, root:mios-ai 0640) still
/// gets every other value, and stderr names what it skipped: the strict merge alone failed on that one file and left
/// the caller with nothing, so a person's terminal read every key as "" and never started.
fn merged_for_caller(root: Option<&Path>) -> Value {
    match mios_resolver::resolve_merged(root, false) {
        Ok(merged) => merged,
        Err(strict) => match mios_resolver::resolve_merged_readable(root, false) {
            Ok((merged, refused)) => {
                for path in refused {
                    eprintln!(
                        "mios-toml-get: skipped {} (not readable by this account)",
                        path.display()
                    );
                }
                merged
            }
            Err(_) => {
                eprintln!("mios-toml-get: {strict}");
                Value::Table(toml::Table::new())
            }
        },
    }
}

/// One file on its own, without the layers. Unlike the older modes, a file that cannot be read is an error.
fn load_file(name: &str) -> Result<Value, String> {
    let text = if name == "-" {
        std::io::read_to_string(std::io::stdin())
    } else {
        fs::read_to_string(name)
    }
    .map_err(|e| format!("cannot read {name}: {e}"))?;
    let text = text.trim_start_matches('\u{feff}');
    if name == "-" || name.ends_with(".json") {
        let json: serde_json::Value =
            serde_json::from_str(text).map_err(|e| format!("cannot parse {name}: {e}"))?;
        Ok(from_json(json))
    } else {
        text.parse()
            .map_err(|e| format!("cannot parse {name}: {e}"))
    }
}

/// JSON null has no TOML value: it reads as empty text.
fn from_json(json: serde_json::Value) -> Value {
    match json {
        serde_json::Value::Null => Value::String(String::new()),
        serde_json::Value::Bool(b) => Value::Boolean(b),
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) => Value::Integer(i),
            None => Value::Float(n.as_f64().unwrap_or(f64::NAN)),
        },
        serde_json::Value::String(s) => Value::String(s),
        serde_json::Value::Array(items) => Value::Array(items.into_iter().map(from_json).collect()),
        serde_json::Value::Object(map) => Value::Table(
            map.into_iter()
                .map(|(key, value)| (key, from_json(value)))
                .collect(),
        ),
    }
}

/// `a.b.0.c` in `data`; "." is `data` itself. Ok(None) is a missing path marked optional with a trailing `?`.
fn walk<'a>(data: &'a Value, path: &str) -> Result<Option<&'a Value>, String> {
    let bare = path.strip_suffix('?').unwrap_or(path);
    if bare == "." {
        return Ok(Some(data));
    }
    let found = bare.split('.').try_fold(data, |node, part| match node {
        Value::Array(items) => items.get(part.parse::<usize>().ok()?),
        _ => node.get(part),
    });
    if found.is_none() && bare == path {
        return Err(format!("{path} is not set"));
    }
    Ok(found)
}

/// `--value`, `--lines` and `--rows`; the text to print, with its line ends.
fn strict_mode(data: &Value, mode: &str, args: &[String]) -> Result<String, String> {
    let path = args.first().ok_or(format!("{mode} needs a path"))?;
    if mode == "--value" {
        let optional = format!("{}?", path.trim_end_matches('?'));
        let found = walk(data, if args.len() > 1 { &optional } else { path })?;
        let missing = args.get(1).cloned().unwrap_or_default();
        return Ok(found.map_or(missing, |v| format_scalar(Some(v))) + "\n");
    }
    let Some(node) = walk(data, path)? else {
        return Ok(if mode == "--count" { "0\n" } else { "" }.to_string());
    };
    let mut out = String::new();
    if mode == "--lines" {
        match node {
            Value::Array(items) => items
                .iter()
                .for_each(|v| out += &(format_scalar(Some(v)) + "\n")),
            Value::Table(table) => table.keys().for_each(|key| out += &format!("{key}\n")),
            _ => return Err(format!("{path} is neither a list nor a table")),
        }
        return Ok(out);
    }
    if mode == "--count" {
        let count = match node {
            Value::Array(items) => items.len(),
            Value::Table(table) => table.len(),
            _ => return Err(format!("{path} is neither a list nor a table")),
        };
        return Ok(format!("{count}\n"));
    }
    let rows: Vec<(String, &Value)> = match node {
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), v))
            .collect(),
        Value::Table(table) => table
            .iter()
            .filter(|(_, v)| v.is_table())
            .map(|(k, v)| (k.clone(), v))
            .collect(),
        _ => return Err(format!("{path} is neither a list nor a table")),
    };
    let mut keys = Vec::new();
    let mut wanted = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        if arg == "--where" {
            let pair = rest.next().and_then(|pair| pair.split_once('='));
            wanted.push(pair.ok_or("--where needs KEY=VALUE")?);
        } else {
            keys.push(arg.as_str());
        }
    }
    if keys.is_empty() {
        return Err("--rows needs at least one key".into());
    }
    for (name, row) in rows {
        let fits = |(key, value): &(&str, &str)| matches!(walk(row, &format!("{key}?")), Ok(Some(v)) if format_scalar(Some(v)) == *value);
        if !wanted.iter().all(fits) {
            continue;
        }
        let mut cells = Vec::new();
        for key in &keys {
            cells.push(match *key {
                "@" => name.clone(),
                key => format_scalar(walk(row, key).map_err(|e| format!("{path}.{name}.{e}"))?),
            });
        }
        out += &(cells.join("\t") + "\n");
    }
    Ok(out)
}

/// Text as Python's json.dumps writes it: everything outside ASCII escaped.
fn ascii_json(json: &serde_json::Value) -> String {
    let mut out = String::new();
    for c in json.to_string().chars() {
        // Outside a string JSON is ASCII, and inside one an escape stands for the same character.
        if c.is_ascii() && c != '\u{7f}' {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out += &format!("\\u{unit:04x}");
            }
        }
    }
    out
}

/// `--quote`, `--percent` and `--object`: text a script puts into JSON or a URL.
fn written(mode: &str, stdin: &str, args: &[String]) -> Result<String, String> {
    if mode == "--quote" {
        return Ok(ascii_json(&stdin.into()) + "\n");
    }
    if mode == "--percent" {
        let kept = |byte: &u8| byte.is_ascii_alphanumeric() || b"_.-~/".contains(byte);
        let byte = |byte: u8| {
            if kept(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        };
        return Ok(stdin.bytes().map(byte).collect());
    }
    let mut pairs = Vec::new();
    for pair in args {
        let (key, value) = pair.split_once('=').ok_or(format!("{pair} has no ="))?;
        pairs.push(match key.strip_suffix(':') {
            Some(key) => {
                let value: serde_json::Value =
                    serde_json::from_str(value).map_err(|e| format!("{key}: {e}"))?;
                format!("{}: {}", ascii_json(&key.into()), ascii_json(&value))
            }
            None => format!("{}: {}", ascii_json(&key.into()), ascii_json(&value.into())),
        });
    }
    Ok(format!("{{{}}}\n", pairs.join(", ")))
}

/// What the program prints, and its exit status when it fails.
pub fn run(args: &[String]) -> Result<String, (String, u8)> {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        return Err((USAGE.to_string(), 2));
    }

    let failed = |e: String| (format!("mios-toml-get: {e}\n"), 1);
    if matches!(args[0].as_str(), "--quote" | "--percent" | "--object") {
        let stdin = if args[0] == "--object" {
            Ok(String::new())
        } else {
            std::io::read_to_string(std::io::stdin())
        };
        let stdin = stdin.map_err(|e| failed(e.to_string()))?;
        return written(&args[0], &stdin, &args[1..]).map_err(failed);
    }

    let mut use_vendor = false;
    let mut rest = args;
    let mut from = None;

    if rest[0] == "--vendor" {
        use_vendor = true;
        rest = &rest[1..];
    } else if rest[0] == "--from" {
        from = rest.get(1);
        rest = rest.get(2..).unwrap_or_default();
    }

    if rest.is_empty() {
        return Err((
            format!("mios-toml-get: missing arguments after {}\n", args[0]),
            2,
        ));
    }

    let root_env = env::var("MIOS_TOML_ROOT").ok();
    let root_path = root_env.as_ref().map(Path::new);

    let strict = matches!(
        rest[0].as_str(),
        "--value" | "--lines" | "--rows" | "--count"
    );

    let data = if let Some(name) = from {
        load_file(name).map_err(failed)?
    } else if use_vendor {
        match load_vendor_data(root_path) {
            Err(e) if strict => return Err(failed(e)),
            read => read.unwrap_or_else(|_| Value::Table(toml::Table::new())),
        }
    } else {
        merged_for_caller(root_path)
    };

    if strict {
        return strict_mode(&data, &rest[0], &rest[1..]).map_err(failed);
    }

    if rest[0] == "--section" {
        if rest.len() < 2 {
            return Err(("mios-toml-get --section needs a section\n".to_string(), 2));
        }
        let sect = get_section(&data, &rest[1]);
        let json_str = match sect {
            Some(table) => serde_json::to_string(table).unwrap_or_else(|_| "{}".to_string()),
            None => "{}".to_string(),
        };
        return Ok(json_str + "\n");
    }

    if rest[0] == "hermes-config" {
        return run_hermes_config(&data, &rest[1..]);
    }

    if rest[0] == "--dump" {
        if rest.len() < 3 {
            return Err((
                "mios-toml-get --dump needs a section + at least one key\n".to_string(),
                2,
            ));
        }
        let sect = get_section(&data, &rest[1]);
        let mut lines = Vec::new();
        for key in &rest[2..] {
            let val = sect.and_then(|t| t.get(key));
            lines.push(format!("{}={}", key, format_scalar(val)));
        }
        return Ok(lines.join("\n") + "\n");
    }

    if rest.len() < 2 {
        return Err(("mios-toml-get needs <section> <key>\n".to_string(), 2));
    }

    let section_name = &rest[0];
    let key_name = &rest[1];
    let default_val = if rest.len() > 2 { rest[2].as_str() } else { "" };

    let sect = get_section(&data, section_name);
    let val = sect.and_then(|t| t.get(key_name));

    match val {
        Some(v) => Ok(format_scalar(Some(v)) + "\n"),
        None => Ok(format!("{default_val}\n")),
    }
}

/// LINES without the settings NAMES that stand DEPTH deep below the block's first line, and without what is below them.
fn without_settings<'a>(lines: &[&'a str], depth: usize, names: &[&str]) -> Vec<&'a str> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let (mut levels, mut dropped, mut kept) = (Vec::new(), None, Vec::new());
    for &line in lines {
        let at = indent(line);
        let item = line.trim_start().starts_with("- ");
        if dropped.is_some_and(|top| at > top || at == top && item) || line.trim().is_empty() {
            continue;
        }
        levels.retain(|level| *level < at);
        let name = line.trim_start().split(':').next().unwrap_or("");
        let drop = levels.len() == depth && names.contains(&name);
        dropped = drop.then_some(at);
        levels.push(at);
        if !drop {
            kept.push(line);
        }
    }
    kept
}

/// The Hermes settings of one person, as a thin client of the orchestrator at ENDPOINT: tools and the fallback model
/// belong to the server, and the shipped MCP servers stay on. Every other line stays as it is written.
fn render_hermes_thin_client(source: &str, endpoint: &str, model: &str) -> String {
    let endpoint = endpoint.trim_end_matches('/');
    let chosen = format!(
        "model:\n  provider: custom:mios-orchestrator\n  default: {model}\n  base_url: {endpoint}\n  api_key: \"\""
    );
    let lines: Vec<&str> = source.lines().collect();
    let (mut out, mut seen) = (Vec::new(), Vec::new());
    // A list may stand at the margin below its name, so an item does not begin a new setting.
    for block in lines.chunk_by(|_, next| next.is_empty() || next.starts_with([' ', '#', '-'])) {
        let name = block[0].split(':').next().unwrap_or("");
        seen.push(name);
        match name {
            "model" => {
                let set = [
                    "provider",
                    "default",
                    "base_url",
                    "api_key",
                    "fallback_model",
                ];
                out.push(chosen.clone());
                out.extend(own(without_settings(&block[1..], 0, &set)));
            }
            "custom_providers" => {
                out.push("custom_providers:".into());
                out.extend(own(block[1..].to_vec()));
                let names = || {
                    block[1..]
                        .iter()
                        .map(|line| line.trim_start_matches([' ', '-']))
                };
                if !names().any(|line| line.replace(['"', '\''], "") == "name: mios-orchestrator") {
                    let item = block[1..]
                        .iter()
                        .find(|line| line.trim_start().starts_with('-'));
                    out.push(provider(
                        item.map_or("  ", |line| &line[..line.find('-').unwrap()]),
                        endpoint,
                    ));
                }
            }
            "toolsets" => out.push("toolsets: []".into()),
            "mcp_servers" => out.extend(own(without_settings(block, 2, &["enabled"]))),
            _ => out.extend(own(block.to_vec())),
        }
    }
    for (name, text) in [
        ("model", chosen),
        (
            "custom_providers",
            format!("custom_providers:\n{}", provider("  ", endpoint)),
        ),
        ("toolsets", "toolsets: []".into()),
    ] {
        if !seen.contains(&name) {
            out.push(text);
        }
    }
    out.join("\n") + "\n"
}

fn own(lines: Vec<&str>) -> impl Iterator<Item = String> + '_ {
    lines.into_iter().map(str::to_string)
}

fn provider(indent: &str, endpoint: &str) -> String {
    format!("{indent}- name: mios-orchestrator\n{indent}  base_url: {endpoint}\n{indent}  api_key: \"\"")
}

fn run_hermes_config(data: &Value, args: &[String]) -> Result<String, (String, u8)> {
    let mut src: Option<String> = None;
    let mut dst: Option<String> = None;
    let mut endpoint: Option<String> = None;
    let mut model: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--src" if i + 1 < args.len() => {
                src = Some(args[i + 1].clone());
                i += 2;
            }
            "--dst" if i + 1 < args.len() => {
                dst = Some(args[i + 1].clone());
                i += 2;
            }
            "--endpoint" if i + 1 < args.len() => {
                endpoint = Some(args[i + 1].clone());
                i += 2;
            }
            "--model" if i + 1 < args.len() => {
                model = Some(args[i + 1].clone());
                i += 2;
            }
            other => {
                return Err((
                    format!("mios-toml-get hermes-config: unknown argument {other}\n"),
                    2,
                ));
            }
        }
    }
    let src_path = src.ok_or_else(|| {
        (
            "mios-toml-get hermes-config: --src <path> is required\n".to_string(),
            2,
        )
    })?;
    let dst_path = dst.ok_or_else(|| {
        (
            "mios-toml-get hermes-config: --dst <path> is required\n".to_string(),
            2,
        )
    })?;
    let ai_sect = get_section(data, "ai");
    let ep = endpoint
        .or_else(|| {
            ai_sect
                .and_then(|t| t.get("endpoint"))
                .map(|v| format_scalar(Some(v)))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "http://127.0.0.1:8780/v1".to_string());
    let mdl = model
        .or_else(|| {
            ai_sect
                .and_then(|t| t.get("model"))
                .map(|v| format_scalar(Some(v)))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "mios-auto".to_string());
    let src_text = fs::read_to_string(&src_path).map_err(|e| {
        (
            format!("mios-toml-get hermes-config: cannot read {src_path}: {e}\n"),
            1,
        )
    })?;
    let rendered = render_hermes_thin_client(&src_text, &ep, &mdl);
    let tmp = format!("{dst_path}.tmp.{}", std::process::id());
    fs::write(&tmp, rendered.as_bytes()).map_err(|e| {
        (
            format!("mios-toml-get hermes-config: cannot write {tmp}: {e}\n"),
            1,
        )
    })?;
    fs::rename(&tmp, &dst_path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        (
            format!("mios-toml-get hermes-config: cannot rename to {dst_path}: {e}\n"),
            1,
        )
    })?;
    Ok("ok\n".to_string())
}

pub fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(output) => {
            print!("{output}");
            ExitCode::from(0)
        }
        Err((err_msg, code)) => {
            eprint!("{}", err_msg);
            ExitCode::from(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_scalar() {
        assert_eq!(format_scalar(None), "");
        assert_eq!(format_scalar(Some(&Value::Boolean(true))), "true");
        assert_eq!(format_scalar(Some(&Value::Boolean(false))), "false");
        assert_eq!(format_scalar(Some(&Value::Integer(42))), "42");
        assert_eq!(
            format_scalar(Some(&Value::String("hello".to_string()))),
            "hello"
        );
    }

    #[test]
    fn test_get_section_and_values() {
        let toml_str = r#"
            [meta]
            mios_version = "0.3.0"
            debug = false

            [ports]
            llm_light = 8500
            services = ["a", "b"]

            [nested.sub]
            target = "seat"
        "#;
        let data: Value = toml_str.parse().unwrap();

        let sec = get_section(&data, "meta").unwrap();
        assert_eq!(sec.get("mios_version").unwrap().as_str().unwrap(), "0.3.0");

        let nested_sec = get_section(&data, "nested.sub").unwrap();
        assert_eq!(nested_sec.get("target").unwrap().as_str().unwrap(), "seat");

        assert!(get_section(&data, "absent").is_none());
    }

    #[test]
    fn test_run_help() {
        let (msg, code) = run(&["--help".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.starts_with("usage: mios-toml-get"));
    }

    #[test]
    fn test_run_missing_args() {
        let (msg, code) = run(&["meta".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("needs <section> <key>"));
    }

    #[test]
    fn test_run_dump_missing_args() {
        let (msg, code) = run(&["--dump".to_string(), "meta".to_string()]).unwrap_err();
        assert_eq!(code, 2);
        assert!(msg.contains("--dump needs a section + at least one key"));
    }

    #[test]
    fn strict_modes_print_what_scripts_read_and_fail_on_a_gap() {
        let data: Value = r#"
            [a]
            on = true
            names = ["x", "y"]
            [a.sub]
            z = 1
            [[repo]]
            name = "one"
            url = "u1"
            [[repo]]
            name = "two"
            off = true
            [people.ann]
            uid = 7
            [people.bob]
            uid = 8
        "#
        .parse()
        .unwrap();
        for (call, want) in [
            ("--value a.on", Ok("true\n")),
            ("--value a.names.1", Ok("y\n")),
            ("--value a.none fallback", Ok("fallback\n")),
            ("--value a.none?", Ok("\n")),
            ("--value a.none", Err("a.none is not set")),
            ("--lines a.names", Ok("x\ny\n")),
            ("--lines people", Ok("ann\nbob\n")),
            ("--lines none?", Ok("")),
            ("--lines none", Err("none is not set")),
            ("--lines a.on", Err("a.on is neither a list nor a table")),
            ("--rows repo name url?", Ok("one\tu1\ntwo\t\n")),
            ("--rows repo name url", Err("repo.1.url is not set")),
            ("--rows repo name --where off=true", Ok("two\n")),
            ("--rows people @ uid", Ok("ann\t7\nbob\t8\n")),
            ("--rows a @", Ok("sub\n")),
            ("--count repo", Ok("2\n")),
            ("--count people", Ok("2\n")),
            ("--count none?", Ok("0\n")),
            ("--count none", Err("none is not set")),
            ("--count a.on", Err("a.on is neither a list nor a table")),
            ("--rows repo", Err("--rows needs at least one key")),
            (
                "--rows repo name --where off",
                Err("--where needs KEY=VALUE"),
            ),
        ] {
            let words: Vec<String> = call.split(' ').map(str::to_string).collect();
            let got = strict_mode(&data, &words[0], &words[1..]);
            assert_eq!(
                got,
                want.map(str::to_string).map_err(str::to_string),
                "{call}"
            );
        }
    }

    #[test]
    fn text_is_written_as_python_does() {
        for (mode, stdin, args, want) in [
            (
                "--quote",
                "a \"b\"\n\t\u{8}\u{1}é😀",
                &[][..],
                Ok("\"a \\\"b\\\"\\n\\t\\b\\u0001\\u00e9\\ud83d\\ude00\"\n"),
            ),
            ("--percent", "a b/é?~\n", &[], Ok("a%20b/%C3%A9%3F~%0A")),
            (
                "--object",
                "",
                &["app=x=1", "é=", "n:=[2, true]"],
                Ok("{\"app\": \"x=1\", \"\\u00e9\": \"\", \"n\": [2,true]}\n"),
            ),
            ("--object", "", &[], Ok("{}\n")),
            ("--object", "", &["app"], Err("app has no =")),
            (
                "--object",
                "",
                &["n:=x"],
                Err("n: expected value at line 1 column 1"),
            ),
        ] {
            let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
            let got = written(mode, stdin, &args);
            assert_eq!(
                got,
                want.map(str::to_string).map_err(str::to_string),
                "{mode} {args:?}"
            );
        }
    }

    #[test]
    fn a_persons_hermes_is_a_thin_client_of_the_orchestrator() {
        let model = "model:\n  provider: custom:mios-orchestrator\n  default: m\n  base_url: http://e/v1\n  api_key: \"\"\n";
        let row = "- name: mios-orchestrator\n  base_url: http://e/v1\n  api_key: \"\"\n";
        let indented =
            "  - name: mios-orchestrator\n    base_url: http://e/v1\n    api_key: \"\"\n";
        let rest = "agent:\n  enabled: 'off'\n";
        for (source, want) in [
            // As the gateway's own settings are written: the items of a list start at the margin.
            (
                format!(
                    "model:\n  provider: local\n  fallback_model:\n    provider: x\n  context_length: 5\n\
                     custom_providers:\n- name: other\n  base_url: u\ntoolsets:\n- hermes-cli\nmcp_servers:\n  mios:\n    \
                     enabled: false\n    env:\n      enabled: 'off'\n{rest}"
                ),
                format!(
                    "{model}  context_length: 5\ncustom_providers:\n- name: other\n  base_url: u\n{row}toolsets: []\n\
                     mcp_servers:\n  mios:\n    env:\n      enabled: 'off'\n{rest}"
                ),
            ),
            (
                format!("custom_providers:\n  - base_url: u\n    name: other\n{rest}"),
                format!("custom_providers:\n  - base_url: u\n    name: other\n{indented}{rest}{model}toolsets: []\n"),
            ),
            (
                "custom_providers:\n- name: \"mios-orchestrator\"\n  base_url: kept\ntoolsets: []\nmodel: old\n".into(),
                format!("custom_providers:\n- name: \"mios-orchestrator\"\n  base_url: kept\ntoolsets: []\n{model}"),
            ),
            (String::new(), format!("{model}custom_providers:\n{indented}toolsets: []\n")),
        ] {
            assert_eq!(render_hermes_thin_client(&source, "http://e/v1/", "m"), want, "{source}");
        }
    }
}
