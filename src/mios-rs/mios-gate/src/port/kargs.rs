// AI-hint: Validates bootc kargs.d TOML drop-ins (allowed keys, value types, known architectures) with text, annotation or JSON output.
use super::support::{repr, text};
use serde_json::json;
use std::path::{Path, PathBuf};
use toml::Value;

pub const CHECKS: &[super::Named] = &[];
pub const TOOLS: &[super::Tool] = &[("validate-kargs.py", validate_kargs)];

const USAGE: &str = "usage: validate-kargs.py [-h] [--github] [--json] [paths ...]";
const DEFAULT_DIRS: [&str; 2] = ["kargs.d", "usr/lib/bootc/kargs.d"];
/// Rust `target_arch` values, which is what bootc matches against.
const KNOWN_ARCHS: [&str; 6] = ["aarch64", "arm", "ppc64le", "riscv64", "s390x", "x86_64"];

struct Issue {
    line: Option<usize>,
    error: bool,
    msg: String,
}

fn issue(error: bool, msg: String) -> Issue {
    let line = None;
    Issue { line, error, msg }
}

fn python_type(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "str",
        Value::Integer(_) => "int",
        Value::Float(_) => "float",
        Value::Boolean(_) => "bool",
        Value::Array(_) => "list",
        Value::Table(_) => "dict",
        Value::Datetime(d) => match (d.date, d.time) {
            (Some(_), Some(_)) => "datetime",
            (Some(_), None) => "date",
            _ => "time",
        },
    }
}

/// The line breaks of Python's `str.splitlines`, once `\r` has been folded into `\n`.
fn line_break(c: char) -> bool {
    matches!(
        c,
        '\n' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
    )
}

/// One line, as an annotation needs, ending in the position the way tomllib gives it.
fn parse_error(raw: &str, error: &toml::de::Error) -> String {
    let what = error.message().replace('\n', ", ");
    let Some(before) = error.span().and_then(|span| raw.get(..span.start)) else {
        return what;
    };
    let line = before.matches('\n').count() + 1;
    let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
    format!("{what} (at line {line}, column {column})")
}

fn issues_in(raw: &str) -> Vec<Issue> {
    let raw = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut found: Vec<Issue> = (1..)
        .zip(raw.split(line_break))
        .filter(|(_, line)| {
            // Python's `\s` also counts the unit separator.
            line.trim_start_matches(|c: char| c.is_whitespace() || c == '\x1f')
                .starts_with('[')
        })
        .map(|(n, _)| Issue {
            line: Some(n),
            error: true,
            msg: "[section] header found -- bootc forbids table headers in kargs.d".to_owned(),
        })
        .collect();
    // The toml crate skips a byte order mark, which TOML does not allow.
    let parsed = if raw.starts_with('\u{feff}') {
        Err("Invalid statement (at line 1, column 1)".to_owned())
    } else {
        raw.parse::<toml::Table>()
            .map_err(|e| parse_error(&raw, &e))
    };
    let data = match parsed {
        Ok(table) => Value::Table(table),
        Err(e) => {
            found.push(issue(true, format!("TOML parse error: {e}")));
            return found;
        }
    };
    for key in data.as_table().into_iter().flat_map(toml::Table::keys) {
        if key.to_lowercase().contains("delete") {
            found.push(issue(true, format!("'{key}' is an invalid parameter -- bootc has no delete mechanism in kargs.d drop-ins. Remove it.")));
        } else if key != "kargs" && key != "match-architectures" {
            found.push(issue(true, format!("Unknown top-level key '{key}'. Only 'kargs' and 'match-architectures' are allowed.")));
        }
    }
    match data.get("kargs") {
        None => found.push(issue(true, "Missing required 'kargs' key.".to_owned())),
        Some(Value::Array(kargs)) => {
            for (i, entry) in kargs.iter().enumerate() {
                match entry.as_str() {
                    None => found.push(issue(
                        true,
                        format!("kargs[{i}] is {}, expected string.", python_type(entry)),
                    )),
                    Some(arg) if arg.contains(' ') && !arg.starts_with("console=") => {
                        found.push(issue(false, format!("kargs[{i}] '{arg}' contains a space. Each kernel argument should be its own list entry.")));
                    }
                    Some(_) => {}
                }
            }
        }
        Some(other) => found.push(issue(
            true,
            format!("'kargs' must be a list, got {}.", python_type(other)),
        )),
    }
    match data.get("match-architectures") {
        None => {}
        Some(Value::Array(archs)) => {
            for arch in archs {
                match arch.as_str() {
                    None => found.push(issue(
                        true,
                        format!("match-architectures entry {} is not a string.", repr(arch)),
                    )),
                    Some(name) if !KNOWN_ARCHS.contains(&name) => {
                        found.push(issue(false, format!("match-architectures: '{name}' is not a known Rust target_arch value ({}).", KNOWN_ARCHS.join(", "))));
                    }
                    Some(_) => {}
                }
            }
        }
        Some(other) => found.push(issue(
            true,
            format!(
                "'match-architectures' must be a list, got {}.",
                python_type(other)
            ),
        )),
    }
    found
}

fn emit(path: &Path, issue: &Issue, github: bool) {
    let (path, msg) = (path.display(), &issue.msg);
    if github {
        let level = if issue.error { "error" } else { "warning" };
        let line = issue.line.map_or(String::new(), |n| format!(",line={n}"));
        println!("::{level} file={path}{line}::{msg}");
    } else {
        let level = if issue.error { "ERROR" } else { "WARN " };
        let line = issue.line.map_or(String::new(), |n| format!(":{n}"));
        println!("  {level}  {path}{line}: {msg}");
    }
}

/// The `*.toml` entries of `dir`, sorted; a directory that cannot be listed is an error.
fn drop_ins(dir: &Path) -> Result<Vec<PathBuf>, String> {
    let fail = |e| format!("{}: {e}", dir.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(fail)? {
        let entry = entry.map_err(fail)?;
        if entry.file_name().to_string_lossy().ends_with(".toml") {
            found.push(entry.path());
        }
    }
    found.sort();
    Ok(found)
}

/// The files to validate. Naming nothing that can be examined is an error; an empty directory is not.
fn candidates(root: &Path, paths: &[&String]) -> Result<Vec<PathBuf>, String> {
    let named: Vec<PathBuf> = if paths.is_empty() {
        let dirs = DEFAULT_DIRS.iter().map(|d| root.join(d));
        dirs.filter(|d| d.is_dir()).collect()
    } else {
        paths.iter().map(PathBuf::from).collect()
    };
    let mut files = Vec::new();
    let mut examined = false;
    for path in named {
        if path.is_dir() {
            files.extend(drop_ins(&path)?);
            examined = true;
        } else if path.extension().is_some_and(|e| e == "toml") {
            files.push(path);
            examined = true;
        } else if !path.exists() {
            return Err(format!("{}: no such file or directory", path.display()));
        }
    }
    if examined {
        Ok(files)
    } else {
        Err("no kargs.d directory or .toml file to validate".to_owned())
    }
}

fn run(root: &Path, paths: &[&String], github: bool, json_out: bool) -> Result<bool, String> {
    let files = candidates(root, paths)?;
    if files.is_empty() {
        eprintln!("No .toml files found to validate.");
        return Ok(true);
    }
    let mut results = Vec::new();
    let mut failed = 0;
    for path in &files {
        if !github && !json_out {
            println!("Checking {} ...", path.display());
        }
        let issues = issues_in(&text(path)?);
        for issue in &issues {
            emit(path, issue, github);
        }
        let ok = !issues.iter().any(|i| i.error);
        failed += usize::from(!ok);
        let issues: Vec<_> = issues
            .iter()
            .map(|i| {
                let level = if i.error { "error" } else { "warning" };
                json!({"line": i.line, "msg": i.msg, "level": level})
            })
            .collect();
        results.push(json!({"path": path.to_string_lossy(), "ok": ok, "issues": issues}));
    }
    let total = files.len();
    if json_out {
        let report = json!({"files": total, "pass": failed == 0, "results": results});
        println!("{report:#}");
    } else if !github {
        let tail = if failed == 0 {
            ".".to_owned()
        } else {
            format!(", {failed} failed")
        };
        println!("\n{}/{total} files passed{tail}", total - failed);
    }
    Ok(failed == 0)
}

fn validate_kargs(args: &[String]) -> i32 {
    let (mut github, mut json_out, mut paths) = (false, false, Vec::new());
    for arg in args {
        match arg.as_str() {
            "--github" => github = true,
            "--json" => json_out = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            other if other.starts_with('-') => {
                eprintln!("{USAGE}\nvalidate-kargs.py: error: unrecognized arguments: {other}");
                return 2;
            }
            _ => paths.push(arg),
        }
    }
    let root = std::env::var_os("MIOS_DRIFT_ROOT").map_or_else(|| ".".into(), PathBuf::from);
    match run(&root, &paths, github, json_out) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(why) => {
            eprintln!("validate-kargs.py: cannot run: {why}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(body: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(DEFAULT_DIRS[1]);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("10-a.toml"), body).unwrap();
        tmp
    }

    #[test]
    fn a_valid_tree_is_clean_and_a_space_only_warns() {
        let good =
            tree("kargs = [\"quiet\", \"console=tty0 x\", \"a b\"]\nmatch-architectures = [\"x86_64\", \"mips\"]\n");
        assert_eq!(run(good.path(), &[], false, false), Ok(true));
        let raw = text(&good.path().join(DEFAULT_DIRS[1]).join("10-a.toml")).unwrap();
        let found: Vec<_> = issues_in(&raw).into_iter().map(|i| i.msg).collect();
        assert_eq!(
            found,
            [
                "kargs[2] 'a b' contains a space. Each kernel argument should be its own list entry.",
                "match-architectures: 'mips' is not a known Rust target_arch value (aarch64, arm, ppc64le, riscv64, s390x, x86_64).",
            ]
        );
    }

    #[test]
    fn a_broken_drop_in_fails_with_every_finding() {
        let raw = "Delete = 1\nkargs = [1]\nmatch-architectures = [true]\n[extra]\n";
        assert_eq!(run(tree(raw).path(), &[], false, false), Ok(false));
        let found: Vec<_> = issues_in(raw)
            .into_iter()
            .map(|i| (i.line, i.msg))
            .collect();
        let expected = [
            (Some(4), "[section] header found -- bootc forbids table headers in kargs.d"),
            (None, "'Delete' is an invalid parameter -- bootc has no delete mechanism in kargs.d drop-ins. Remove it."),
            (None, "Unknown top-level key 'extra'. Only 'kargs' and 'match-architectures' are allowed."),
            (None, "kargs[0] is int, expected string."),
            (None, "match-architectures entry True is not a string."),
        ];
        assert_eq!(found, expected.map(|(n, m)| (n, m.to_owned())));
        let broken = issues_in("kargs = []\nkargs = []\n");
        assert_eq!(broken.len(), 1);
        assert!(broken[0].error && broken[0].msg.starts_with("TOML parse error: "));
        assert!(broken[0].msg.ends_with("(at line 2, column 1)"));
    }

    #[test]
    fn a_wrong_shape_is_an_error() {
        for (raw, wanted) in [
            ("", "Missing required 'kargs' key."),
            ("kargs = \"a\"", "'kargs' must be a list, got str."),
            (
                "kargs = []\nmatch-architectures = 1",
                "'match-architectures' must be a list, got int.",
            ),
            (
                "\u{feff}kargs = []",
                "TOML parse error: Invalid statement (at line 1, column 1)",
            ),
        ] {
            let found = issues_in(raw);
            assert_eq!(found.len(), 1, "{raw}");
            assert!(found[0].error);
            assert_eq!(found[0].msg, wanted);
        }
        assert_eq!(issues_in("kargs = []\n\x1f[x")[0].line, Some(2));
    }

    #[test]
    fn a_missing_subject_is_not_clean_but_an_empty_directory_is() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(run(tmp.path(), &[], false, false).is_err());
        let gone = tmp.path().join("gone").to_string_lossy().into_owned();
        assert!(run(tmp.path(), &[&gone], false, false).is_err());
        let empty = tmp.path().to_string_lossy().into_owned();
        assert_eq!(run(tmp.path(), &[&empty], false, false), Ok(true));
    }
}
