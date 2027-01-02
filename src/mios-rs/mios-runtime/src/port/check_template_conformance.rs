// AI-hint: Checks that tracked source files follow the [templates.*] type that claims them: hint header, script rules, body markers.
// AI-related: usr/share/mios/templates/, usr/share/mios/mios.toml, tools/native/mios-template-conform, automation/98-drift-checks.sh
use crate::support::{at, quiet_pipe, Outcome};
use regex::{Regex, RegexSet};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    io::{Read, Write},
    os::unix::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};
use toml::Value;

pub const TOOLS: &[crate::Tool] = &[("check-template-conformance", main)];

const USAGE: &str =
    "usage: check-template-conformance [-h] [--root ROOT] [--max-unconforming MAX_UNCONFORMING]";
const INSTALL: &str = "[Install]";

fn main(args: &[String]) -> i32 {
    quiet_pipe();
    check(args).unwrap_or_else(|error| {
        eprintln!("FAIL: {error}");
        1
    })
}

struct Cli {
    root: String,
    ceiling: Option<i64>,
    help: bool,
    /// The first bad argument. The native checker sees the arguments first, so this is reported late.
    bad: Option<String>,
}

fn parse(args: &[String], root: &str) -> Cli {
    let mut cli = Cli {
        root: root.into(),
        ceiling: None,
        help: false,
        bad: None,
    };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let (flag, value) = match arg.split_once('=') {
            Some((flag, value)) => (flag, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let mut unusable = None;
        match flag {
            "-h" | "--help" => cli.help = true,
            "--root" | "--max-unconforming" => match value.or_else(|| next_value(&mut rest)) {
                None => unusable = Some(format!("argument {flag}: expected one argument")),
                Some(value) if flag == "--root" => cli.root = value,
                Some(value) => match value.trim().parse() {
                    Ok(number) => cli.ceiling = Some(number),
                    Err(_) => {
                        unusable = Some(format!("argument {flag}: invalid int value: '{value}'"));
                    }
                },
            },
            _ => {
                let unknown = || format!("unrecognized arguments: {arg}");
                cli.bad.get_or_insert_with(unknown);
            }
        }
        // As in argparse, an unusable value ends the parse; an unknown argument does not.
        if unusable.is_some() {
            cli.bad = unusable;
            break;
        }
    }
    cli
}

/// The next argument, unless it is itself an option; a negative number is a value.
fn next_value(rest: &mut std::slice::Iter<String>) -> Option<String> {
    let next = rest.as_slice().first()?;
    if next.len() > 1 && next.starts_with('-') && next.parse::<f64>().is_err() {
        return None;
    }
    rest.next().cloned()
}

fn check(args: &[String]) -> Outcome<i32> {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let home = Some(env("MIOS_THEME_ROOT"))
        .filter(|root| !root.is_empty())
        .unwrap_or_else(|| "/".into());
    let home = home.as_str();
    let cli = parse(args, home);
    let root = Path::new(&cli.root);
    // Off an installed MiOS the checkout being checked supplies its own templates.
    let ssot = |home: &str| Path::new(home).join("usr/share/mios/mios.toml").is_file();
    let home = if env("MIOS_THEME_ROOT").is_empty() && !ssot(home) && ssot(&cli.root) {
        cli.root.as_str()
    } else {
        home
    };
    if root.join("usr/share/mios/mios.toml").is_file() {
        if let Some(native) = native_checker(Path::new(home)) {
            let error = Command::new(&native)
                .args(args)
                .env("MIOS_THEME_ROOT", home)
                .env("MIOS_TOML_ROOT", home)
                .exec();
            return Err(format!("cannot run {}: {error}", native.display()).into());
        }
    }
    if cli.help {
        println!("{USAGE}");
        return Ok(0);
    }
    if let Some(bad) = cli.bad {
        eprintln!("{USAGE}\ncheck-template-conformance: error: {bad}");
        return Ok(2);
    }

    audit(
        root,
        Path::new(home),
        cli.ceiling,
        strict(env),
        || Ok(mios_resolver::resolve_merged(Some(Path::new(home)), false)?),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
}

/// Whether a run that could check nothing must fail.
fn strict(env: impl Fn(&str) -> String) -> bool {
    let set =
        |name| !["", "0", "false", "no", "off"].contains(&env(name).trim().to_lowercase().as_str());
    set("CI") || set("MIOS_STRICT") || env("MIOS_DRIFT_REQUIRE_TOOLS") == "1"
}

/// Check the files below `root` against the templates `config` gives and the grandfather list in `home`.
fn audit(
    root: &Path,
    home: &Path,
    ceiling: Option<i64>,
    strict: bool,
    config: impl FnOnce() -> Outcome<Value>,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Outcome<i32> {
    let tagger = Tagger::new()?;
    let sidecar = sidecar(root);
    let files = tagger.walk(root, &sidecar);
    if files.is_empty() {
        // An empty walk proves nothing, so a strict run must not pass on it.
        if strict {
            return Err(format!(
                "no files to check in {}; template conformance cannot be enforced (strict run).",
                root.display()
            )
            .into());
        }
        // 98-drift-checks.sh reports a skip on "Warning: mios-ai-tag".
        writeln!(
            err,
            "Warning: mios-ai-tag rules found no files to check in {}; skipping conformance check (interactive run).",
            root.display()
        )?;
        return Ok(0);
    }

    let merged = config()?;
    let templates = templates(&merged)?;
    let excluded = exclusions(&merged)?;
    let listed = home.join("usr/share/mios/templates/conformance-grandfathered.list");
    let listed = if listed.is_file() {
        fs::read_to_string(listed)?
    } else {
        String::new()
    };
    let grandfathered: HashSet<&str> = listed.lines().map(str::trim).collect();

    let mut checked = 0;
    let mut failed = Vec::new();
    for (path, rel) in &files {
        if excluded.is_match(rel) || grandfathered.contains(rel.as_str()) {
            continue;
        }
        checked += 1;
        // The first template that claims a file is the only one it answers to.
        let claimed = templates.iter().find(|t| t.pattern.is_match(rel));
        if let Some(problem) =
            claimed.and_then(|t| problem(path, rel, t, &tagger, sidecar.contains(rel)))
        {
            failed.push(format!("    {rel}: {problem}"));
        }
    }
    let ceiling = ceiling
        .or_else(|| at(&merged, "ai_tag.max_unconforming")?.as_integer())
        .unwrap_or(0);
    writeln!(
        out,
        "[conformance] checked={checked} unconforming={} ceiling={ceiling}",
        failed.len()
    )?;
    if !failed.is_empty() {
        writeln!(err, "Non-conforming files:\n{}", failed.join("\n"))?;
    }
    if failed.len() as i64 > ceiling {
        return Err(format!(
            "{} unconforming files exceeds ceiling {ceiling}",
            failed.len()
        )
        .into());
    }
    Ok(0)
}

fn native_checker(home: &Path) -> Option<PathBuf> {
    const NAME: &str = "mios-template-conform";
    let named = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(path) = named("MIOS_CONFORM_BIN") {
        return Some(PathBuf::from(path)).filter(|path| path.is_file());
    }
    named("MIOS_NATIVE_BIN_DIR")
        .map(PathBuf::from)
        .into_iter()
        .chain([
            home.join("tools/native/target/release"),
            home.join("tools/native/target/debug"),
            "/usr/bin".into(),
            "/usr/local/bin".into(),
        ])
        .map(|dir| dir.join(NAME))
        .find(|path| path.is_file())
}

struct Template {
    name: String,
    pattern: Regex,
    header: bool,
    shebang_lf: bool,
    exec_bit: bool,
    markers: Vec<String>,
    ordered: Vec<String>,
    /// Unit path to the operator ruling that forbids its [Install] section.
    rulings: HashMap<String, String>,
}

fn templates(merged: &Value) -> Outcome<Vec<Template>> {
    let types = merged
        .get("templates")
        .and_then(Value::as_table)
        .filter(|types| !types.is_empty())
        .ok_or("[templates] section in mios.toml is missing or empty")?;
    let rules = section(merged, "template_script_rules")?;
    let rule = |key: &str| -> Outcome<Vec<&str>> {
        let Some(names) = rules.and_then(|rules| rules.get(key)) else {
            return Ok(Vec::new());
        };
        let names = names.as_array().ok_or_else(|| {
            format!("[template_script_rules].{key} must be a list of template names")
        })?;
        names
            .iter()
            .map(|name| {
                name.as_str().filter(|n| types.contains_key(*n)).ok_or_else(|| {
                    let shown = name.to_string(); format!("[template_script_rules].{key} names '{}', which is not a [templates.*] type", shown.trim_matches('"')).into()
                })
            })
            .collect()
    };
    let (shebang_lf, exec_bit) = (rule("shebang_lf")?, rule("exec_bit")?);
    let mut out = Vec::new();
    for (name, spec) in types {
        let pattern = match spec.get("match") {
            Some(pattern) => pattern
                .as_str()
                .ok_or_else(|| format!("[templates.{name}].match must be a string"))?,
            None => "",
        };
        if name == "placeholders" || pattern.is_empty() {
            continue;
        }
        let pattern = Regex::new(pattern).map_err(|e| format!("[templates.{name}].match: {e}"))?;
        let strings = |key: &str| -> Outcome<Vec<String>> {
            let Some(list) = spec.get(key) else {
                return Ok(Vec::new());
            };
            list.as_array()
                .and_then(|list| list.iter().map(|m| m.as_str().map(String::from)).collect())
                .ok_or_else(|| format!("[templates.{name}].{key} must be a list of strings").into())
        };
        out.push(Template {
            header: spec
                .get("required_header")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            shebang_lf: shebang_lf.contains(&name.as_str()),
            exec_bit: exec_bit.contains(&name.as_str()),
            markers: strings("required_markers")?,
            ordered: strings("required_ordered")?,
            rulings: rulings(name, spec, &pattern)?,
            name: name.clone(),
            pattern,
        });
    }
    if out.is_empty() {
        return Err("no template compiled from [templates]".into());
    }
    Ok(out)
}

/// An optional top-level table; any other type there would silently switch its rules off.
fn section<'a>(merged: &'a Value, name: &str) -> Outcome<Option<&'a toml::Table>> {
    match merged.get(name) {
        Some(value) => Ok(Some(
            value
                .as_table()
                .ok_or_else(|| format!("[{name}] must be a table"))?,
        )),
        None => Ok(None),
    }
}

/// `[templates.<t>.install_exemptions]`: unit file name = "Ruling <id>: reason".
fn rulings(name: &str, spec: &Value, pattern: &Regex) -> Outcome<HashMap<String, String>> {
    let Some(rows) = spec.get("install_exemptions") else {
        return Ok(HashMap::new());
    };
    let table = format!("[templates.{name}].install_exemptions");
    let rows = rows
        .as_table()
        .ok_or_else(|| format!("{table} must be a table of unit = reason"))?;
    let dest = spec.get("dest_dir").and_then(Value::as_str).unwrap_or("");
    let dest = dest.trim_end_matches('/');
    if dest.is_empty() && !rows.is_empty() {
        return Err(format!("{table} needs the template's dest_dir to locate units").into());
    }
    let mut out = HashMap::new();
    for (unit, reason) in rows {
        let ruling = reason
            .as_str()
            .and_then(|reason| reason.trim().strip_prefix("Ruling "))
            .and_then(|rest| rest.split(|c: char| c == ':' || c.is_whitespace()).next())
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                format!(
                    "{table} '{unit}' must give its reason as \"Ruling <id>: ...\" \
                     -- an exemption without a ruling is a silent skip"
                )
            })?;
        let rel = format!("{dest}/{unit}");
        if !pattern.is_match(&rel) {
            return Err(format!(
                "{table} '{unit}' resolves to {rel}, which the template does not govern"
            )
            .into());
        }
        out.insert(rel, ruling.into());
    }
    Ok(out)
}

/// `[template_exclude].globs`: "name/" is a directory anywhere in the path, any other glob the whole path.
fn exclusions(merged: &Value) -> Outcome<RegexSet> {
    const WRONG: &str = "[template_exclude].globs must be a list of non-empty strings";
    let mut patterns = Vec::new();
    if let Some(globs) = section(merged, "template_exclude")?.and_then(|t| t.get("globs")) {
        for glob in globs.as_array().ok_or(WRONG)? {
            let glob = glob.as_str().filter(|g| !g.is_empty()).ok_or(WRONG)?;
            if glob.ends_with('/') && glob.trim_end_matches('/').contains('/') {
                continue; // one directory name never holds a slash, so this matches nothing
            }
            let (start, any, end) = if glob.ends_with('/') {
                ("(?:^|/)", "[^/]", "/")
            } else {
                ("^", ".", "$")
            };
            let body = regex::escape(glob.trim_end_matches('/'))
                .replace(r"\*", &format!("{any}*"))
                .replace(r"\?", any);
            patterns.push(format!("(?s){start}{body}{end}"));
        }
    }
    Ok(RegexSet::new(patterns)?)
}

fn problem(
    path: &Path,
    rel: &str,
    t: &Template,
    tagger: &Tagger,
    in_sidecar: bool,
) -> Option<String> {
    let raw = fs::read(path).ok()?;
    let by = format!("(required by {})", t.name);
    let content = String::from_utf8_lossy(&raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let head = content
        .char_indices()
        .nth(8192)
        .map_or(content.len(), |c| c.0);
    let hinted = tagger.has_hint(&content[..head]);
    if t.header && !hinted && !in_sidecar {
        return Some(format!("Missing AI-hint header {by}"));
    }
    if t.shebang_lf && !raw.starts_with(b"#!") {
        return Some(format!("Missing first-line shebang {by}"));
    }
    if t.shebang_lf && raw.contains(&b'\r') {
        return Some(format!(
            "CR or CRLF line ending; scripts must be LF-only {by}"
        ));
    }
    if t.exec_bit && !executable(path) {
        return Some(format!("Missing executable bit {by}"));
    }
    if in_sidecar && !hinted {
        return None; // a compiled port has no body to check
    }
    let ruling = t.rulings.get(rel);
    if let Some(ruling) = ruling {
        if content.contains(INSTALL) {
            return Some(format!(
                "Stale install exemption: the unit has '{INSTALL}'; drop it from [templates.{}].install_exemptions",
                t.name
            ));
        }
        if !content.contains(&format!("Ruling {ruling}")) {
            return Some(format!(
                "Install exemption cites Ruling {ruling}, but the unit does not {by}"
            ));
        }
    }
    let applies = |marker: &&String| ruling.is_none() || *marker != INSTALL;
    if let Some(marker) = t
        .markers
        .iter()
        .filter(applies)
        .find(|marker| !content.contains(*marker))
    {
        return Some(format!("Missing required body marker '{marker}' {by}"));
    }
    let mut rest = content.as_str();
    for marker in t.ordered.iter().filter(applies) {
        match rest.split_once(marker) {
            Some((_, after)) => rest = after,
            None => {
                return Some(format!(
                    "Out-of-order or missing required ordered marker '{marker}' {by}"
                ))
            }
        }
    }
    None
}

/// `os.access(path, os.X_OK)`: whether this user may run it, not whether anyone may.
fn executable(path: &Path) -> bool {
    std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: the pointer is a NUL-terminated string that outlives the call.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0)
}

/// Which files carry a hint header, and how it reads: the same rules `mios-ai-tag` applies.
struct Tagger {
    skip_dir: Regex,
    skip_file: Regex,
    /// A wrapped hint line: indented by two or more spaces after its comment marks.
    wrapped: Regex,
}

const EXTENSIONS: &str =
    "bash bat bu build cfg cmd conf container cron css defaults desktop dockerignore \
    editorconfig env fc gitattributes gitignore html if image in ini j2 jinja js kargs ks md \
    mod mount network nft pam path pod pp preset ps1 psm1 py qml repo rs rules service sh \
    snap socket spec sql star sudoers target te template timer tmpl toml txt volume yaml yml";
const NAMES: &str =
    ".bashrc .dockerignore .editorconfig .gitattributes .gitignore .profile Containerfile \
    Dockerfile Justfile Kitfile Makefile Modelfile justfile";
const SKIP_DIR: &str = r"(?x)(^|/)(\.git|\.venv|venv|node_modules|site-packages|__pycache__|web_dist|dist|assets|
    \.cache|\.mypy_cache|\.pytest_cache|\.ruff_cache|target|base-qwen[^/]*|\.idea|
    \.vscode-test|finetune/venv|\.gemini|\.rustup|\.tmp\.driveupload|tr_clone|tr_remote|
    shellcheck-v[0-9.]+|\.agents|\.artifacts|
    \.(claude|opencode)/(agents|commands)|\.(codex|vibe|github)/agents|commands/(claude|codex|
    copilot|spark)|usr/share/mios/open-webui/system-prompts|usr/share/mios/(vendored|
    extensions|postgres/migrations)|tests/templates/golden|
    tests/(golden(\.txt)?|snapshots|cmd|cli|fixtures/cdi)|docs/agy/w10-live-boot)(/|$)";
const SKIP_FILE: &str = r"(?ix)\.(gguf|safetensors|bin|pt|pth|onnx|png|jpg|jpeg|gif|ico|webp|svg|woff2?|ttf|otf|so|o|a|
    zip|gz|xz|zst|tar|whl|pyc|wasm|pdf|mp4|mp3|lock)$|\.json\.tmpl$|(^|
    /)(\.mios/system-prompt\.md|\.prompt\.md|TASKS\.md|automation/lib/globals\.(sh|ps1)|
    usr/share/mios/(names\.generated\.txt|referenced_names\.txt|
    reference/env-baseline\.txt)|\.devcontainer/Containerfile|
    usr/share/mios/windows/MiOS-[^/]*\.cfg)$";

impl Tagger {
    fn new() -> Outcome<Tagger> {
        Ok(Tagger {
            skip_dir: Regex::new(SKIP_DIR)?,
            skip_file: Regex::new(SKIP_FILE)?,
            wrapped: Regex::new(r"^[#/<!;\-*\s]*\s{2,}(\S.*)")?,
        })
    }

    /// Registered compiled ports, then every taggable file git tracks, or every one on this filesystem without git.
    fn walk(&self, root: &Path, sidecar: &BTreeSet<String>) -> Vec<(PathBuf, String)> {
        let mut files: Vec<_> = sidecar
            .iter()
            .map(|rel| (root.join(rel), rel.clone()))
            .filter(|(path, _)| path.is_file() && !is_text(path))
            .collect();
        let listed = Command::new("git")
            .args(["ls-files", "-z"])
            .current_dir(root)
            .output();
        let Some(listed) = listed.ok().filter(|done| done.status.success()) else {
            if let Ok(meta) = fs::metadata(root) {
                self.descend(root, root, meta.dev(), &mut files);
            }
            return files;
        };
        let text = String::from_utf8_lossy(&listed.stdout);
        let mut rels: Vec<&str> = text.split('\0').filter(|rel| !rel.is_empty()).collect();
        rels.sort_unstable();
        files.extend(
            rels.into_iter()
                .filter(|rel| !self.skip_dir.is_match(rel))
                .map(|rel| (root.join(rel), rel.to_owned()))
                .filter(|(path, _)| self.taggable(path)),
        );
        files
    }

    fn descend(&self, root: &Path, dir: &Path, device: u64, files: &mut Vec<(PathBuf, String)>) {
        if self.skip_dir.is_match(&dir.to_string_lossy()) {
            return;
        }
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        let mut paths: Vec<_> = entries.map(|entry| entry.path()).collect();
        paths.sort_unstable();
        let (dirs, plain): (Vec<_>, Vec<_>) = paths.into_iter().partition(|path| path.is_dir());
        for path in plain {
            if self.taggable(&path) {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let rel = rel.to_string_lossy().into_owned();
                files.push((path, rel));
            }
        }
        for path in dirs {
            // Links are not followed, and /proc or a network mount is not part of the tree.
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && m.dev() == device) {
                self.descend(root, &path, device, files);
            }
        }
    }

    fn taggable(&self, path: &Path) -> bool {
        let base = path.file_name().unwrap_or_default().to_string_lossy();
        let extension = path.extension().map(|e| e.to_string_lossy().to_lowercase());
        let named = match &extension {
            Some(extension) => EXTENSIONS.split(' ').any(|known| known == extension),
            None => false,
        };
        path.is_file()
            && !self.skip_file.is_match(&path.to_string_lossy())
            && (named
                || NAMES.split(' ').any(|known| known == base)
                || (extension.is_none() && start(path).starts_with(b"#!")))
            && is_text(path)
    }

    /// Whether the first AI-hint line in the first 40, with its wrapped lines, says anything.
    fn has_hint(&self, head: &str) -> bool {
        const MARKS: [char; 8] = ['#', '/', '<', '!', ';', '-', '*', ' '];
        let says = |text: &str| {
            let text = text.trim().trim_end_matches(['-', '>']);
            text.contains(|c: char| !c.is_whitespace() && c != '"' && c != '\'')
        };
        let mut lines = head.lines().take(40);
        let hint = lines.by_ref().find_map(|line| {
            let at = line.to_ascii_lowercase().find("ai-hint:")? + "ai-hint:".len();
            line.get(at..).filter(|rest| !rest.is_empty())
        });
        hint.is_some_and(|hint| {
            says(hint)
                || lines
                    .map_while(|line| {
                        let bare = line
                            .trim_start_matches(|c: char| MARKS.contains(&c) || c.is_whitespace())
                            .to_ascii_lowercase();
                        let next = ["ai-hint:", "ai-related:", "ai-functions:"];
                        if next.iter().any(|key| bare.starts_with(key)) {
                            return None;
                        }
                        Some(self.wrapped.captures(line)?.get(1)?.as_str())
                    })
                    .any(says)
        })
    }
}

/// The first 2048 bytes; empty when the file cannot be read.
fn start(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(file) = fs::File::open(path) {
        let _ = file.take(2048).read_to_end(&mut bytes);
    }
    bytes
}

fn is_text(path: &Path) -> bool {
    fs::File::open(path).is_ok() && !start(path).contains(&0)
}

/// `[aihints.<tool>]` in the checked tree: compiled ports whose hint cannot live in the file.
fn sidecar(root: &Path) -> BTreeSet<String> {
    let doc = fs::read_to_string(root.join("usr/share/mios/mios.toml"))
        .ok()
        .and_then(|text| text.parse::<Value>().ok());
    let rows = doc.as_ref().and_then(|doc| doc.get("aihints")?.as_table());
    rows.into_iter()
        .flat_map(|rows| rows.values())
        .filter_map(|row| {
            let field = |key| row.get(key).and_then(Value::as_str).unwrap_or("").trim();
            let path = field("path").trim_start_matches('/').replace('\\', "/");
            let hinted = !field("hint")
                .trim_matches(|c: char| c.is_whitespace() || c == '"' || c == '\'')
                .is_empty();
            (hinted && !path.is_empty()).then_some(path)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TYPE: &str = r"[templates.unit]
match = '^etc/systemd/system/[^/]+\.service$'
dest_dir = 'etc/systemd/system/'
required_markers = ['[Unit]', '[Install]']
required_ordered = ['[Unit]', '[Install]']
";
    const GOOD: &str =
        "# AI-hint: sample unit\n[Unit]\nDescription=a\n[Install]\nWantedBy=multi-user.target\n";

    fn config(text: &str) -> Outcome<Vec<Template>> {
        let merged: Value = text.parse()?;
        exclusions(&merged)?;
        templates(&merged)
    }

    #[test]
    fn files_and_settings_are_judged_by_their_template() {
        let exempt = |row: &str| format!("{TYPE}[templates.unit.install_exemptions]\n{row}");
        let ruled = exempt("'a.service' = 'Ruling Q7: off'");
        let script =
            format!("{TYPE}[template_script_rules]\nshebang_lf = ['unit']\nexec_bit = ['unit']");
        let no_install = GOOD.replace("[Install]", "");
        let no_hint = GOOD.split_once('\n').unwrap().1;
        #[rustfmt::skip]
        let files = [
            (TYPE, GOOD, ""),
            (TYPE, no_hint, "Missing AI-hint header (required by unit)"),
            (TYPE, no_install.as_str(), "Missing required body marker '[Install]' (required by unit)"),
            (TYPE, "# AI-hint: x\n[Install]\n[Unit]\n",
                "Out-of-order or missing required ordered marker '[Install]' (required by unit)"),
            (ruled.as_str(), "# AI-hint: x, Ruling Q7\n[Unit]\n", ""),
            (ruled.as_str(), "# AI-hint: x\n[Unit]\n",
                "Install exemption cites Ruling Q7, but the unit does not (required by unit)"),
            (ruled.as_str(), GOOD,
                "Stale install exemption: the unit has '[Install]'; drop it from [templates.unit].install_exemptions"),
            (script.as_str(), "# AI-hint: x\n", "Missing first-line shebang (required by unit)"),
            (script.as_str(), "#!/bin/sh\r\n# AI-hint: x\r\n",
                "CR or CRLF line ending; scripts must be LF-only (required by unit)"),
            (script.as_str(), "#!/bin/sh\n# AI-hint: x\n", "Missing executable bit (required by unit)"),
        ];
        let tagger = Tagger::new().unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        for (settings, body, want) in files {
            let types = config(settings).unwrap();
            fs::write(file.path(), body).unwrap();
            let rel = "etc/systemd/system/a.service";
            let got = problem(file.path(), rel, &types[0], &tagger, false);
            let want = (!want.is_empty()).then_some(want);
            assert_eq!(got.as_deref(), want, "{settings}\n{body}");
        }

        let no_ruling = exempt("'a.service' = 'because'");
        let not_governed = exempt("'a.timer' = 'Ruling Q7: off'");
        let no_type = format!("{TYPE}[template_script_rules]\nexec_bit = ['nope']");
        #[rustfmt::skip]
        let refused = [
            (no_ruling.as_str(), "[templates.unit].install_exemptions 'a.service' must give its reason as \
                \"Ruling <id>: ...\" -- an exemption without a ruling is a silent skip"),
            (not_governed.as_str(), "[templates.unit].install_exemptions 'a.timer' resolves to \
                etc/systemd/system/a.timer, which the template does not govern"),
            (no_type.as_str(), "[template_script_rules].exec_bit names 'nope', which is not a [templates.*] type"),
            ("[templates.a]\nmatch = 'x'\nrequired_markers = 'y'",
                "[templates.a].required_markers must be a list of strings"),
            ("[templates.a]\nmatch = 1", "[templates.a].match must be a string"),
            ("[ai_tag]\nmax_unconforming = 0", "[templates] section in mios.toml is missing or empty"),
            ("template_exclude = 'x'", "[template_exclude] must be a table"),
            ("[template_exclude]\nglobs = ['']", "[template_exclude].globs must be a list of non-empty strings"),
        ];
        for (settings, want) in refused {
            let why = config(settings).err().map(|why| why.to_string());
            assert_eq!(why.as_deref(), Some(want), "{settings}");
        }
    }

    #[test]
    fn options_globs_and_hints_read_as_in_python() {
        // An option is never taken as a value; a negative number is one.
        let no_value = Some("argument --root: expected one argument");
        let unknown = Some("unrecognized arguments: --bogus");
        for (line, help, bad, ceiling) in [
            ("--root -h", false, no_value, None),
            ("--bogus -h", true, unknown, None),
            ("--root --max-unconforming 3", false, no_value, None),
            ("--max-unconforming -1", false, None, Some(-1)),
        ] {
            let args: Vec<String> = line.split(' ').map(String::from).collect();
            let cli = parse(&args, "/");
            let got = (cli.help, cli.bad.as_deref(), cli.ceiling);
            assert_eq!(got, (help, bad, ceiling), "{line}");
        }

        let globs = "[template_exclude]\nglobs = ['target/', 'tools/*/tests/*/*', 'a/b/']";
        let set = exclusions(&globs.parse().unwrap()).unwrap();
        for path in ["a/target/b.rs", "target/b.rs", "tools/x/y/tests/a/b.sh"] {
            assert!(set.is_match(path), "{path}");
        }
        // "a/b/" is no single directory name, so it matches nothing.
        for path in [
            "a/target",
            "a/mytarget/b.rs",
            "tools/x/tests/a.sh",
            "a/b/c.sh",
        ] {
            assert!(!set.is_match(path), "{path}");
        }

        let tagger = Tagger::new().unwrap();
        let late = format!("{}# AI-hint: late", "\n".repeat(40));
        for (head, want) in [
            ("<!-- AI-hint:  -->\n     wrapped text -->\n", true),
            ("x\n// ai-hint: y", true),
            ("# AI-hint: \n# AI-related: y\n#   late", false),
            ("<!-- AI-hint: -->\ntext", false),
            (late.as_str(), false),
        ] {
            assert_eq!(tagger.has_hint(head), want, "{head}");
        }
    }

    #[test]
    fn shipped_globs_drop_vendored_and_generated_files_only() {
        let shipped = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../usr/share/mios/mios.toml"
        );
        let shipped: Value = fs::read_to_string(shipped).unwrap().parse().unwrap();
        let set = exclusions(&shipped).unwrap();
        for path in [
            "usr/share/mios/x/node_modules/a/package.json",
            "tools/native/target/debug/a.json",
            "tools/web/dist/app.ts",
            "src/vendor/lib/x.toml",
            "usr/lib/__pycache__/a.json",
        ] {
            assert!(set.is_match(path), "{path}");
        }
        for path in [
            "usr/share/mios/x.json",
            "tools/native/mios-gen/src/a.toml",
            "tools/targets/a.json",
            "tools/vendorish/a.json",
            "dist",
        ] {
            assert!(!set.is_match(path), "{path}");
        }
        assert!(exclusions(&Value::Table(Default::default()))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn globs_and_hints_read_as_in_python() {
        let globs = "[template_exclude]\nglobs = ['target/', 'tools/*/tests/*/*']";
        let set = exclusions(&globs.parse().unwrap()).unwrap();
        for (path, want) in [
            ("a/target/b.rs", true),
            ("target/b.rs", true),
            ("a/target", false),
            ("a/mytarget/b.rs", false),
            ("tools/x/y/tests/a/b.sh", true),
            ("tools/x/tests/a.sh", false),
        ] {
            assert_eq!(set.is_match(path), want, "{path}");
        }
        for bad in ["'target/'", "[3]"] {
            let config = format!("[template_exclude]\nglobs = {bad}");
            assert!(exclusions(&config.parse().unwrap()).is_err(), "{bad}");
        }
        let nested = exclusions(&"[template_exclude]\nglobs = ['a/b/']".parse().unwrap()).unwrap();
        assert!(!nested.is_match("a/b/c.sh"));
        assert!(exclusions(&"template_exclude = 'x'".parse().unwrap()).is_err());
        assert!(exclusions(&"[template_exclude]\nglobs = ['']".parse().unwrap()).is_err());

        let tagger = Tagger::new().unwrap();
        assert!(tagger.has_hint("<!-- AI-hint:  -->\n     wrapped text -->\n"));
        assert!(tagger.has_hint("x\n// ai-hint: y"));
        assert!(!tagger.has_hint("# AI-hint: \n# AI-related: y\n#   late"));
        assert!(!tagger.has_hint("<!-- AI-hint: -->\ntext"));
        assert!(!tagger.has_hint(&format!("{}# AI-hint: late", "\n".repeat(40))));
    }

    const SSOT: &str = "usr/share/mios/mios.toml";

    const TOOL: &str = "usr/libexec/mios/mios-demo.py";

    const SCRIPT: &str = "#!/usr/bin/env python3\n# AI-hint: demo tool.\nprint(1)\n";

    fn checkout() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
    }

    fn shipped() -> Value {
        let text = fs::read_to_string(checkout().join(SSOT)).unwrap();
        text.parse().unwrap()
    }

    fn plant(files: &[(&str, &str, u32)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, text, mode) in files {
            let path = dir.path().join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(*mode))
                .unwrap();
        }
        dir
    }

    /// Exit code and everything printed by a run on `root`, with `config` or the tree's own file.
    fn ran(root: &Path, config: Option<&Value>, strict: bool) -> (i32, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let own = || Ok(fs::read_to_string(root.join(SSOT))?.parse()?);
        let load = || config.map_or_else(own, |config| Ok(config.clone()));
        let home = checkout();
        // With the shipped file its own ceiling must not hide a finding.
        let ceiling = config.map(|_| 0);
        let done = audit(root, &home, ceiling, strict, load, &mut out, &mut err);
        out.extend(err);
        let mut text = String::from_utf8(out).unwrap();
        let code = done.unwrap_or_else(|error| {
            text.push_str(&format!("FAIL: {error}\n"));
            1
        });
        (code, text)
    }

    #[test]
    fn a_run_prints_its_count_and_every_problem() {
        const UNIT: &str = "etc/systemd/system/a.service";
        let ssot = format!("# AI-hint: x\n[ai_tag]\nmax_unconforming = 0\n{TYPE}");
        let no_hint = GOOD.split_once('\n').unwrap().1;
        let no_install = GOOD.replace("[Install]", "");
        let header = "Missing AI-hint header (required by unit)";
        let marker = "Missing required body marker '[Install]' (required by unit)";
        #[rustfmt::skip]
        let rows = [
            (GOOD, "", None, 2, 0, None),
            (no_hint, "", None, 2, 0, Some(header)),
            (no_install.as_str(), "", None, 2, 0, Some(marker)),
            (no_hint, "", Some(1), 2, 1, Some(header)),
            (no_hint, UNIT, None, 1, 0, None),
        ];
        for (body, grandfathered, flag, checked, ceiling, problem) in rows {
            let dir = plant(&[(SSOT, &ssot, 0o644), (UNIT, body, 0o644)]);
            let list = "usr/share/mios/templates/conformance-grandfathered.list";
            let list = dir.path().join(list);
            fs::create_dir_all(list.parent().unwrap()).unwrap();
            fs::write(list, format!("{grandfathered}\n")).unwrap();
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let config = || Ok(ssot.parse()?);
            let root = dir.path();
            let done = audit(root, root, flag, true, config, &mut out, &mut err);
            let bad = i64::from(problem.is_some());
            let count =
                format!("[conformance] checked={checked} unconforming={bad} ceiling={ceiling}\n");
            assert_eq!(String::from_utf8(out).unwrap(), count);
            let list = problem.map(|why| format!("Non-conforming files:\n    {UNIT}: {why}\n"));
            assert_eq!(String::from_utf8(err).unwrap(), list.unwrap_or_default());
            let over = "1 unconforming files exceeds ceiling 0".to_owned();
            let failed = done.map_err(|why| why.to_string());
            assert_eq!(failed, if bad > ceiling { Err(over) } else { Ok(0) });
        }
    }

    #[test]
    fn from_test_task_1693_preserve_ai_hint_discoverability() {
        let config =
            "# AI-hint: x\n[templates.bash-tool]\nmatch = '^usr/libexec/mios/mios-[\\w-]+$'\n\
                      required_markers = ['set -e']\n";
        let row = "[aihints.p]\npath = 'usr/libexec/mios/mios-ported'\nhint = ";
        for (registry, checked) in [
            (String::new(), 2),
            (format!("{row}'Ported tool'"), 3),
            (format!("{row}''"), 2),
        ] {
            let script = "#!/bin/bash\n# AI-hint: fixture\nset -e\n";
            let dir = plant(&[
                (SSOT, &format!("{config}{registry}"), 0o644),
                ("usr/libexec/mios/mios-script", script, 0o755),
                ("usr/libexec/mios/mios-ported", "\x7fELF\0 compiled", 0o755),
            ]);
            let want = format!("[conformance] checked={checked} unconforming=0 ceiling=0\n");
            assert_eq!(ran(dir.path(), None, true), (0, want), "{registry}");
        }
    }

    #[test]
    fn from_test_task_1715_replace_sourcefileloader_dynamic_import() {
        for (name, value, want) in [
            ("CI", "true", true),
            ("CI", "false", false),
            ("CI", "", false),
            ("MIOS_STRICT", "1", true),
            ("MIOS_STRICT", "0", false),
            ("MIOS_DRIFT_REQUIRE_TOOLS", "1", true),
            ("MIOS_DRIFT_REQUIRE_TOOLS", "0", false),
        ] {
            let env = |asked: &str| if asked == name { value } else { "" }.to_owned();
            assert_eq!(strict(env), want, "{name}={value}");
        }
        let bare = "# AI-hint: ssot\n[ai_tag]\nmax_unconforming = 0\n";
        for (files, strict, code, want) in [
            (
                &[][..],
                true,
                1,
                "template conformance cannot be enforced (strict run)",
            ),
            (
                &[],
                false,
                0,
                "skipping conformance check (interactive run)",
            ),
            (
                &[(SSOT, bare, 0o644)],
                false,
                1,
                "FAIL: [templates] section in mios.toml is missing or empty",
            ),
        ] {
            let (got, text) = ran(plant(files).path(), None, strict);
            assert_eq!(got, code, "{text}");
            assert!(text.contains(want), "{text}");
        }
    }

    #[test]
    fn from_test_task_1909_generative_end_end_conformance() {
        let config = shipped();
        let kinds = config["templates"].as_table().unwrap().keys();
        // A template with scaffold = false is only filled in by its generator.
        let made = |kind: &&String| {
            config["templates"][kind.as_str()].get("scaffold") != Some(&false.into())
        };
        let kinds = kinds.filter(|kind| *kind != "placeholders").filter(made);
        let kinds: Vec<_> = kinds.collect();
        assert!(kinds.len() > 20, "{kinds:?}");
        let templates = checkout().join("usr/share/mios/templates");
        let mut unread = Vec::new();
        for kind in kinds {
            let dir = plant(&[(SSOT, "# AI-hint: ssot\n", 0o644)]);
            let new = |more: &[&str]| {
                let args = [&[kind.as_str(), "gen-probe"], more].concat();
                let args: Vec<String> = args.into_iter().map(String::from).collect();
                let new = crate::port::mios_new::scaffold;
                new(&args, &config, dir.path(), &templates, "2026-01-02").unwrap()
            };
            assert_eq!(new(&[]), 0, "{kind}");
            if kind == "drift-check" {
                // It prints its scaffold, which is a part of a script and not a file to check.
                let out = dir.path().join("part");
                assert_eq!(new(&["--out", out.to_str().unwrap()]), 0);
                assert!(fs::read_to_string(out).unwrap().contains("AI-hint"));
                continue;
            }
            let (code, text) = ran(dir.path(), Some(&config), true);
            assert_eq!(code, 0, "{kind}: {text}");
            assert!(text.contains(" unconforming=0 "), "{kind}: {text}");
            if text.contains(" checked=1 ") {
                unread.push(kind);
            }
            let made = match kind.as_str() {
                "bash-tool" => "usr/libexec/mios/mios-gen-probe",
                "python-tool" => "usr/libexec/mios/mios-gen-probe.py",
                _ => continue,
            };
            let path = dir.path().join(made);
            let body = fs::read_to_string(&path).unwrap();
            let kept: Vec<_> = body.lines().filter(|l| !l.contains("AI-hint")).collect();
            assert!(kept.len() < body.lines().count(), "{kind}");
            fs::write(&path, kept.join("\n")).unwrap();
            let (code, text) = ran(dir.path(), Some(&config), true);
            assert_eq!(code, 1, "{kind}: {text}");
            assert!(text.contains(&format!("{made}: Missing AI-hint header")));
        }
        // The checker does not read files of these types; it read every other scaffold.
        assert_eq!(unread, ["pam", "typescript", "json-schema"]);
    }

    #[test]
    fn from_test_task_1913_scope_over_broad_templates() {
        let config = shipped();
        let types = templates(&config).unwrap();
        for (path, kind, want) in [
            ("usr/share/mios/schema/x.json", "json-schema", true),
            ("tools/a/b.ts", "typescript", true),
            ("tools/Install.ps1", "powershell", true),
            ("Get-Thing.ps1", "powershell", true),
            ("usr/share/mios/mios.toml", "toml-config", true),
            ("mios.toml", "toml-config", true),
            ("package.json", "json-schema", false),
            (".devloop/config.json", "json-schema", false),
            (".devcontainer/devcontainer.json", "json-schema", false),
            (".agents/plugins/x/plugin.json", "json-schema", false),
            ("docs/web/tsconfig.json", "json-schema", false),
            ("web/app/main.ts", "typescript", false),
            (".codex/agents/x.toml", "toml-config", false),
            ("docs/x/a.ps1", "powershell", false),
        ] {
            let of_kind = types.iter().find(|t| t.name == kind).unwrap();
            assert_eq!(of_kind.pattern.is_match(path), want, "{path}");
        }

        let globs = exclusions(&config).unwrap();
        for dir in "target dist node_modules web_dist __pycache__ .git vendor".split(' ') {
            assert!(globs.is_match(&format!("a/{dir}/b.toml")), "{dir}");
        }

        let any = "[templates.any]\nmatch = '^src/.*[.]toml$'\n[template_exclude]\n";
        let scoped = format!("{any}globs = {}", config["template_exclude"]["globs"]);
        let dir = plant(&[
            (SSOT, &scoped, 0o644),
            ("src/vendor/lib/x.toml", "a = 1\n", 0o644),
            ("src/vendorish/lib/x.toml", "a = 1\n", 0o644),
        ]);
        let (code, text) = ran(dir.path(), None, false);
        assert_eq!(code, 1);
        assert!(text.contains("unconforming=1 "), "{text}");
        assert!(text.contains("src/vendorish/lib/x.toml: Missing AI-hint header"));

        let refused = "[template_exclude].globs must be a list of non-empty strings";
        for (globs, code, want) in [
            ("globs = \"target/\"", 1, refused),
            ("globs = [\"\"]", 1, refused),
            ("globs = [3]", 1, refused),
            ("", 0, " unconforming=0 "),
        ] {
            let dir = plant(&[
                (SSOT, &format!("{any}{globs}"), 0o644),
                ("src/a.toml", "# AI-hint: sample\na = 1\n", 0o644),
            ]);
            let (got, text) = ran(dir.path(), None, false);
            assert_eq!(got, code, "{globs}: {text}");
            assert!(text.contains(want), "{globs}: {text}");
        }
    }

    #[test]
    fn from_test_task_1919_enforce_shebang_lf_only() {
        let config = shipped();
        for (body, mode, want) in [
            (SCRIPT.to_owned(), 0o755, None),
            (SCRIPT.replace('\n', "\r\n"), 0o755, Some("LF-only")),
            (
                SCRIPT.split_once('\n').unwrap().1.to_owned(),
                0o755,
                Some("Missing first-line shebang"),
            ),
            (SCRIPT.to_owned(), 0o644, Some("Missing executable bit")),
        ] {
            let dir = plant(&[(TOOL, &body, mode)]);
            let (code, text) = ran(dir.path(), Some(&config), true);
            assert_eq!(code, i32::from(want.is_some()), "{text}");
            assert!(text.contains(want.unwrap_or(" unconforming=0 ")), "{text}");
        }
    }

    #[test]
    fn from_test_template_conform_sparse_bound() {
        let script = "#!/bin/bash\n# AI-hint: Conforming automation script\necho ok\n";
        let dir = plant(&[
            ("automation/test-script.sh", script, 0o644),
            ("var/log/sparse_4gib.bin", "", 0o644),
        ]);
        let sparse = fs::File::options()
            .write(true)
            .open(dir.path().join("var/log/sparse_4gib.bin"));
        sparse.unwrap().set_len(4 << 30).unwrap();
        let small = "[templates.bash]\nmatch = '^automation/.*[.]sh$'\n";
        let start = std::time::Instant::now();
        let (code, text) = ran(dir.path(), Some(&small.parse().unwrap()), true);
        let took = start.elapsed();
        assert!(took.as_secs_f32() < 2.0, "{took:?}");
        assert_eq!(code, 0, "{text}");
        assert!(text.contains("checked=1 "), "{text}");

        let config = shipped();
        assert_eq!(ran(dir.path(), Some(&config), true).0, 0);
        let bad = "#!/bin/bash\necho missing header\n";
        let dir = plant(&[("automation/unconforming.sh", bad, 0o644)]);
        let (code, text) = ran(dir.path(), Some(&config), true);
        assert_eq!(code, 1);
        assert!(text.contains("automation/unconforming.sh: Missing AI-hint header"));
    }

    #[test]
    fn from_test_conformance_golden() {
        let config = shipped();
        for (files, strict, code, want, absent) in [
            (
                &[(TOOL, SCRIPT, 0o755)][..],
                true,
                0,
                " unconforming=0 ",
                "FAIL",
            ),
            (
                &[(TOOL, "#!/usr/bin/env python3\n", 0o755)],
                true,
                1,
                "Missing AI-hint header",
                "Missing exec",
            ),
            (&[], true, 1, "FAIL: no files to check", "[conformance]"),
            (&[], false, 0, "Warning: mios-ai-tag", "[conformance]"),
        ] {
            let dir = plant(files);
            // With git, the walk lists tracked files; an untracked one is not checked.
            if files.is_empty() {
                fs::write(dir.path().join("untracked.sh"), "x").unwrap();
                let mut git = Command::new("git");
                let made = git.args(["init", "-q"]).arg(dir.path()).status();
                assert!(made.unwrap().success());
            }
            let (got, text) = ran(dir.path(), Some(&config), strict);
            assert_eq!(got, code, "{text}");
            assert!(text.contains(want) && !text.contains(absent), "{text}");
        }
    }
}
