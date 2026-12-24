// AI-hint: Shared helpers for the mios-gate checks ported from Python: check outcome, tree enumeration, SSOT reads and Python-compatible repr.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, tools/mios_tracked.py
use crate::Report;
use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

pub const SSOT: &str = "usr/share/mios/mios.toml";

/// Directories no filesystem walk enters.
pub const WALK_SKIP_DIRS: [&str; 14] = [
    ".git",
    ".worktrees",
    ".devloop",
    ".agents",
    ".work",
    ".artifacts",
    ".cargo",
    ".rustup",
    ".venv",
    ".tmp.driveupload",
    "__pycache__",
    "node_modules",
    "target",
    "vendored",
];

/// What a check is asked to look at: the tree, and any operands after the check's name.
pub struct Ctx {
    pub root: PathBuf,
    pub args: Vec<String>,
}

/// One check's outcome: clean exactly when nothing was found and it could run.
#[derive(Default, Debug)]
pub struct Check {
    pub findings: Vec<String>,
    /// Lines worth showing on a clean run besides the summary (skips, warnings).
    pub notes: Vec<String>,
    pub summary: String,
    pub cannot_run: Option<String>,
}

impl Check {
    /// Clean when `findings` is empty, else a failure listing them.
    pub fn of(findings: Vec<String>, summary: impl Into<String>) -> Check {
        Check {
            findings,
            summary: summary.into(),
            ..Check::default()
        }
    }
    pub fn pass(summary: impl Into<String>) -> Check {
        Check::of(Vec::new(), summary)
    }
    pub fn cannot_run(why: impl Into<String>) -> Check {
        Check {
            cannot_run: Some(why.into()),
            ..Check::default()
        }
    }
    pub fn report(self, name: &str) -> Report {
        let mut lines = self.notes;
        lines.push(self.summary);
        Report {
            check: name.to_owned(),
            ok: self.findings.is_empty() && self.cannot_run.is_none(),
            could_not_run: self.cannot_run,
            summary: lines.join("\n"),
            findings: self.findings,
        }
    }
}

/// A file as text; the error names the path.
pub fn text(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map_err(|e| format!("{}: {e}", path.display()))
        .and_then(|b| String::from_utf8(b).map_err(|e| format!("{}: {e}", path.display())))
}

/// `open(path, errors="replace").read()`.
pub fn text_lossy(path: &Path) -> io::Result<String> {
    std::fs::read(path).map(|b| String::from_utf8_lossy(&b).into_owned())
}

/// A TOML file; a leading byte-order mark is an error here, as tomllib treats it.
pub fn toml_file(path: &Path) -> Result<toml::Value, String> {
    let body = text(path)?;
    if body.starts_with('\u{feff}') {
        return Err(format!("{}: starts with a byte-order mark", path.display()));
    }
    body.parse::<toml::Table>()
        .map(toml::Value::Table)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The vendor mios.toml of the tree under test, unmerged.
pub fn ssot(root: &Path) -> Result<toml::Value, String> {
    toml_file(&root.join(SSOT))
}

/// `a.b.c` in `value`.
pub fn at<'a>(value: &'a toml::Value, dotted: &str) -> Option<&'a toml::Value> {
    dotted.split('.').try_fold(value, |v, k| v.get(k))
}

/// The strings of the array at `dotted`; empty when absent.
pub fn strings(value: &toml::Value, dotted: &str) -> Vec<String> {
    let list = at(value, dotted).and_then(toml::Value::as_array);
    list.into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// Tracked paths under `root`; a git error or an empty listing is an error, never a clean scan.
pub fn tracked(root: &Path, pathspec: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "--"])
        .args(pathspec)
        .output()
        .map_err(|e| format!("git could not be run in {}: {e}", root.display()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "git ls-files failed in {} (exit {}): {}",
            root.display(),
            out.status.code().unwrap_or(-1),
            if why.is_empty() { "no message" } else { &why }
        ));
    }
    let paths: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect();
    if paths.is_empty() {
        let spec = if pathspec.is_empty() {
            String::new()
        } else {
            format!(" for {}", pathspec.join(" "))
        };
        return Err(format!(
            "git ls-files listed no tracked file in {}{spec}, so nothing would be scanned and the result would be clean for the wrong reason",
            root.display()
        ));
    }
    Ok(paths)
}

/// Index mode of every tracked path.
pub fn tracked_modes(root: &Path) -> Result<BTreeMap<String, String>, String> {
    if root.join(".git").symlink_metadata().is_err() {
        return Err("tracked node root is not a Git checkout".into());
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--stage", "-z"])
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|e| format!("git cannot enumerate tracked node modes: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git cannot enumerate tracked node modes: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let listing =
        String::from_utf8(out.stdout).map_err(|e| format!("invalid tracked node metadata: {e}"))?;
    let mut modes = BTreeMap::new();
    for record in listing.split('\0').filter(|r| !r.is_empty()) {
        let parsed = record.split_once('\t').and_then(|(meta, path)| {
            let mut fields = meta.split_whitespace();
            let (mode, stage) = (fields.next()?, fields.nth(1)?);
            let known = ["100644", "100755", "120000", "160000"].contains(&mode);
            (stage == "0" && known).then(|| (path.to_owned(), mode.to_owned()))
        });
        let Some((path, mode)) = parsed else {
            return Err(
                "invalid tracked node metadata: unmerged or unsupported tracked node".into(),
            );
        };
        modes.insert(path, mode);
    }
    if modes.is_empty() {
        return Err("git listed no tracked nodes".into());
    }
    Ok(modes)
}

/// Whether `path` is a tool: a file of its own, or a link to miosd under a name that mios-runtime
/// answers to. The link dangles in a checkout, where miosd is not installed.
pub fn tool_present(root: &Path, path: &Path) -> bool {
    path.exists() || linked_to_miosd(root, path)
}

pub fn linked_to_miosd(root: &Path, path: &Path) -> bool {
    let to_miosd = std::fs::read_link(path).is_ok_and(|to| to.ends_with("bin/miosd"));
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Ok(row) = regex::Regex::new(&format!(
        r#"(?:\(\s*|const \w+: &str = )"{}"\s*[,;]"#,
        regex::escape(name)
    )) else {
        return false;
    };
    let tools = root.join("src/mios-rs/mios-runtime/src/port");
    to_miosd
        && std::fs::read_dir(tools).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                std::fs::read_to_string(e.path()).is_ok_and(|source| row.is_match(&source))
            })
        })
}

/// Whether a check's subject is there: Ok(false) when this tree never had it (skip), an error when
/// it is tracked but gone from the worktree.
pub fn present(root: &Path, path: &Path) -> Result<bool, String> {
    if path.exists() {
        return Ok(true);
    }
    if !root.join(".git").exists() {
        return Ok(false);
    }
    let rel = under(path, root);
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "--", &rel])
        .output()
        .map_err(|e| {
            format!(
                "cannot tell whether {rel} is tracked: git could not be run in {}: {e}",
                root.display()
            )
        })?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        return Err(format!(
            "cannot tell whether {rel} is tracked: git ls-files exit {}: {}",
            out.status.code().unwrap_or(-1),
            if why.is_empty() { "no message" } else { &why }
        ));
    }
    if out.stdout.iter().all(u8::is_ascii_whitespace) {
        return Ok(false);
    }
    Err(format!(
        "{rel} is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass"
    ))
}

/// Options of `walk`; `Walk::default()` is the usual walk.
#[derive(Default, Clone, Copy)]
pub struct Walk<'a> {
    pub extra_skip: &'a [&'a str],
    pub skip_dotfiles: bool,
}

/// Every file below `start` in sorted top-down order, not entering WALK_SKIP_DIRS, nested git
/// repositories or symlinked directories. Unreadable directories are passed over.
pub fn walk(start: &Path, how: Walk) -> Vec<PathBuf> {
    fn go(dir: &Path, top: bool, how: Walk, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(std::fs::DirEntry::file_name);
        if !top && entries.iter().any(|e| e.file_name() == ".git") {
            return;
        }
        let mut dirs = Vec::new();
        for entry in entries {
            let path = entry.path();
            // A link to a directory is a directory to os.walk, which then does not follow it.
            if !path.is_dir() {
                out.push(path);
            } else if !path.is_symlink() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let skip = WALK_SKIP_DIRS.contains(&&*name)
                    || how.extra_skip.contains(&&*name)
                    || (how.skip_dotfiles && name.starts_with('.'));
                if !skip {
                    dirs.push(path);
                }
            }
        }
        for sub in dirs {
            go(&sub, false, how, out);
        }
    }
    let mut out = Vec::new();
    go(start, true, how, &mut out);
    out
}

/// `path` relative to `root` when it is inside, else as given.
pub fn under(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// Numeric `[ports]` keys; stack_id is an offset, not a port.
pub fn port_keys(ssot: &toml::Value) -> std::collections::BTreeSet<String> {
    let ports = ssot.get("ports").and_then(toml::Value::as_table);
    ports
        .into_iter()
        .flatten()
        .filter(|(k, v)| (v.is_integer() || v.as_bool().is_some()) && k.as_str() != "stack_id")
        .map(|(k, _)| k.clone())
        .collect()
}

/// Python's `str.isprintable()` for one character other than the space.
fn printable(c: char) -> bool {
    static HIDDEN: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let hidden = HIDDEN.get_or_init(|| regex::Regex::new(r"[\p{C}\p{Z}]").ok());
    hidden
        .as_ref()
        .is_some_and(|h| !h.is_match(c.encode_utf8(&mut [0; 4])))
}

/// Python's `repr(str)`.
pub fn repr_str(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if !c.is_ascii() || c.is_ascii_control() => {
                let code = c as u32;
                match (printable(c), code) {
                    (true, _) => out.push(c),
                    (_, 0..=0xff) => out.push_str(&format!("\\x{code:02x}")),
                    (_, 0x100..=0xffff) => out.push_str(&format!("\\u{code:04x}")),
                    _ => out.push_str(&format!("\\U{code:08x}")),
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `repr()` of a list of strings.
pub fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    let items: Vec<_> = items.iter().map(|s| repr_str(s.as_ref())).collect();
    format!("[{}]", items.join(", "))
}

/// Python's `repr()` of what tomllib would have read.
pub fn repr(value: &toml::Value) -> String {
    match value {
        toml::Value::String(s) => repr_str(s),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => {
            let text = format!("{f:?}");
            text.replace("NaN", "nan")
        }
        toml::Value::Boolean(b) => if *b { "True" } else { "False" }.to_owned(),
        toml::Value::Datetime(d) => d.to_string(),
        toml::Value::Array(a) => {
            let items: Vec<_> = a.iter().map(repr).collect();
            format!("[{}]", items.join(", "))
        }
        toml::Value::Table(t) => {
            let items: Vec<_> = t
                .iter()
                .map(|(k, v)| format!("{}: {}", repr_str(k), repr(v)))
                .collect();
            format!("{{{}}}", items.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_walk_skips_nested_repositories_and_tool_directories() {
        let tmp = tempfile::tempdir().unwrap();
        for file in [
            "b.txt",
            "a/x.py",
            "a/target/y.py",
            "repo/.git/HEAD",
            "repo/z.py",
            ".git/HEAD",
        ] {
            let path = tmp.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let seen: Vec<_> = walk(tmp.path(), Walk::default())
            .iter()
            .map(|p| under(p, tmp.path()))
            .collect();
        assert_eq!(seen, ["b.txt", "a/x.py"]);
    }

    #[test]
    fn a_tree_without_git_is_an_error_to_enumerate_and_a_skip_for_presence() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(tracked_modes(tmp.path()).is_err());
        assert_eq!(present(tmp.path(), &tmp.path().join("gone")), Ok(false));
    }

    #[cfg(unix)]
    #[test]
    fn a_dangling_link_counts_only_for_a_name_miosd_answers_to() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, port) = (
            tmp.path().join("usr/libexec/mios"),
            tmp.path().join("src/mios-rs/mios-runtime/src/port"),
        );
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&port).unwrap();
        std::fs::write(port.join("a.rs"), "&[(\"known\", main)]").unwrap();
        std::fs::write(port.join("b.rs"), "const NAME: &str = \"named\";").unwrap();
        let there = |name: &str, to: &str| {
            let link = bin.join(name);
            std::os::unix::fs::symlink(to, &link).unwrap();
            tool_present(tmp.path(), &link)
        };
        assert!(there("known", "../../bin/miosd"));
        assert!(there("named", "../../bin/miosd"));
        assert!(!there("unknown", "../../bin/miosd"));
        std::fs::remove_file(bin.join("known")).unwrap();
        assert!(!there("known", "../../bin/other"));
        assert!(!tool_present(tmp.path(), &bin.join("absent")));
    }

    #[test]
    fn a_byte_order_mark_is_not_toml() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("x.toml");
        std::fs::write(&path, "\u{feff}a = 1\n").unwrap();
        assert!(toml_file(&path).is_err());
    }

    #[test]
    fn repr_reads_as_python_prints_it() {
        let v: toml::Value = "a = [1, 2.0, true, \"it's\"]"
            .parse::<toml::Table>()
            .unwrap()
            .into();
        assert_eq!(repr(&v), "{'a': [1, 2.0, True, \"it's\"]}");
        let odd = "caf\u{e9}\u{a0}\u{200b}\u{e0b0}\u{f0001}\u{1f600}\u{1f}";
        assert_eq!(
            repr_str(odd),
            "'caf\u{e9}\\xa0\\u200b\\ue0b0\\U000f0001\u{1f600}\\x1f'"
        );
    }
}
