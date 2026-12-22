// AI-hint: Writes and converts office documents offline with Pandoc and LibreOffice, behind [computer_use].docgen_enable, answering in JSON.
// AI-related: usr/share/mios/mios.toml, usr/share/mios/openwebui/tools/mios_computer_use.py
use crate::support::{quiet_pipe, Json};
use std::{
    io::Read,
    os::unix::{fs::PermissionsExt, process::ExitStatusExt},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, OnceLock},
    time::Duration,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("mios-docgen", main)];

const PROG: &str = "mios-docgen";
const DOC: &str = r#"mios-docgen -- offline document generation (Pandoc + LibreOffice).

USAGE
    mios-docgen convert <in-path> <out-path> [--to FMT]
    mios-docgen build  <out-path> [--from FMT] [--content TEXT | --content-file PATH | --stdin]
    mios-docgen formats
    mios-docgen help

EXAMPLES
    mios-docgen build /tmp/q3.docx --from markdown --content-file /tmp/q3.md
    mios-docgen build /tmp/deck.pptx --from markdown --stdin < deck.md
    mios-docgen build /tmp/sales.xlsx --from csv --content-file /tmp/sales.csv
    mios-docgen convert /tmp/q3.docx /tmp/q3.pdf

CONFIG (layered mios.toml [computer_use], or MIOS_DOCGEN_* env)
    docgen_enable      master gate; when off every request answers "disabled"
    docgen_pandoc      pandoc binary or path
    docgen_soffice     LibreOffice binary or path
    docgen_pdf_engine  pandoc --pdf-engine (empty: PDF goes through LibreOffice)
    docgen_timeout_s   per-conversion timeout
    docgen_max_bytes   refuse inputs larger than this
"#;

const EXTENSIONS: [(&str, &str); 14] = [
    (".csv", "csv"),
    (".docx", "docx"),
    (".htm", "html"),
    (".html", "html"),
    (".markdown", "markdown"),
    (".md", "markdown"),
    (".odp", "odp"),
    (".ods", "ods"),
    (".odt", "odt"),
    (".pdf", "pdf"),
    (".pptx", "pptx"),
    (".rtf", "rtf"),
    (".txt", "plain"),
    (".xlsx", "xlsx"),
];
const PANDOC_TARGETS: [&str; 8] = [
    "docx", "html", "markdown", "odt", "pdf", "plain", "pptx", "rtf",
];
const SOFFICE_TARGETS: [&str; 10] = [
    "csv", "docx", "html", "odp", "ods", "odt", "pdf", "pptx", "rtf", "xlsx",
];

/// `MIOS_DOCGEN_<KEY>`, else the highest layer's non-empty [computer_use].docgen_<key>.
/// Layers are read one by one so that a broken or unreadable one is skipped, not fatal.
fn cfg(key: &str) -> Option<Value> {
    static LAYERS: OnceLock<Vec<toml::Table>> = OnceLock::new();
    let env = std::env::var(format!("MIOS_DOCGEN_{}", key.to_uppercase()));
    if let Some(text) = env.ok().filter(|text| !text.is_empty()) {
        return Some(Value::String(text));
    }
    let layers = LAYERS.get_or_init(|| {
        let mut paths = mios_resolver::layers::resolve_layer_paths(None);
        paths.extend(std::env::var_os("MIOS_TOML").map(PathBuf::from));
        let read = |path: &PathBuf| std::fs::read_to_string(path).ok()?.parse().ok();
        paths.iter().rev().filter_map(read).collect()
    });
    layers
        .iter()
        .filter_map(|layer| layer.get("computer_use")?.get(format!("docgen_{key}")))
        .find(|value| value.as_str() != Some(""))
        .cloned()
}

fn cfg_text(key: &str, default: &str) -> String {
    match cfg(key) {
        Some(Value::String(text)) => text,
        Some(other) => other.to_string(),
        None => default.into(),
    }
}

fn cfg_int(key: &str, default: i64) -> i64 {
    integer(cfg(key), default)
}

fn integer(value: Option<Value>, default: i64) -> i64 {
    match value {
        Some(Value::Integer(n)) => n,
        Some(Value::Float(n)) => n as i64,
        Some(Value::Boolean(on)) => on.into(),
        Some(Value::String(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    }
}

fn enabled() -> bool {
    truthy(&cfg_text("enable", "false"))
}

fn truthy(text: &str) -> bool {
    let text = text.trim().to_lowercase();
    ["1", "true", "yes", "on"].contains(&text.as_str())
}

fn max_bytes() -> i64 {
    cfg_int("max_bytes", 20_000_000)
}

type Fields = Vec<(&'static str, Json)>;

/// One answer: the fields of a success, or an error text and its fields. Both exit 0,
/// so a caller that parses the JSON never has to handle a crash.
type Answer = Result<Fields, (String, Fields)>;

fn text(value: impl ToString) -> Json {
    Json::Str(value.to_string())
}

fn refuse<T>(why: impl ToString) -> Result<T, (String, Fields)> {
    Err((why.to_string(), vec![]))
}

fn render(answer: Answer) -> String {
    let (ok, error, fields) = match answer {
        Ok(fields) => (true, None, fields),
        Err((why, fields)) => (false, Some(("error", text(why))), fields),
    };
    let head = [("ok", Json::Bool(ok)), ("prog", text(PROG))];
    let rows = head.into_iter().chain(error).chain(fields);
    Json::Dict(rows.map(|(key, value)| (key.into(), value)).collect()).dumps(false, true)
}

fn format_of(path: &str) -> &'static str {
    let suffix = Path::new(path).extension().unwrap_or_default();
    let suffix = format!(".{}", suffix.to_string_lossy().to_lowercase());
    let known = EXTENSIONS.iter().find(|row| row.0 == suffix);
    known.map_or("", |row| row.1)
}

/// The path without `.` parts and doubled slashes, as it is reported and handed to the backends.
fn tidy(path: &str) -> PathBuf {
    let parts = Path::new(path).components();
    let path: PathBuf = parts.filter(|part| *part != Component::CurDir).collect();
    if path.as_os_str().is_empty() {
        return ".".into();
    }
    path
}

fn which(binary: &str) -> Option<PathBuf> {
    let runnable = |path: &PathBuf| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if binary.contains('/') {
        return Some(PathBuf::from(binary)).filter(runnable);
    }
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/bin:/usr/bin".into());
    if path.is_empty() {
        return None;
    }
    std::env::split_paths(&path)
        .map(|dir| dir.join(binary))
        .find(runnable)
}

/// Make a temporary file or directory in the first place that takes one, as Python's tempfile
/// does: an unusable TMPDIR falls back to /tmp instead of failing the request.
fn temporary<T>(make: impl Fn(&Path) -> std::io::Result<T>) -> std::io::Result<T> {
    let named = ["TMPDIR", "TEMP", "TMP"]
        .iter()
        .filter_map(std::env::var_os);
    let named = named.filter(|dir| !dir.is_empty()).map(PathBuf::from);
    let mut made = Err(std::io::ErrorKind::NotFound.into());
    for dir in named.chain(["/tmp", "/var/tmp"].map(PathBuf::from)) {
        made = std::path::absolute(dir).and_then(|dir| make(&dir));
        if made.is_ok() {
            break;
        }
    }
    made
}

/// Line ends as Python's text mode reads them.
fn newlines(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Run one backend. The timeout ends the wait even while a grandchild still holds stderr open.
fn run(name: &str, command: &mut Command) -> Result<(), String> {
    let limit = cfg_int("timeout_s", 120);
    let child = command.stdout(Stdio::null()).stderr(Stdio::piped()).spawn();
    let child = child.map_err(|e| format!("{name} exit 127: backend binary not found: {e}"))?;
    let pid = child.id() as i32;
    let (send, done) = mpsc::channel();
    std::thread::spawn(move || send.send(child.wait_with_output()));
    let Ok(done) = done.recv_timeout(Duration::from_secs(limit.max(0) as u64)) else {
        // SAFETY: kill takes no pointers, and the waiter reaps the child only as it finishes.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        return Err(format!(
            "{name} exit 124: conversion timed out after {limit}s"
        ));
    };
    let done = done.map_err(|e| e.to_string())?;
    if done.status.success() {
        return Ok(());
    }
    let signal = -done.status.signal().unwrap_or(0);
    let code = done.status.code().unwrap_or(signal);
    let detail = newlines(&done.stderr);
    let detail: String = detail.trim().chars().take(400).collect();
    Err(format!("{name} exit {code}: {detail}"))
}

fn make_parent(out: &Path) -> Result<(), String> {
    let parent = out.parent().filter(|dir| !dir.as_os_str().is_empty());
    parent.map_or(Ok(()), |dir| {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))
    })
}

/// The export filter LibreOffice needs for `target`.
fn soffice_filter(target: &str) -> &str {
    match target {
        "xlsx" => "xlsx:Calc MS Excel 2007 XML",
        "ods" => "ods:calc8",
        "docx" => "docx:MS Word 2007 XML",
        "pptx" => "pptx:Impress MS PowerPoint 2007 XML",
        "csv" => "csv:Text - txt - csv (StarCalc)",
        other => other,
    }
}

fn soffice(src: &Path, out: &Path, target: &str) -> Result<(), String> {
    let program = which(&cfg_text("soffice", "soffice"))
        .ok_or("LibreOffice (soffice) not installed -- add [packages.docgen]")?;
    let filter = soffice_filter(target);
    let failed = |e: std::io::Error| format!("{}: {e}", out.display());
    let work = temporary(|dir| {
        tempfile::Builder::new()
            .prefix("mios-docgen-")
            .tempdir_in(dir)
    })
    .map_err(failed)?;
    let made = work.path().join("out");
    std::fs::create_dir(&made).map_err(failed)?;
    // A shared profile is locked by the first instance and the others silently do nothing.
    let profile = work.path().join("profile");
    run(
        "soffice",
        Command::new(program)
            .args(["--headless", "--norestore", "--nolockcheck", "--nodefault"])
            .arg(format!(
                "-env:UserInstallation=file://{}",
                profile.display()
            ))
            .args(["--convert-to", filter, "--outdir"])
            .args([&made, src]),
    )?;
    let stem = src.file_stem().unwrap_or_default().to_string_lossy();
    let stem = format!("{stem}.");
    let produced = std::fs::read_dir(&made)
        .map_err(failed)?
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().starts_with(&stem))
        .ok_or("soffice produced no output file")?;
    make_parent(out)?;
    let mut to = out.to_path_buf();
    if out.is_dir() {
        to.push(produced.file_name());
        if to.exists() {
            return Err(format!("{} already exists", to.display()));
        }
    }
    let moved = std::fs::rename(produced.path(), &to);
    moved
        .or_else(|_| std::fs::copy(produced.path(), &to).map(drop))
        .map_err(failed)
}

fn pandoc(src: &Path, out: &Path, from: &str, target: &str) -> Result<(), String> {
    make_parent(out)?;
    let from = if from == "plain" { "markdown" } else { from };
    let engine = cfg_text("pdf_engine", "");
    let extra = match (target, engine.trim()) {
        ("pdf", "") => return Err("no pandoc --pdf-engine configured".into()),
        ("pdf", engine) => vec!["--pdf-engine", engine],
        ("pptx", _) => vec!["-t", "pptx"],
        _ => vec![],
    };
    let program = which(&cfg_text("pandoc", "pandoc"))
        .ok_or("Pandoc not installed -- add [packages.docgen]")?;
    run(
        "pandoc",
        Command::new(program)
            .args(["-f", from])
            .arg(src)
            .arg("-o")
            .arg(out)
            .args(extra),
    )
}

/// Convert `src` with the backend that fits. `what` names the job in a refusal.
fn produce(what: &str, src: &Path, out: &Path, from: &str, target: &str) -> Answer {
    let kinds = || vec![("source", text(from)), ("target", text(target))];
    let markup = ["markdown", "plain", "html"].contains(&from);
    let done = if markup && PANDOC_TARGETS.contains(&target) {
        pandoc(src, out, from, target).or_else(|why| match target {
            "pdf" => soffice(src, out, target),
            _ => Err(why),
        })
    } else if SOFFICE_TARGETS.contains(&target) {
        soffice(src, out, target)
    } else {
        let from = if from.is_empty() { "?" } else { from };
        return refuse(format!("unsupported {what} {from} -> {target}"));
    };
    done.map_err(|why| (why, kinds()))?;
    let size = out.metadata().ok().filter(|meta| meta.is_file());
    let mut fields = vec![("output", text(out.display()))];
    fields.extend(kinds());
    fields.push(("bytes", Json::Int(size.map_or(0, |m| m.len() as i64))));
    Ok(fields)
}

fn gate() -> Result<(), (String, Fields)> {
    if enabled() {
        return Ok(());
    }
    refuse("mios-docgen disabled (set [computer_use].docgen_enable = true or MIOS_DOCGEN_ENABLE=1)")
}

/// Refuse an input that is not a regular file or is over the size limit.
fn check_input(path: &str, what: &str) -> Result<(), (String, Fields)> {
    let max = max_bytes();
    match Path::new(path).metadata() {
        Ok(meta) if meta.is_file() && meta.len() as i64 <= max => Ok(()),
        Ok(meta) if meta.is_file() => refuse(format!("{what} exceeds max_bytes ({max})")),
        _ => refuse(format!("{what} not found: {path}")),
    }
}

fn convert(input: &str, output: &str, to: &str) -> Answer {
    gate()?;
    check_input(input, "input")?;
    let target = if to.is_empty() { format_of(output) } else { to };
    let target = target.trim().to_lowercase();
    if target.is_empty() {
        return refuse(format!(
            "cannot determine output format from '{output}'; pass --to"
        ));
    }
    let src = tidy(input);
    let from = format_of(input);
    let mut fields = produce("conversion", &src, &tidy(output), from, &target)?;
    fields.insert(0, ("input", text(src.display())));
    Ok(fields)
}

fn build(output: &str, options: &Options) -> Answer {
    gate()?;
    let max = max_bytes();
    let content = if let Some(content) = options.get("--content") {
        content.to_owned()
    } else if let Some(path) = options.get("--content-file").filter(|p| !p.is_empty()) {
        check_input(path, "content-file")?;
        newlines(&std::fs::read(path).or_else(|e| refuse(format!("{path}: {e}")))?)
    } else if options.get("--stdin").is_some() {
        let mut bytes = Vec::new();
        let some = (max.max(0) as u64).saturating_add(1);
        let read = std::io::stdin().take(some).read_to_end(&mut bytes);
        if read.or_else(|e| refuse(format!("stdin: {e}")))? as i64 > max {
            return refuse(format!("content exceeds max_bytes ({max})"));
        }
        // Unlike a file, Python's stdin keeps its line ends.
        String::from_utf8_lossy(&bytes).into_owned()
    } else {
        return refuse("build needs --content TEXT, --content-file PATH, or --stdin");
    };
    if content.len() as i64 > max {
        return refuse(format!("content exceeds max_bytes ({max})"));
    }
    let target = format_of(output);
    if target.is_empty() {
        return refuse(format!("cannot determine output format from '{output}'"));
    }
    let from = options.get("--from").filter(|from| !from.is_empty());
    let from = from.unwrap_or("markdown").trim().to_lowercase();
    let suffix = match from.as_str() {
        "csv" => ".csv",
        "html" => ".html",
        _ => ".md",
    };
    let src = temporary(|dir| {
        tempfile::Builder::new()
            .prefix("tmp")
            .suffix(suffix)
            .tempfile_in(dir)
    })
    .and_then(|file| std::fs::write(file.path(), content).map(|()| file))
    .or_else(|e| refuse(format!("temporary file: {e}")))?;
    produce("build", src.path(), &tidy(output), &from, target)
}

fn formats() -> Answer {
    let list = |names: &[&str]| Json::List(names.iter().map(text).collect());
    let found = |name| Json::Bool(which(&cfg_text(name, name)).is_some());
    Ok(vec![
        ("enabled", Json::Bool(enabled())),
        ("pandoc", found("pandoc")),
        ("soffice", found("soffice")),
        ("pandoc_targets", list(&PANDOC_TARGETS)),
        ("soffice_targets", list(&SOFFICE_TARGETS)),
        ("extensions", list(&EXTENSIONS.map(|row| row.0))),
    ])
}

/// The options given, last one winning.
#[derive(Debug, Default, PartialEq)]
struct Options(Vec<(&'static str, String)>);

impl Options {
    fn get(&self, name: &str) -> Option<&str> {
        let row = self.0.iter().rev().find(|row| row.0 == name)?;
        Some(&row.1)
    }
}

/// Split a subcommand's arguments with argparse's rules: `--name=value`, unique prefixes, text
/// with a space or a negative number is a value even after a dash, unknown options are ignored.
fn parse(
    args: &[String],
    known: &[&'static str],
    needed: &[&str],
) -> Result<(Vec<String>, Options), String> {
    let option = |arg: &str| {
        let name = arg.split('=').next().unwrap_or(arg);
        let near = |k: &str| !known.contains(&name) && name.len() > 2 && k.starts_with(name);
        let found = known.iter().filter(|k| **k == name || near(k));
        found.copied().collect::<Vec<_>>()
    };
    let dashed = |arg: &str| {
        let number =
            |rest: &str| rest.parse::<f64>().is_ok() && !rest.contains(char::is_alphabetic);
        arg.strip_prefix('-').is_some_and(|rest| {
            !option(arg).is_empty() || !(rest.is_empty() || arg.contains(' ') || number(rest))
        })
    };
    let (mut words, mut options) = (vec![], Options::default());
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            words.extend(rest.by_ref().cloned());
        } else if !dashed(arg) {
            words.push(arg.clone());
        } else {
            let value = arg.split_once('=').map(|pair| pair.1.to_owned());
            match (option(arg).as_slice(), value) {
                ([], _) => {}
                (["--stdin"], None) => options.0.push(("--stdin", String::new())),
                (["--stdin"], Some(_)) => return Err("argument --stdin: takes no value".into()),
                ([name], value) => {
                    let value = value.or_else(|| rest.next().filter(|v| !dashed(v)).cloned());
                    let value = value.ok_or(format!("argument {name}: expected one argument"))?;
                    options.0.push((name, value));
                }
                _ => return Err(format!("ambiguous option: {arg}")),
            }
        }
    }
    if words.len() < needed.len() {
        let missing = needed[words.len()..].join(", ");
        return Err(format!("the following arguments are required: {missing}"));
    }
    Ok((words, options))
}

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    let start = args.iter().position(|arg| !arg.starts_with('-'));
    let (command, rest) = start.map_or(("help", args), |at| (args[at].as_str(), &args[at + 1..]));
    let answer = match command {
        "help" => {
            println!("{DOC}");
            return 0;
        }
        "convert" => parse(rest, &["--to"], &["in_path", "out_path"]).map(|(words, options)| {
            convert(&words[0], &words[1], options.get("--to").unwrap_or(""))
        }),
        "build" => {
            let known = ["--from", "--content-file", "--content", "--stdin"];
            parse(rest, &known, &["out_path"]).map(|(words, options)| build(&words[0], &options))
        }
        "formats" => Ok(formats()),
        other => Err(format!(
            "invalid choice: '{other}' (choose from convert, build, formats, help)"
        )),
    };
    match answer {
        Ok(answer) => {
            println!("{}", render(answer));
            0
        }
        Err(why) => {
            eprintln!("usage: {PROG} {{convert,build,formats,help}} ...\n{PROG}: error: {why}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    fn build_args(words: &[&str]) -> Result<(Vec<String>, Options), String> {
        let known = ["--from", "--content-file", "--content", "--stdin"];
        parse(&args(words), &known, &["out_path"])
    }

    #[test]
    fn arguments_follow_the_python_parser() {
        let list = "- one\n- two";
        let (words, options) =
            build_args(&["--junk", "b.html", "--fr=csv", "--content", list]).unwrap();
        assert_eq!(words, ["b.html"]);
        assert_eq!(options.get("--from"), Some("csv"));
        assert_eq!(options.get("--content"), Some(list));
        assert_eq!(options.get("--content-file"), None);
        let refusals: [(&[&str], &str); 5] = [
            (
                &["b.html", "--content", "-one"],
                "argument --content: expected one argument",
            ),
            (
                &["b.html", "--from", "--stdin"],
                "argument --from: expected one argument",
            ),
            (&["b.html", "--stdin=3"], "argument --stdin: takes no value"),
            (&["b.html", "--cont", "x"], "ambiguous option: --cont"),
            (
                &["--stdin"],
                "the following arguments are required: out_path",
            ),
        ];
        for (words, why) in refusals {
            assert_eq!(build_args(words).unwrap_err(), why);
        }
    }

    #[test]
    fn formats_and_paths_match_python() {
        for (path, format) in [
            ("/tmp/x.docx", "docx"),
            ("/tmp/x.PPTX", "pptx"),
            ("/a/b.xlsx", "xlsx"),
            ("/x.md", "markdown"),
            ("/x.markdown", "markdown"),
            ("/x.csv", "csv"),
            ("/x.pdf", "pdf"),
            ("/x.html", "html"),
            ("/x.htm", "html"),
            ("/x.txt", "plain"),
            ("/x.unknown", ""),
            (".docx", ""),
            ("/x", ""),
        ] {
            assert_eq!(format_of(path), format, "{path}");
        }
        assert_eq!(tidy(".//sub/./a.docx"), Path::new("sub/a.docx"));
        assert_eq!(tidy("./").as_os_str(), ".");
    }

    #[test]
    fn settings_are_read_as_python_reads_them() {
        for on in ["1", "true", "TRUE", "yes", "on"] {
            assert!(truthy(on), "{on}");
        }
        for off in ["0", "false", "no", "off", "", "None"] {
            assert!(!truthy(off), "{off}");
        }
        assert!(truthy(&Value::Boolean(true).to_string()));
        assert!(!truthy(&Value::Boolean(false).to_string()));
        assert_eq!(integer(Some("42".into()), 0), 42);
        assert_eq!(integer(Some("nope".into()), 7), 7);
        assert_eq!(integer(None, 9), 9);
    }

    #[test]
    fn each_target_has_a_backend_and_a_filter() {
        for target in ["pptx", "docx", "pdf"] {
            assert!(PANDOC_TARGETS.contains(&target), "{target}");
        }
        assert!(SOFFICE_TARGETS.contains(&"xlsx") && !PANDOC_TARGETS.contains(&"xlsx"));
        for (target, filter) in [
            ("xlsx", "xlsx:Calc MS Excel 2007 XML"),
            ("docx", "docx:MS Word 2007 XML"),
            ("pptx", "pptx:Impress MS PowerPoint 2007 XML"),
            ("ods", "ods:calc8"),
            ("csv", "csv:Text - txt - csv (StarCalc)"),
            ("html", "html"),
            ("pdf", "pdf"),
        ] {
            assert_eq!(soffice_filter(target), filter);
        }
    }

    #[test]
    fn answers_print_as_python_prints_them() {
        assert_eq!(
            render(Ok(vec![
                ("output", text("/tmp/x.docx")),
                ("target", text("docx"))
            ])),
            r#"{"ok": true, "prog": "mios-docgen", "output": "/tmp/x.docx", "target": "docx"}"#
        );
        assert_eq!(
            render(Err(("é".into(), vec![("target", text("pdf"))]))),
            r#"{"ok": false, "prog": "mios-docgen", "error": "\u00e9", "target": "pdf"}"#
        );
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("x");
        assert_eq!(
            render(produce("conversion", Path::new("a.md"), &out, "", "qq")),
            r#"{"ok": false, "prog": "mios-docgen", "error": "unsupported conversion ? -> qq"}"#
        );
    }

    #[test]
    fn a_failing_backend_is_reported_with_its_stderr() {
        assert_eq!(
            run(
                "pandoc",
                Command::new("sh").args(["-c", "echo ' no ' >&2; exit 3"])
            ),
            Err("pandoc exit 3: no".into())
        );
        assert_eq!(
            run("soffice", Command::new("sh").args(["-c", "kill -9 $$"])),
            Err("soffice exit -9: ".into())
        );
        let gone = run("soffice", &mut Command::new("/no/such/soffice")).unwrap_err();
        assert!(gone.starts_with("soffice exit 127: backend binary not found"));
    }

    #[test]
    fn the_gate_and_the_size_limit_refuse() {
        let ask = |content: &str| {
            let options = Options(vec![("--content", content.into())]);
            render(build("/no/such/x.qq", &options))
        };
        let refused = r#"{"ok": false, "prog": "mios-docgen", "error": "#;
        // SAFETY: no other test reads or sets these variables.
        unsafe {
            std::env::set_var("MIOS_DOCGEN_ENABLE", "0");
            std::env::set_var("MIOS_DOCGEN_MAX_BYTES", "3");
            std::env::set_var("MIOS_DOCGEN_PANDOC", "/bin/sh");
            std::env::set_var("MIOS_DOCGEN_SOFFICE", "/no/such/soffice");
        }
        assert!(!enabled());
        assert!(ask("abc").starts_with(refused));
        assert_eq!(main(&args(&["convert", "/tmp/in.md", "/tmp/out.docx"])), 0);
        assert_eq!(main(&args(&["build", "/tmp/out.docx"])), 0);
        assert!(ask("abc").contains("mios-docgen disabled"));
        assert!(render(convert("/etc/passwd", "x.pdf", "")).contains("mios-docgen disabled"));
        unsafe { std::env::set_var("MIOS_DOCGEN_ENABLE", "1") };
        assert!(enabled());
        let probe = render(formats());
        assert!(probe.contains(r#""enabled": true, "pandoc": true, "soffice": false"#));
        assert!(probe.contains(r#""pandoc_targets": ["docx", "html""#));
        let gone = render(convert("/no/such/input.md", "/tmp/o.docx", ""));
        assert!(gone.starts_with(refused) && gone.contains("input not found: /no/such/input.md"));
        assert_eq!(
            main(&args(&["convert", "/no/such/input.md", "/tmp/o.docx"])),
            0
        );
        let empty = render(build("/tmp/o.docx", &Options::default()));
        assert!(empty.starts_with(refused) && empty.contains("--content-file"));
        assert!(ask("abc").contains("cannot determine output format"));
        assert!(ask("ab\u{e9}").contains("content exceeds max_bytes (3)"));
        assert!(render(convert("/etc/passwd", "x.pdf", "")).contains("input exceeds max_bytes (3)"));
    }
}
