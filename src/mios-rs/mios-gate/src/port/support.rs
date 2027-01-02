// AI-hint: Shared helpers for the mios-gate checks ported from Python: check outcome, tree enumeration, SSOT reads and Python-compatible repr.
// AI-related: src/mios-rs/mios-gate/src/port/mod.rs, tools/mios_tracked.py
use crate::Report;
use std::collections::BTreeMap;
use std::ffi::OsString;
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
    toml_text(&text(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

/// The TOML document `body`; see `toml_file`.
pub fn toml_text(body: &str) -> Result<toml::Value, String> {
    if body.starts_with('\u{feff}') {
        return Err("starts with a byte-order mark".into());
    }
    body.parse::<toml::Table>()
        .map(toml::Value::Table)
        .map_err(|e| e.to_string())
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

/// What `git ls-files` prints for `args`.
pub fn ls_files(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .arg("ls-files")
        .args(args)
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
    Ok(out.stdout)
}

/// Whether git's index holds `rel`, which outlasts the worktree copy.
pub fn is_tracked(root: &Path, rel: &str) -> Result<bool, String> {
    Ok(!ls_files(root, &["--", rel])?.trim_ascii().is_empty())
}

/// Tracked paths under `root`; a git error or an empty listing is an error, never a clean scan.
pub fn tracked(root: &Path, pathspec: &[&str]) -> Result<Vec<String>, String> {
    let listing = ls_files(root, &[&["-z", "--"], pathspec].concat())?;
    let paths: Vec<String> = String::from_utf8_lossy(&listing)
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

/// The programs that tools are links to, each with its source and how that names a tool.
const PROGRAMS: [(&str, &str, &str); 4] = [
    ("bin/miosd", "src/mios-rs/mios-runtime/src/port", ROW),
    ("bin/miosd", "tools/native/mios-mon/src", r#""NAME"\s*=>"#),
    ("bin/mios-install", "tools/native/mios-install/src", ROW),
    (
        "mios-agent-relay",
        "tools/native/mios-agent-relay/src",
        r#""NAME"\s*=>"#,
    ),
];
const ROW: &str = r#"(?:\(\s*|const \w+: &str = )"NAME"\s*[,;]"#;

/// Whether `path` is a tool: a file of its own, or a link to a MiOS program under a name that the
/// program answers to. The link dangles in a checkout, where the programs are not installed.
pub fn tool_present(root: &Path, path: &Path) -> bool {
    path.exists() || linked_to_program(root, path)
}

pub fn linked_to_program(root: &Path, path: &Path) -> bool {
    ported_source(root, path).is_some()
}

/// The source of the tool a link stands for: the first module of its program that names it.
pub fn ported_source(root: &Path, path: &Path) -> Option<String> {
    let target = std::fs::read_link(path).ok()?;
    let name = regex::escape(path.file_name()?.to_str()?);
    let mut programs = PROGRAMS.iter().filter(|p| target.ends_with(p.0));
    programs.find_map(|(_, sources, row)| {
        let row = regex::Regex::new(&row.replace("NAME", &name)).ok()?;
        let modules = walk(&root.join(sources), Walk::default());
        let mut sources = modules
            .iter()
            .filter_map(|m| std::fs::read_to_string(m).ok());
        sources.find(|source| row.is_match(source))
    })
}

/// Whether `path` is a file that can be started.
pub fn executable(path: &Path) -> bool {
    #[cfg(unix)]
    let runs = |m: std::fs::Metadata| {
        std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o111 != 0
    };
    #[cfg(not(unix))]
    let runs = |_| true;
    path.is_file() && path.metadata().is_ok_and(runs)
}

/// The MiOS program the gate script would start: a named directory settles it, then the program
/// named in the variable `own`, the newest build in the checkout, and the one installed below
/// `system`.
pub fn native_bin(
    root: &Path,
    program: &str,
    own: &str,
    env: impl Fn(&str) -> Option<OsString>,
    system: &Path,
) -> Option<PathBuf> {
    let named = |name| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let runs = |path: &PathBuf| executable(path);
    if let Some(dir) = named("MIOS_NATIVE_BIN_DIR") {
        return Some(dir.join(program)).filter(runs);
    }
    let newest = || {
        ["src/mios-rs", "tools/native"]
            .iter()
            .flat_map(|workspace| {
                [
                    "",
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                ]
                .map(|target| root.join(workspace).join("target").join(target))
            })
            .flat_map(|target| ["release", "debug"].map(|b| target.join(b).join(program)))
            .filter(runs)
            .max_by_key(|path| path.metadata().and_then(|m| m.modified()).ok())
    };
    let installed = || {
        ["usr/libexec/mios", "usr/bin", "opt/mios/bin"]
            .map(|dir| system.join(dir).join(program))
            .into_iter()
            .find(runs)
    };
    named(own).filter(runs).or_else(newest).or_else(installed)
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
    if !is_tracked(root, &rel).map_err(|e| format!("cannot tell whether {rel} is tracked: {e}"))? {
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
    /// Enter every directory, WALK_SKIP_DIRS and nested repositories too.
    pub whole: bool,
}

/// Every file below `start` in sorted top-down order, not entering WALK_SKIP_DIRS, nested git
/// repositories or symlinked directories; an error naming every directory that cannot be listed.
pub fn try_walk(start: &Path, how: Walk) -> Result<Vec<PathBuf>, String> {
    let (files, unlisted) = walk_tree(start, how);
    if unlisted.is_empty() {
        Ok(files)
    } else {
        Err(unlisted.join("; "))
    }
}

/// `try_walk` passing over the directories that cannot be listed.
pub fn walk(start: &Path, how: Walk) -> Vec<PathBuf> {
    walk_tree(start, how).0
}

/// The files below `start`, and why each directory that could not be listed was not.
fn walk_tree(start: &Path, how: Walk) -> (Vec<PathBuf>, Vec<String>) {
    fn go(dir: &Path, top: bool, how: Walk, out: &mut (Vec<PathBuf>, Vec<String>)) {
        let listed = std::fs::read_dir(dir).and_then(Iterator::collect::<io::Result<Vec<_>>>);
        let mut entries = match listed {
            Ok(entries) => entries,
            Err(e) => return out.1.push(format!("{}: {e}", dir.display())),
        };
        entries.sort_by_key(std::fs::DirEntry::file_name);
        if !top && !how.whole && entries.iter().any(|e| e.file_name() == ".git") {
            return;
        }
        let mut dirs = Vec::new();
        for entry in entries {
            let path = entry.path();
            // A link to a directory is a directory to os.walk, which then does not follow it.
            if !path.is_dir() {
                out.0.push(path);
            } else if !path.is_symlink() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let skip = (!how.whole && WALK_SKIP_DIRS.contains(&&*name))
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
    let mut out = Default::default();
    go(start, true, how, &mut out);
    out
}

/// `path` relative to `root` when it is inside, else as given.
pub fn under(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy()
        .replace(std::path::MAIN_SEPARATOR, "/")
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

/// An I/O error as Python words it.
pub fn os_error(e: &io::Error, path: &Path) -> String {
    let text = e.to_string();
    let message = text.split(" (os error").next().unwrap_or(&text);
    let path = repr_str(&path.to_string_lossy());
    match e.raw_os_error() {
        Some(code) => format!("[Errno {code}] {message}: {path}"),
        None => format!("{message}: {path}"),
    }
}

/// JSON text with every character outside printable ASCII escaped, as Python's `json.dumps`
/// writes it. The line breaks of an indented document stay.
pub fn json_ascii(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if c == '\n' || (' '..='~').contains(&c) {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// Python's `repr()` of a list of strings.
pub fn repr_list<S: AsRef<str>>(items: &[S]) -> String {
    let items: Vec<_> = items.iter().map(|s| repr_str(s.as_ref())).collect();
    format!("[{}]", items.join(", "))
}

/// Python's `str()` of what tomllib would have read.
pub fn plain(value: &toml::Value) -> String {
    value.as_str().map_or_else(|| repr(value), str::to_owned)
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

/// Planted trees, and tables of the outcome wanted from a check on each.
#[cfg(test)]
pub mod fixture {
    use super::*;
    use crate::port::Named;
    use std::fs;

    /// One change to a planted tree. `<root>` in a link's target is the tree's own path.
    #[derive(Clone, Copy)]
    pub enum Do<'a> {
        Write(&'a str, &'a str),
        Bytes(&'a str, &'a [u8]),
        Link(&'a str, &'a str),
        Remove(&'a str),
        Git(&'a [&'a str]),
    }
    use Do::*;

    impl Do<'_> {
        fn apply(&self, root: &Path) {
            let (Write(rel, _) | Bytes(rel, _) | Link(rel, _) | Remove(rel)) = self else {
                let Git(args) = self else { return };
                return git(root, args);
            };
            let path = root.join(rel);
            if fs::remove_file(&path).is_err() {
                let _ = fs::remove_dir_all(&path);
            }
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match self {
                Write(_, body) => fs::write(path, body).unwrap(),
                Bytes(_, body) => fs::write(path, body).unwrap(),
                Link(_, to) => {
                    let to = to.replace("<root>", root.to_str().unwrap());
                    std::os::unix::fs::symlink(to, path).unwrap();
                }
                Remove(_) | Git(_) => {}
            }
        }
    }

    fn git(root: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(root).args(args).output();
        assert!(out.unwrap().status.success(), "git {args:?}");
    }

    /// A checkout tracking `tree`, with `after` applied on top of the index.
    pub fn planted(tree: &[&[Do]], after: &[Do]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q"]);
        for step in tree.iter().copied().flatten() {
            step.apply(tmp.path());
        }
        git(tmp.path(), &["add", "-A"]);
        for step in after {
            step.apply(tmp.path());
        }
        tmp
    }

    /// Everything a check says of `root`, written `<root>`: its notes and findings, then why it
    /// could not run, or its summary when it is clean.
    pub fn outcome(checks: &[Named], name: &str, root: &Path) -> Vec<String> {
        let check = checks.iter().find(|c| c.0 == name).unwrap().1;
        let check = check(&Ctx {
            root: root.to_owned(),
            args: Vec::new(),
        });
        let clean = check.findings.is_empty().then_some(check.summary);
        let mut told = check.notes;
        told.extend(check.findings);
        told.extend(match check.cannot_run {
            Some(why) => Some(format!("cannot run: {why}")),
            None => clean.map(|summary| format!("clean: {summary}")),
        });
        let root = root.to_str().unwrap();
        told.iter().map(|s| s.replace(root, "<root>")).collect()
    }

    /// Why row `name` fails, if it does. A wanted line ending in `*` is a prefix.
    pub fn differs(name: &str, got: &[String], want: &[&str]) -> Option<String> {
        let same = got.len() == want.len()
            && got
                .iter()
                .zip(want)
                .all(|(g, w)| match w.strip_suffix('*') {
                    Some(prefix) => g.starts_with(prefix),
                    None => g == w,
                });
        (!same).then(|| format!("[{name}]\n  got  {got:#?}\n  want {want:#?}"))
    }

    pub fn none_differ(failed: Vec<String>) {
        let count = failed.len();
        assert!(count == 0, "{count} row(s) differ:\n{}", failed.join("\n"));
    }

    /// The row's name, its check, the tree git tracks, the changes on top, the outcome wanted.
    pub type Row<'a> = (
        &'a str,
        &'a str,
        &'a [&'a [Do<'a>]],
        &'a [Do<'a>],
        &'a [&'a str],
    );

    /// Runs every row, then fails naming each whose outcome is not the one wanted.
    pub fn verify(checks: &[Named], rows: &[Row]) {
        let failed = rows.iter().filter_map(|(name, check, tree, after, want)| {
            let tmp = planted(tree, after);
            let name = format!("{check}: {name}");
            differs(&name, &outcome(checks, check, tmp.path()), want)
        });
        none_differ(failed.collect());
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{differs, none_differ, planted, Do, Do::*};
    use super::*;

    fn listing(found: Vec<PathBuf>, root: &Path) -> String {
        let found: Vec<_> = found.iter().map(|p| under(p, root)).collect();
        found.join(" ")
    }

    fn shown<T: std::fmt::Debug>(answer: Result<T, String>) -> String {
        answer.map_or_else(|why| why, |found| format!("{found:?}"))
    }

    type Ask = fn(&Path) -> String;
    /// The row's name, the tree git tracks, the changes on top, what is asked, the answer wanted.
    type Asked<'a> = (&'a str, &'a [Do<'a>], &'a [Do<'a>], Ask, &'a str);

    #[test]
    fn helpers_answer_from_the_tree_or_say_why_not() {
        const REFUSED: Do = Write(".git", "broken");
        const TOOLS: &[Do] = &[
            Write(
                "src/mios-rs/mios-runtime/src/port/a.rs",
                "&[(\"known\", main)]",
            ),
            Write(
                "src/mios-rs/mios-runtime/src/port/b.rs",
                "const NAME: &str = \"named\";",
            ),
            Write(
                "tools/native/mios-install/src/x/c.rs",
                "&[(\"built\", main)]",
            ),
            Write(
                "tools/native/mios-agent-relay/src/d.rs",
                "\"front\" => run,",
            ),
            Write("bin/own", ""),
            Link("bin/built", "../../bin/mios-install"),
            Link("bin/front", "mios-agent-relay"),
            Link("bin/other", "../../bin/mios-install"),
            Write(
                "tools/native/mios-mon/src/e.rs",
                "\"view\" | \"view.py\" => run,",
            ),
            Link("bin/view.py", "../../bin/miosd"),
            Link("bin/known", "../../bin/miosd"),
            Link("bin/named", "../../bin/miosd"),
            Link("bin/unknown", "../../bin/miosd"),
        ];
        let tools: Ask = |root| {
            let names = [
                "own", "known", "named", "built", "front", "view.py", "unknown", "other", "absent",
            ];
            let there = names.map(|n| tool_present(root, &root.join("bin").join(n)));
            format!("{there:?}")
        };
        let subject: Ask = |root| shown(present(root, &root.join("a.txt")));
        let toml: Ask = |root| shown(toml_file(&root.join("a.txt")));
        const NESTED: &[Do] = &[
            Write("b.txt", ""),
            Write("a/x.py", ""),
            Write("a/target/y.py", ""),
            Write("a/vendored/tool/y.py", ""),
            Write("repo/.git/HEAD", ""),
            Write("repo/z.py", ""),
            Write(".cargo/registry/y.py", ""),
            Write(".devloop/scratch/y.py", ""),
            Write(".conf/c.py", ""),
            Write("extra/e.py", ""),
            Link("linked", "a"),
            Link("dangling", "gone"),
        ];
        const ONE: &[Do] = &[Write("a.txt", "a = 1\n")];
        let rows: &[Asked] = &[
            (
                "a walk skips tool directories, nested repositories and linked directories",
                NESTED,
                &[],
                |root| listing(walk(root, Walk::default()), root),
                "b.txt dangling .conf/c.py a/x.py extra/e.py",
            ),
            (
                "a walk also skips what the caller names",
                NESTED,
                &[],
                |root| {
                    let how = Walk {
                        extra_skip: &["extra"],
                        skip_dotfiles: true,
                        ..Walk::default()
                    };
                    try_walk(root, how).map_or_else(|why| why, |found| listing(found, root))
                },
                "b.txt dangling a/x.py",
            ),
            (
                "a whole walk enters every directory that is no link",
                NESTED,
                &[Remove(".git")],
                |root| {
                    let how = Walk {
                        whole: true,
                        ..Walk::default()
                    };
                    listing(walk(root, how), root)
                },
                "b.txt dangling .cargo/registry/y.py .conf/c.py .devloop/scratch/y.py a/x.py a/target/y.py a/vendored/tool/y.py extra/e.py repo/z.py repo/.git/HEAD",
            ),
            (
                "a directory that cannot be listed fails a complete walk",
                ONE,
                &[],
                |root| shown(try_walk(&root.join("a.txt"), Walk::default())),
                "<root>/a.txt: Not a directory (os error 20)",
            ),
            (
                "a directory that cannot be listed is passed over by the other",
                ONE,
                &[],
                |root| listing(walk(&root.join("a.txt"), Walk::default()), root),
                "",
            ),
            (
                "tracked paths under a pathspec",
                &[Write("keep.py", ""), Write("skip.txt", "")],
                &[Write("untracked.py", "")],
                |root| shown(tracked(root, &["*.py"])),
                "[\"keep.py\"]",
            ),
            (
                "a checkout with nothing tracked",
                &[],
                &[],
                |root| shown(tracked(root, &[])),
                "git ls-files listed no tracked file in <root>, so nothing would be scanned and the result would be clean for the wrong reason",
            ),
            (
                "a pathspec nothing matches",
                ONE,
                &[],
                |root| shown(tracked(root, &["*.py", "*.sh"])),
                "git ls-files listed no tracked file in <root> for *.py *.sh, so nothing would be scanned and the result would be clean for the wrong reason",
            ),
            (
                "tracked paths without a checkout",
                ONE,
                &[Remove(".git")],
                |root| shown(tracked(root, &[])),
                "git ls-files failed in <root> (exit 128): fatal: not a git repository*",
            ),
            (
                "tracked paths when git refuses",
                ONE,
                &[REFUSED],
                |root| shown(tracked(root, &[])),
                "git ls-files failed in <root> (exit 128): fatal: invalid gitfile format: <root>/.git",
            ),
            (
                "the mode of each tracked node",
                &[Write("a.txt", ""), Link("b", "a.txt")],
                &[],
                |root| shown(tracked_modes(root)),
                "{\"a.txt\": \"100644\", \"b\": \"120000\"}",
            ),
            (
                "modes with nothing tracked",
                &[],
                &[],
                |root| shown(tracked_modes(root)),
                "git listed no tracked nodes",
            ),
            (
                "modes without a checkout",
                ONE,
                &[Remove(".git")],
                |root| shown(tracked_modes(root)),
                "tracked node root is not a Git checkout",
            ),
            (
                "modes when git refuses",
                ONE,
                &[REFUSED],
                |root| shown(tracked_modes(root)),
                "git cannot enumerate tracked node modes: fatal: invalid gitfile format*",
            ),
            ("a subject that is there", ONE, &[], subject, "true"),
            (
                "a subject this checkout never had",
                &[],
                &[],
                subject,
                "false",
            ),
            (
                "a tree that is no checkout",
                ONE,
                &[Remove(".git"), Remove("a.txt")],
                subject,
                "false",
            ),
            (
                "a tracked subject gone from the worktree",
                ONE,
                &[Remove("a.txt")],
                subject,
                "a.txt is tracked but missing from the worktree -- the subject of this check is gone, which is not a pass",
            ),
            (
                "a missing subject when git refuses",
                ONE,
                &[Remove("a.txt"), REFUSED],
                subject,
                "cannot tell whether a.txt is tracked: git ls-files failed in <root> (exit 128): fatal: invalid gitfile format: <root>/.git",
            ),
            (
                "a dangling link counts only for a name its program answers to",
                TOOLS,
                &[],
                tools,
                "[true, true, true, true, true, true, false, false, false]",
            ),
            (
                "a dangling link to another program does not count",
                TOOLS,
                &[Link("bin/known", "../../bin/other")],
                tools,
                "[true, false, true, true, true, true, false, false, false]",
            ),
            (
                "TOML",
                ONE,
                &[],
                toml,
                "Table({\"a\": Integer(1)})",
            ),
            (
                "a byte-order mark is not TOML",
                &[Write("a.txt", "\u{feff}a = 1\n")],
                &[],
                toml,
                "<root>/a.txt: starts with a byte-order mark",
            ),
            (
                "bytes that are not text",
                &[Bytes("a.txt", b"a = \"\xff\"")],
                &[],
                toml,
                "<root>/a.txt: invalid utf-8 sequence*",
            ),
            (
                "a value as Python prints it",
                &[Write("a.txt", "a = [1, 2.0, true, \"it's\"]")],
                &[],
                |root| shown(toml_file(&root.join("a.txt")).map(|v| repr(&v))),
                "\"{'a': [1, 2.0, True, \\\"it's\\\"]}\"",
            ),
            (
                "a string as Python prints it",
                &[],
                &[],
                |_| repr_str("caf\u{e9}\u{a0}\u{200b}\u{e0b0}\u{f0001}\u{1f600}\u{1f}"),
                "'caf\u{e9}\\xa0\\u200b\\ue0b0\\U000f0001\u{1f600}\\x1f'",
            ),
        ];
        let failed = rows.iter().filter_map(|(name, tree, after, ask, want)| {
            let tmp = planted(&[tree], after);
            let got = ask(tmp.path()).replace(tmp.path().to_str().unwrap(), "<root>");
            differs(name, &[got], &[want])
        });
        none_differ(failed.collect());
    }
}
