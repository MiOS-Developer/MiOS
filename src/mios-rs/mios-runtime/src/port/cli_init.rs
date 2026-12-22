// AI-hint: Library for the `mios` command line: prints facts as JSON, YAML or a table, and finds and runs its plugins.
// AI-related: usr/lib/mios/cli/__init__.py, usr/lib/mios/cli/formatter.py, usr/lib/mios/cli/plugin_loader.py, usr/bin/mios
use crate::support::{float_repr, Json};
use std::{
    io::{IsTerminal, Read},
    os::unix::{ffi::OsStrExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Command,
    sync::LazyLock,
};

/// Only the front end calls this, so there is no program of its own.
pub const TOOLS: &[crate::Tool] = &[];

fn dict(rows: &[(&str, Json)]) -> Json {
    Json::Dict(rows.iter().map(|(k, v)| ((*k).into(), v.clone())).collect())
}

fn uname() -> [String; 4] {
    // SAFETY: utsname is plain character arrays, which uname fills with NUL-terminated text.
    let name = unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        libc::uname(&mut name);
        name
    };
    [name.sysname, name.nodename, name.release, name.machine].map(|field| {
        let bytes: Vec<u8> = field.iter().map(|c| *c as u8).collect();
        String::from_utf8_lossy(bytes.split(|b| *b == 0).next().unwrap_or_default()).into_owned()
    })
}

/// What `mios version|health|info` prints, and what `mios status` prints when its probe fails.
/// Apart from the uname fields these are fixed texts, not measurements.
pub fn facts(verb: &str) -> Option<Json> {
    let s = |text: &str| Json::Str(text.into());
    let [system, node, release, machine] = uname().map(Json::Str);
    Some(match verb {
        "status" => dict(&[
            ("os", s("MiOS")),
            ("version", s("0.3.0")),
            ("kernel", release),
            ("arch", machine),
            ("status", s("active")),
            (
                "services",
                dict(&[
                    ("agent_pipe", s("healthy")),
                    ("hermes", s("healthy")),
                    ("llm_light", s("active")),
                    ("pgvector", s("connected")),
                ]),
            ),
        ]),
        "version" => dict(&[
            ("product", s("MiOS Agentic Workstation")),
            ("version", s("0.3.0")),
            ("release", s("Fedora 43 (Rawhide/bootc)")),
            ("law_conformance", Json::Int(16)),
        ]),
        "health" => dict(&[
            ("status", s("healthy")),
            ("checks_passed", Json::Int(12)),
            ("checks_failed", Json::Int(0)),
            ("immutable_root", Json::Bool(true)),
            (
                "security_layers",
                Json::List(["SELinux", "TPM2", "Cosign", "eBPF-TC"].map(s).to_vec()),
            ),
        ]),
        "info" => dict(&[
            ("os", s("MiOS")),
            ("version", s("0.3.0")),
            ("system", system),
            ("node", node),
            ("release", release),
            ("machine", machine),
        ]),
        _ => return None,
    })
}

/// `data` as json, yaml, table or text; without one of those, a table on a terminal and JSON elsewhere.
pub fn format(data: &Json, force: Option<&str>, title: &str) -> String {
    let tty = std::io::stdout().is_terminal();
    match force.map(str::to_lowercase).as_deref() {
        Some("json") => data.pretty(2, false, true),
        Some("yaml") => {
            let mut out = String::new();
            yaml(&mut out, data, 0);
            out.trim_start_matches([' ', '\n']).to_owned() + "\n"
        }
        Some("table" | "text") => human(data, title, tty),
        _ if tty => human(data, title, tty),
        _ => data.pretty(2, false, true),
    }
}

/// Write `value` after a `key:` or `-` at `indent`, starting with its own separator.
fn yaml(out: &mut String, value: &Json, indent: usize) {
    match value {
        Json::Dict(rows) if !rows.is_empty() => {
            for (key, value) in rows {
                out.push_str(&format!("\n{:indent$}{}:", "", yaml_text(key)));
                // A list sits level with its key.
                let deeper = if matches!(value, Json::List(_)) { 0 } else { 2 };
                yaml(out, value, indent + deeper);
            }
        }
        Json::List(rows) if !rows.is_empty() => {
            for value in rows {
                out.push_str(&format!("\n{:indent$}-", ""));
                let mut item = String::new();
                yaml(&mut item, value, indent + 2);
                // A nested block starts on the dash's own line.
                out.push(' ');
                out.push_str(item.trim_start_matches([' ', '\n']));
            }
        }
        Json::Str(text) => out.push_str(&format!(" {}", yaml_text(text))),
        // YAML 1.1 reads a number with an exponent only when it has a point.
        Json::Float(number) => {
            let text = float_repr(*number);
            let point = if text.contains('.') { "e" } else { ".0e" };
            out.push_str(&format!(" {}", text.replace('e', point)));
        }
        other => out.push_str(&format!(" {}", other.dumps(false, true))),
    }
}

/// Text that YAML would read as something other than this same plain string.
static NOT_PLAIN: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"^$|^ | $|^[#,\[\]{}&*!|>'%@`\x22]|^[-?:]( |$)|: |:$| #|^---|^\.\.\.",
        r"|^(?i:yes|no|on|off|true|false|null|~|=|<<)$",
        r"|^[-+]?(0b[01_]+|0x[0-9a-fA-F_]+|[0-9][0-9_]*(:[0-9]+)*(\.[0-9_]*)?([eE][-+]?[0-9]+)?",
        r"|\.[0-9][0-9_]*([eE][-+]?[0-9]+)?|\.(?i:inf|nan))$|^[0-9]{4}-[0-9]{1,2}-[0-9]{1,2}([Tt ].*)?$",
    ))
    .ok()
});

fn yaml_text(text: &str) -> String {
    if text.chars().all(|c| (' '..='~').contains(&c)) {
        return match &*NOT_PLAIN {
            Some(quoted) if !quoted.is_match(text) => text.into(),
            _ => format!("'{}'", text.replace('\'', "''")),
        };
    }
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            ' '..='~' => out.push(c),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x100 => out.push_str(&format!("\\x{:02X}", c as u32)),
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push_str(&format!("\\U{:08X}", c as u32)),
        }
    }
    out + "\""
}

/// A cell: containers as JSON, the rest as Python's str().
fn cell(value: &Json) -> String {
    match value {
        // These would move the cursor out of the cell.
        Json::Str(text) => text
            .replace('\t', " ")
            .replace(['\x07', '\x08', '\x0b', '\x0c', '\r'], ""),
        Json::Null => "None".into(),
        Json::Bool(true) => "True".into(),
        Json::Bool(false) => "False".into(),
        other => other.dumps(false, true),
    }
}

fn human(data: &Json, title: &str, tty: bool) -> String {
    let env = |name: &str| std::env::var(name).unwrap_or_default();
    let dumb = tty && matches!(env("TERM").to_lowercase().as_str(), "dumb" | "unknown");
    let width = if dumb { 80 } else { columns() };
    let (heads, key_style, rows) = match data {
        Json::Dict(rows) => (
            ["Property", "Value"],
            "1",
            rows.iter()
                .map(|(k, v)| [cell(&Json::Str(k.clone())), cell(v)])
                .collect(),
        ),
        Json::List(rows) => (
            ["#", "Item"],
            "2",
            (1..)
                .zip(rows)
                .map(|(n, v)| [n.to_string(), cell(v)])
                .collect(),
        ),
        other => return cell(other),
    };
    let head_style = if env("NO_COLOR").is_empty() {
        "1;36"
    } else {
        "1"
    };
    let styles = (tty && !dumb).then_some([head_style, key_style]);
    table(title, heads, rows, width, styles)
}

fn columns() -> usize {
    let asked = std::env::var("COLUMNS").ok().and_then(|n| n.parse().ok());
    asked
        .into_iter()
        .chain((0..3).filter_map(|fd| {
            // SAFETY: TIOCGWINSZ writes one winsize, which outlives the call.
            unsafe {
                let mut size: libc::winsize = std::mem::zeroed();
                (libc::ioctl(fd, libc::TIOCGWINSZ, &mut size) == 0).then_some(size.ws_col.into())
            }
        }))
        .find(|n| *n > 0)
        .unwrap_or(80)
}

/// Two columns narrowed to `width`, the wider one first; `styles` colours the header and first column.
fn table(
    title: &str,
    heads: [&str; 2],
    rows: Vec<[String; 2]>,
    width: usize,
    styles: Option<[&str; 2]>,
) -> String {
    let mut wide = [0, 1].map(|column| {
        let cells = rows.iter().flat_map(|row| row[column].lines());
        let longest = cells.chain([heads[column]]).map(|t| t.chars().count());
        (longest.max().unwrap_or(0) + 2).min(width.saturating_sub(3))
    });
    let excess = (wide[0] + wide[1]).saturating_sub(width.saturating_sub(3));
    let uneven = excess.min(wide[0].abs_diff(wide[1]));
    wide[usize::from(wide[1] > wide[0])] -= uneven;
    let rest = excess - uneven;
    let first = rest / 2 + usize::from(rest % 4 == 3);
    wide = [(wide[0], first), (wide[1], rest - first)].map(|(w, cut)| w.saturating_sub(cut).max(3));

    let paint = |style: &str, text: String| match styles {
        Some(_) if !style.is_empty() => format!("\x1b[{style}m{text}\x1b[0m"),
        _ => text,
    };
    let total = wide[0] + wide[1] + 3;
    let mut out: Vec<String> = wrap(title, total)
        .iter()
        .map(|line| paint("3", format!("{line:^total$}")))
        .collect();
    let rule = |left: &str, fill: &str, middle: &str, right: &str| {
        let [a, b] = wide.map(|w| fill.repeat(w));
        format!("{left}{a}{middle}{b}{right}")
    };
    let row = |out: &mut Vec<String>, texts: [&str; 2], bar: &str, style: [&str; 2]| {
        let [a, b] = [0, 1].map(|i| wrap(texts[i], wide[i] - 2));
        for line in 0..a.len().max(b.len()) {
            let [a, b] = [(&a, 0), (&b, 1)].map(|(lines, i)| {
                let text = lines.get(line).map_or("", String::as_str);
                paint(style[i], format!(" {text:<0$} ", wide[i] - 2))
            });
            out.push(format!("{bar}{a}{bar}{b}{bar}"));
        }
    };
    let [head, key] = styles.unwrap_or_default();
    out.push(rule("┏", "━", "┳", "┓"));
    row(&mut out, heads, "┃", [head, head]);
    out.push(rule("┡", "━", "╇", "┩"));
    for [name, value] in &rows {
        row(&mut out, [name, value], "│", [key, ""]);
    }
    out.push(rule("└", "─", "┴", "┘"));
    out.join("\n")
}

/// Break at spaces; a word longer than the line ends in an ellipsis.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        // A run of spaces belongs to the word before it.
        let after_space = |(at, c): (usize, char)| c != ' ' && paragraph[..at].ends_with(' ');
        let starts = paragraph.char_indices().filter(|c| after_space(*c));
        let ends = starts.map(|c| c.0).chain([paragraph.len()]);
        let mut from = 0;
        for to in ends.filter(|to| !paragraph[..*to].trim_start().is_empty()) {
            let word = &paragraph[std::mem::replace(&mut from, to)..to];
            if !line.is_empty() && line.chars().count() + word.trim_end().chars().count() > width {
                lines.push(std::mem::take(&mut line));
            }
            line.push_str(word);
        }
        lines.push(line);
    }
    for line in &mut lines {
        line.truncate(line.trim_end().len());
        if line.chars().count() > width {
            *line = line.chars().take(width - 1).chain(['…']).collect();
        }
    }
    lines
}

pub struct Plugin {
    pub name: String,
    pub path: PathBuf,
    pub description: String,
}

/// Every plugin, in directory then name order; the first directory to hold a name wins.
pub fn plugins() -> std::io::Result<Vec<Plugin>> {
    let root = ["MIOS_DRIFT_ROOT", "MIOS_ROOT"]
        .iter()
        .filter_map(std::env::var_os)
        .find(|root| !root.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let program = std::env::current_exe().ok()?;
            let holds_mios = |dir: &&Path| dir.join("usr/libexec/mios").is_dir();
            program
                .ancestors()
                .skip(1)
                .find(holds_mios)
                .map(Path::to_owned)
        });
    let dirs: Vec<PathBuf> = root
        .into_iter()
        .chain([PathBuf::from("/")])
        .flat_map(|root| ["usr/libexec/mios/plugins", "var/lib/mios/plugins"].map(|d| root.join(d)))
        .collect();
    discover(&dirs)
}

fn discover(dirs: &[PathBuf]) -> std::io::Result<Vec<Plugin>> {
    let mut found: Vec<Plugin> = Vec::new();
    for dir in dirs.iter().filter(|dir| dir.is_dir()) {
        let mut paths = std::fs::read_dir(dir)?
            .map(|entry| entry.map(|entry| entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        paths.sort();
        for path in paths {
            let file = path.file_name().unwrap_or_default().to_string_lossy();
            let name = file.strip_suffix(".py").unwrap_or(&file);
            let name = name.strip_prefix("mios-").unwrap_or(name).to_owned();
            if file.starts_with('.') || !path.is_file() || found.iter().any(|p| p.name == name) {
                continue;
            }
            found.push(Plugin {
                name,
                description: description(&path, file.ends_with(".py")),
                path,
            });
        }
    }
    Ok(found)
}

fn head(path: &Path, limit: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(limit).read_to_end(&mut bytes);
    }
    bytes
}

fn description(path: &Path, python: bool) -> String {
    let head = head(path, 64 << 10);
    let text: String = head.utf8_chunks().map(|chunk| chunk.valid()).collect();
    text.lines()
        .take(25)
        .map(str::trim)
        .find_map(|line| {
            let marked = line
                .strip_prefix("# AI-hint:")
                .or_else(|| line.strip_prefix("# Description:"));
            let doc = python && (line.starts_with("\"\"\"") || line.starts_with("'''"));
            marked.map(str::trim).or_else(|| {
                doc.then(|| line.trim_matches(['"', '\'']))
                    .filter(|text| !text.is_empty())
            })
        })
        .unwrap_or("external plugin subcommand")
        .to_owned()
}

/// Run a plugin on this terminal; its exit code, or minus the signal that ended it. Err when none can be listed.
pub fn run_plugin(name: &str, args: &[String]) -> std::io::Result<i32> {
    Ok(execute(&plugins()?, name, args))
}

fn execute(plugins: &[Plugin], name: &str, args: &[String]) -> i32 {
    let Some(Plugin { path, .. }) = plugins.iter().find(|plugin| plugin.name == name) else {
        eprintln!("mios: unknown plugin '{name}'");
        return 127;
    };
    let runnable = std::ffi::CString::new(path.as_os_str().as_bytes())
        // SAFETY: access reads the NUL-terminated path, which outlives the call.
        .is_ok_and(|path| unsafe { libc::access(path.as_ptr(), libc::X_OK) } == 0);
    // A ported plugin keeps its .py name but is a program, and picks its tool from the name it is run by.
    let python = path.extension().is_some_and(|e| e == "py") && head(path, 4) != b"\x7fELF";
    let mut command = if python || !runnable {
        let mut python = Command::new("python3");
        python.arg(path);
        python
    } else {
        Command::new(path)
    };
    match command.args(args).status() {
        Ok(status) => status
            .code()
            .unwrap_or_else(|| -status.signal().unwrap_or(0)),
        Err(error) => {
            eprintln!("mios plugin '{name}' error: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn health(width: usize, styles: Option<[&str; 2]>) -> Vec<String> {
        let Some(Json::Dict(rows)) = facts("health") else {
            panic!("health facts")
        };
        let rows = rows.iter().map(|(k, v)| [k.clone(), cell(v)]).collect();
        table(
            "MiOS System Health",
            ["Property", "Value"],
            rows,
            width,
            styles,
        )
        .lines()
        .map(str::to_owned)
        .collect()
    }

    #[test]
    fn a_narrow_table_wraps_and_shortens_like_the_python() {
        let expected = "      MiOS System Health      
┏━━━━━━━━━━━━━┳━━━━━━━━━━━━━━┓
┃ Property    ┃ Value        ┃
┡━━━━━━━━━━━━━╇━━━━━━━━━━━━━━┩
│ status      │ healthy      │
│ checks_pas… │ 12           │
│ checks_fai… │ 0            │
│ immutable_… │ True         │
│ security_l… │ [\"SELinux\",  │
│             │ \"TPM2\",      │
│             │ \"Cosign\",    │
│             │ \"eBPF-TC\"]   │
└─────────────┴──────────────┘";
        assert_eq!(health(30, None), expected.lines().collect::<Vec<_>>());
        assert_eq!(
            health(80, None)[8],
            r#"│ security_layers │ ["SELinux", "TPM2", "Cosign", "eBPF-TC"] │"#
        );
        assert_eq!(
            health(80, Some(["1;36", "1"]))[4],
            "│\x1b[1m status          \x1b[0m│ healthy                                  │"
        );
        assert!(!health(1, None).is_empty());
        // Both columns are cut to the line before the longer one gives way.
        let rows = vec![["k".repeat(22), "v  ".repeat(20)]];
        let table = table("", ["Property", "Value"], rows, 20, None);
        assert_eq!(table.lines().nth(1), Some("┏━━━━━━━━━┳━━━━━━━━┓"));
        assert_eq!(wrap("ab   cd e", 4), ["ab", "cd e"]);
        assert_eq!(wrap("  ab c", 4), ["  ab", "c"]);
    }

    #[test]
    fn yaml_matches_the_python() {
        let data = Json::parse(
            r#"{"ts":1797894459.848941,"big":1e20,"n":null,"b":true,"gpu":[],"m":{},
            "disk":[{"mount":"/","pct":"40%"},{"a":[1,[2,"x"]]}],"k":{"d":{"e":"unknown"}},
            "s":["","No","1","0x1F","12:30:45","2026-12-21","- a","-a","a: b","a:","a #b","a#b","'x","x'y","tab\there","é","😀"],
            "yes":1}"#,
        )
        .unwrap();
        let expected = r#"ts: 1797894459.848941
big: 1.0e+20
n: null
b: true
gpu: []
m: {}
disk:
- mount: /
  pct: 40%
- a:
  - 1
  - - 2
    - x
k:
  d:
    e: unknown
s:
- ''
- 'No'
- '1'
- '0x1F'
- '12:30:45'
- '2026-12-21'
- '- a'
- -a
- 'a: b'
- 'a:'
- 'a #b'
- a#b
- '''x'
- x'y
- "tab\there"
- "\xE9"
- "\U0001F600"
'yes': 1
"#;
        assert_eq!(format(&data, Some("YAML"), ""), expected);
    }

    #[test]
    fn plugins_are_found_named_and_run() {
        let temp = tempfile::tempdir().unwrap();
        let put = |name: &str, text: &str, mode: u32| {
            let path = temp.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        put(
            "a/mios-x",
            "#!/bin/sh\n# Description: first \nexit $1\n",
            0o755,
        );
        put("a/.hidden", "", 0o755);
        std::fs::write(temp.path().join("a/latin"), b"# AI-hint: caf\xe9 bar\n").unwrap();
        put(
            "a/doc.py",
            "\"\"\"Doc line.\"\"\"\nimport sys\nsys.exit(4)\n",
            0o644,
        );
        put("a/dead", "#!/bin/sh\nkill -9 $$\n", 0o755);
        put("a/broken", "#!/no/such/interpreter\n", 0o755);
        put("b/x.py", "# AI-hint: shadowed\n", 0o755);
        std::os::unix::fs::symlink("/bin/true", temp.path().join("a/linked.py")).unwrap();
        let found =
            discover(&[temp.path().join("a"), temp.path().join("b"), "/none".into()]).unwrap();
        let seen: Vec<_> = found
            .iter()
            .map(|p| (p.name.as_str(), p.description.as_str()))
            .collect();
        let other = "external plugin subcommand";
        assert_eq!(
            seen,
            [
                ("broken", other),
                ("dead", other),
                ("doc", "Doc line."),
                ("latin", "caf bar"),
                ("linked", other),
                ("x", "first"),
            ]
        );
        let run = |name: &str| execute(&found, name, &["7".into()]);
        assert_eq!(
            ["x", "doc", "dead", "linked", "broken", "none"].map(run),
            [7, 4, -9, 0, 1, 127]
        );
    }
}
