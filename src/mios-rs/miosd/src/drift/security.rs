// AI-hint: Security, shellcheck, and eval safety checks for miosd drift runner.
// AI-related: automation/lint-python.sh, automation/98-drift-checks.sh, usr/libexec/mios

use super::audit;
use super::{Check, DriftCtx, Verdict};
use regex::Regex;
use std::{io::Read, process::Command};

fn compiler_lint(ctx: &DriftCtx, python: bool) -> audit::Audit {
    let config = audit::ssot(ctx)?;
    let tool_key = if python {
        "drift.lint.python"
    } else {
        "drift.lint.shellcheck"
    };
    let tool = audit::at(&config, tool_key)?
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("Invalid SSOT {tool_key}"))?;
    let excluded = audit::strings(
        &config,
        if python {
            "drift.lint.python_exclude"
        } else {
            "drift.lint.shell_exclude"
        },
    )?;
    let directories = audit::strings(&config, "drift.lint.shell_directories")?;
    for path in excluded.iter().chain(directories.iter()) {
        if path.starts_with('/') || path.contains('\\') || path.split('/').any(|part| part == "..")
        {
            return Err(format!("Unconfined lint policy path: {path}"));
        }
    }
    let severity = audit::at(&config, "drift.lint.shell_severity")?
        .as_str()
        .filter(|s| matches!(*s, "error" | "warning" | "info" | "style"))
        .ok_or("Invalid SSOT drift.lint.shell_severity")?;
    let mut subjects = 0;
    let mut errors = Vec::new();
    for path in audit::tracked(ctx)? {
        if excluded.contains(&path) {
            continue;
        }
        let absolute = ctx.root.join(&path);
        // A tracked symlink is not source: its target is linted where it lives,
        // and a systemd mask points at /dev/null.
        if std::fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        if !absolute.is_file() {
            return Err(format!("Tracked lint subject missing: {path}"));
        }
        let data = std::fs::read(&absolute).map_err(|e| format!("{path}: {e}"))?;
        let first = data.split(|b| *b == b'\n').next().unwrap_or_default();
        let shebang = std::str::from_utf8(first).unwrap_or("");
        let selected = if python {
            path.ends_with(".py") || (shebang.starts_with("#!") && shebang.contains("python"))
        } else {
            let parent = path
                .rsplit_once('/')
                .map(|(parent, _)| parent)
                .unwrap_or("");
            directories.iter().any(|directory| directory == parent)
                && (path.ends_with(".sh")
                    || (shebang.starts_with("#!")
                        && (shebang.contains("bash")
                            || shebang.ends_with("/sh")
                            || shebang.ends_with(" sh"))))
        };
        if !selected {
            continue;
        }
        subjects += 1;
        let mut command = Command::new(tool);
        if python {
            // Python is the language compiler, not the gate implementation.
            // Parsing bytes preserves encoding cookies; no module executes and
            // no __pycache__ is written into the shared source tree.
            command.args(["-c", "import sys; compile(open(sys.argv[1], 'rb').read(), sys.argv[1], 'exec', dont_inherit=True)"]);
        } else {
            command.arg(format!("--severity={severity}")).arg("--");
        }
        let output = command
            .arg(&absolute)
            .current_dir(&ctx.root)
            .output()
            .map_err(|e| format!("Required lint compiler {tool}: {e}"))?;
        if !output.status.success() {
            errors.push(format!(
                "{path}: {tool} {}\n{}{}",
                output.status,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            ));
        }
    }
    audit::finish(
        subjects,
        errors,
        if python {
            "Python syntax compiler"
        } else {
            "ShellCheck"
        },
    )
}

pub struct CLIEvalSafetyCheck;
impl Check for CLIEvalSafetyCheck {
    fn id(&self) -> &'static str {
        "check_cli_eval_safety"
    }
    fn describe(&self) -> &'static str {
        "Assert no unsafe eval-on-agent-args pattern exists in CLI verb scripts"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(eval_safety(ctx))
    }
}

/// Directories the shared walk contract prunes: caches, checkouts and build output.
const WALK_SKIP: [&str; 14] = [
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

/// Files under `under`, root-relative and sorted. A link to a file is a subject
/// (its content is what runs); a linked directory, a dangling link and a nested
/// checkout are not.
pub(super) fn walk(
    ctx: &DriftCtx,
    under: &str,
    skip_dot_dirs: bool,
) -> Result<Vec<String>, String> {
    let start = ctx.root.join(under);
    if !start.is_dir() {
        return Err(format!("required source directory {under} is missing"));
    }
    let mut out = Vec::new();
    let mut pending = vec![start.clone()];
    while let Some(dir) = pending.pop() {
        if dir != start && std::fs::symlink_metadata(dir.join(".git")).is_ok() {
            continue;
        }
        let at = |e: std::io::Error| format!("{}: {e}", dir.display());
        for entry in std::fs::read_dir(&dir).map_err(at)? {
            let entry = entry.map_err(at)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let path = entry.path();
            if entry.file_type().map_err(at)?.is_dir() {
                if !WALK_SKIP.contains(&name.as_str()) && !(skip_dot_dirs && name.starts_with('.'))
                {
                    pending.push(path);
                }
            } else if path.is_file() {
                let rel = path.strip_prefix(&ctx.root).map_err(|e| e.to_string())?;
                out.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out.sort();
    Ok(out)
}

/// Whether `dir` is there to scan. An absent directory is acceptable only when
/// it is known not to be tracked: gone from the worktree, or git unable to say,
/// is an error.
pub(super) fn present(ctx: &DriftCtx, dir: &str) -> Result<bool, String> {
    if ctx.root.join(dir).is_dir() {
        return Ok(true);
    }
    if !ctx.root.join(".git").exists() {
        return Ok(false);
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(&ctx.root)
        .args(["ls-files", "--", dir])
        .output()
        .map_err(|e| format!("cannot tell whether {dir} is tracked: git: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "cannot tell whether {dir} is tracked: git ls-files {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    if output.stdout.is_empty() {
        return Ok(false);
    }
    Err(format!(
        "{dir}: tracked directory is missing from the tree; restore it"
    ))
}

const VERB_DIR: &str = "usr/libexec/mios";
// Fewer shell verb backends than this means the corpus is wrong
// (wrong root, gutted tree), so an empty violation list is not a pass.
const MIN_SHELL_BACKENDS: usize = 20;

/// A shell verb backend: a shell extension, or a first line that mentions a
/// shell anywhere (`env -S 'bash'`, `nix-shell`, `busybox sh`, or the comment or
/// `shellcheck shell=` directive a sourced fragment carries instead of a
/// shebang). PowerShell files say "netsh" and "pwsh" there, and `eval` means
/// nothing in them.
fn shell_backend(name: &str, first: &str) -> bool {
    let has = |extensions: &[&str]| extensions.iter().any(|ext| name.ends_with(ext));
    has(&[".sh", ".bash"])
        || !has(&[".ps1", ".psm1", ".psd1"]) && first.replace("pwsh", "").contains("sh")
}

/// TD-1: a shell verb must not `eval` (agent-controlled input becomes code).
/// TD-2: no file under the verb tree may call os.system() (shell-string exec).
/// Both scan the whole tree recursively, skipping dot-directories. A reviewed
/// eval of non-agent input is accepted only with the annotation on the line
/// directly above it.
fn eval_safety(ctx: &DriftCtx) -> audit::Audit {
    let eval = Regex::new(r"\beval\b").map_err(|e| e.to_string())?;
    let system = Regex::new(r"\bos\.system\s*\(").map_err(|e| e.to_string())?;
    let attested = Regex::new(r"^#\s*TD-1:\s*eval-safe,\s*input=.+,\s*not agent-controlled")
        .map_err(|e| e.to_string())?;
    let (mut shells, mut files, mut errors) = (0, 0, Vec::new());
    for path in walk(ctx, VERB_DIR, true)? {
        let name = path.rsplit('/').next().unwrap_or_default();
        let at = |e: std::io::Error| format!("{path}: {e}");
        let mut file = std::fs::File::open(ctx.root.join(&path)).map_err(at)?;
        let mut bytes = Vec::new();
        file.by_ref().take(4).read_to_end(&mut bytes).map_err(at)?;
        // A zero-byte file holds nothing to scan: it is neither a shell backend
        // nor a TD-2 subject, so an emptied tree cannot satisfy the floor.
        // On a MiOS host many verbs are links to miosd, whose embedded strings are not code.
        if bytes.is_empty() || bytes == b"\x7fELF" {
            continue;
        }
        file.read_to_end(&mut bytes).map_err(at)?;
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        // Comment-only lines are skipped; a trailing comment is cut at the first '#'.
        let code = |line: &str| {
            if line.trim().starts_with('#') {
                None
            } else {
                Some(line.split('#').next().unwrap_or_default().trim().to_owned())
            }
        };
        let excluded = |suffixes: &[&str]| suffixes.iter().any(|suffix| name.ends_with(suffix));
        if !excluded(&[".py", ".pyc", ".json", ".generated"])
            && shell_backend(name, lines.first().copied().unwrap_or_default())
        {
            shells += 1;
            for (index, line) in lines.iter().enumerate() {
                let reviewed = index > 0
                    && lines
                        .get(index - 1)
                        .is_some_and(|above| attested.is_match(above.trim()));
                if code(line).is_some_and(|code| eval.is_match(&code)) && !reviewed {
                    errors.push(format!("{path}:{}: eval in a shell verb backend: {} -- verbs must not eval agent-controlled input; a reviewed eval of non-agent input needs `# TD-1: eval-safe, input=<source>, not agent-controlled` on the line above", index + 1, line.trim()));
                }
            }
        }
        if !name.starts_with("test_") && !excluded(&[".pyc", ".json", ".generated", ".png", ".jpg"])
        {
            files += 1;
            for (index, line) in lines.iter().enumerate() {
                if code(line).is_some_and(|code| system.is_match(&code)) {
                    errors.push(format!("{path}:{}: os.system() is forbidden under {VERB_DIR} (TD-2): {} -- use subprocess.run([...], check=...) with an argv list", index + 1, line.trim()));
                }
            }
        }
    }
    if shells < MIN_SHELL_BACKENDS {
        return Err(format!("{VERB_DIR}: only {shells} shell verb backend(s) read (floor {MIN_SHELL_BACKENDS}) -- the corpus is wrong, so an empty result is not a pass"));
    }
    audit::finish(
        files,
        errors,
        &format!("{shells} shell verb backend(s) eval-safe; os.system absent from {VERB_DIR}"),
    )
}

pub struct ShellcheckLintCheck;
impl Check for ShellcheckLintCheck {
    fn id(&self) -> &'static str {
        "check_shellcheck"
    }
    fn describe(&self) -> &'static str {
        "Assert all shell scripts pass shellcheck lint"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(compiler_lint(ctx, false))
    }
}

pub struct PythonCompileLintCheck;
impl Check for PythonCompileLintCheck {
    fn id(&self) -> &'static str {
        "check_python_lint"
    }
    fn describe(&self) -> &'static str {
        "Assert all python scripts compile without syntax errors"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(compiler_lint(ctx, true))
    }
}

/// The table harness of the check modules here: every row plants its edits on a
/// fresh copy of a clean tree and names the exact outcome wanted.
#[cfg(test)]
pub(super) mod fixture {
    use super::*;
    use std::path::{Path, PathBuf};

    pub const ABSENT: &str = "No such file or directory (os error 2)";

    /// Spelled out again, so that a name lost from the walk contract fails a row.
    pub const PRUNED: [&str; 14] = [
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

    pub enum Edit {
        Put(String, Vec<u8>),
        /// Replace every occurrence; a text that is not there fails the row.
        Swap(String, String, String),
        Gone(String),
        Link(String, String),
        /// Make the tree a checkout that tracks everything planted so far.
        Git,
    }

    pub fn put(path: impl Into<String>, body: impl AsRef<[u8]>) -> Edit {
        Edit::Put(path.into(), body.as_ref().to_vec())
    }
    pub fn swap(path: &str, from: impl Into<String>, to: impl Into<String>) -> Edit {
        Edit::Swap(path.into(), from.into(), to.into())
    }
    pub fn gone(path: impl Into<String>) -> Edit {
        Edit::Gone(path.into())
    }
    pub fn link(path: &str, target: &str) -> Edit {
        Edit::Link(path.into(), target.into())
    }

    #[derive(Debug)]
    pub enum Want {
        /// The whole message.
        Pass(String),
        Fail(String),
        /// A failure that contains all of these: for texts another parser words.
        Says(Vec<&'static str>),
    }

    pub fn pass(text: impl Into<String>) -> Want {
        Want::Pass(text.into())
    }
    pub fn fail(text: impl Into<String>) -> Want {
        Want::Fail(text.into())
    }

    pub type Row = (String, &'static dyn Check, Vec<Edit>, Want);

    pub fn row(
        name: impl Into<String>,
        check: &'static dyn Check,
        edits: Vec<Edit>,
        want: Want,
    ) -> Row {
        (name.into(), check, edits, want)
    }

    pub fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git").arg("-C").arg(root).args(args).status();
        assert!(status.unwrap().success(), "git {args:?}");
    }

    fn apply(root: &Path, edit: &Edit) -> Result<(), String> {
        match edit {
            Edit::Put(path, body) => {
                let path = root.join(path);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, body).unwrap();
            }
            Edit::Swap(path, from, to) => {
                let text = std::fs::read_to_string(root.join(path)).unwrap();
                if !text.contains(from) {
                    return Err(format!("the plant did not land: {path} has no {from:?}"));
                }
                std::fs::write(root.join(path), text.replace(from, to)).unwrap();
            }
            Edit::Gone(path) => {
                let path = root.join(path);
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                } else {
                    std::fs::remove_file(path).unwrap();
                }
            }
            Edit::Link(path, target) => {
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, root.join(path)).unwrap();
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(target, root.join(path)).unwrap();
            }
            Edit::Git => {
                git(root, &["init", "-q"]);
                git(root, &["add", "-A", "-f", "."]);
            }
        }
        Ok(())
    }

    fn listing(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() && entry.file_name() != ".git" {
                listing(&entry.path(), out);
            }
            out.push(entry.path());
        }
        out.sort();
    }

    fn outcome(base: &[Edit], (_, check, edits, want): &Row) -> Result<(), String> {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        for edit in base.iter().chain(edits) {
            apply(root, edit)?;
        }
        let (mut before, mut after) = (Vec::new(), Vec::new());
        listing(root, &mut before);
        let got = check.run(&DriftCtx::new(root.into(), false));
        listing(root, &mut after);
        if before != after {
            return Err(format!("the check changed the tree it read: {after:?}"));
        }
        let met = match (want, &got) {
            (Want::Pass(want), Verdict::Pass(got)) | (Want::Fail(want), Verdict::Fail(got)) => {
                want == got
            }
            (Want::Says(parts), Verdict::Fail(got)) => parts.iter().all(|part| got.contains(part)),
            _ => false,
        };
        if met {
            Ok(())
        } else {
            Err(format!("wanted {want:?}\n    got {got:?}"))
        }
    }

    /// Runs every row and reports all that failed.
    pub fn judge(base: &[Edit], rows: &[Row]) {
        report(rows.iter().map(|row| (row.0.as_str(), outcome(base, row))));
    }

    pub fn report<'a>(results: impl Iterator<Item = (&'a str, Result<(), String>)>) {
        let failed: Vec<String> = results
            .filter_map(|(name, result)| result.err().map(|why| format!("{name}: {why}")))
            .collect();
        assert!(
            failed.is_empty(),
            "{} row(s) failed:\n{}",
            failed.len(),
            failed.join("\n")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    #[test]
    fn eval_safety_reports_each_eval_and_shell_string_exec() {
        let verb = |name: &str| format!("{VERB_DIR}/{name}");
        let evals = |path: &str, line: usize, text: &str| {
            format!("{VERB_DIR}/{path}:{line}: eval in a shell verb backend: {text} -- verbs must not eval agent-controlled input; a reviewed eval of non-agent input needs `# TD-1: eval-safe, input=<source>, not agent-controlled` on the line above")
        };
        let systems = |path: &str, line: usize, text: &str| {
            format!("{VERB_DIR}/{path}:{line}: os.system() is forbidden under {VERB_DIR} (TD-2): {text} -- use subprocess.run([...], check=...) with an argv list")
        };
        let clean = |shells: usize, files: usize| {
            pass(format!("{shells} shell verb backend(s) eval-safe; os.system absent from {VERB_DIR}: {files} subject(s) examined"))
        };
        let thin = |shells: usize| {
            fail(format!("{VERB_DIR}: only {shells} shell verb backend(s) read (floor {MIN_SHELL_BACKENDS}) -- the corpus is wrong, so an empty result is not a pass"))
        };
        let attested =
            "# TD-1: eval-safe, input=mios-resolver --emit=build-shell, not agent-controlled";
        let bad = "#!/bin/sh\neval \"$1\"\n";
        let system = "import os\nos.system('ls')\n";

        let mut base: Vec<Edit> = (0..MIN_SHELL_BACKENDS)
            .map(|index| {
                put(
                    verb(&format!("verb-{index:02}")),
                    "#!/usr/bin/env bash\necho ok # eval is only named in a comment\n# eval \"$1\"\n",
                )
            })
            .collect();
        base.extend([
            // Neither is shell, though one names "netsh" on its first line.
            put(
                verb("Setup-Proxy.ps1"),
                "# configures netsh portproxy\n$mode = 'eval'\n",
            ),
            put(verb("mios-model"), "#!/usr/bin/env python3\nmodel.eval()\n"),
            put(verb("test_safety.py"), system),
            put(verb(".cache/stale.py"), system),
            // A compiled program, as a link to miosd is on a MiOS host: its text is not code.
            put(
                verb("native.sh"),
                "\x7fELF\neval \"$1\"\nos.system('ls')\n",
            ),
        ]);
        let (all, files) = (MIN_SHELL_BACKENDS, MIN_SHELL_BACKENDS + 2);

        let check: &'static dyn Check = &CLIEvalSafetyCheck;
        let mut rows = vec![
            row("clean corpus", check, vec![], clean(all, files)),
            row(
                "absent corpus",
                check,
                vec![gone(VERB_DIR)],
                fail(format!("required source directory {VERB_DIR} is missing")),
            ),
            row(
                "eval of a tool's output",
                check,
                vec![put(verb("verb-03"), "#!/bin/bash\ninputs=\"$(mios-resolver --emit=build-shell)\"\neval \"$inputs\"\n")],
                fail(evals("verb-03", 3, "eval \"$inputs\"")),
            ),
            row(
                "reviewed eval, annotated directly above",
                check,
                vec![put(verb("verb-03"), format!("#!/bin/bash\n{attested}\neval \"$inputs\"\n"))],
                clean(all, files),
            ),
            row(
                "annotation one line too high",
                check,
                vec![put(verb("verb-03"), format!("#!/bin/bash\n{attested}\n\neval \"$1\"\n"))],
                fail(evals("verb-03", 4, "eval \"$1\"")),
            ),
            row(
                "annotation that names no input",
                check,
                vec![put(verb("verb-03"), "#!/bin/bash\n# TD-1: eval-safe, input=, not agent-controlled\neval \"$1\"\n")],
                fail(evals("verb-03", 3, "eval \"$1\"")),
            ),
            row(
                "a longer word is not eval",
                check,
                vec![put(verb("verb-03"), "#!/bin/bash\nevaluate \"$1\"\n")],
                clean(all, files),
            ),
            row(
                "eval in a subdirectory",
                check,
                vec![put(verb("lib/helper.sh"), "run() {\n  eval \"$@\"\n}\n")],
                fail(evals("lib/helper.sh", 2, "eval \"$@\"")),
            ),
            row(
                "os.system in a subdirectory",
                check,
                vec![put(verb("lib/run.py"), "import os\n\nos.system(f'rm {path}')\n")],
                fail(systems("lib/run.py", 3, "os.system(f'rm {path}')")),
            ),
            row(
                "os.system in a shell verb, and both kinds reported together",
                check,
                vec![put(verb("verb-03"), "#!/bin/bash\neval \"$1\"\npython3 -c 'import os; os.system (\"ls\")'\n")],
                fail(format!(
                    "{}\n{}",
                    evals("verb-03", 2, "eval \"$1\""),
                    systems("verb-03", 3, "python3 -c 'import os; os.system (\"ls\")'")
                )),
            ),
            row(
                "os.system in a comment or a file kind that holds no code",
                check,
                [".pyc", ".json", ".generated", ".png", ".jpg"]
                    .iter()
                    .map(|kind| put(verb(&format!("data{kind}")), system))
                    .chain([put(verb("note.py"), "# os.system('ls')\nx = 1  # os.system('ls')\n")])
                    .collect(),
                clean(all, files + 1),
            ),
            row(
                "one backend under the floor",
                check,
                vec![gone(verb("verb-00"))],
                thin(MIN_SHELL_BACKENDS - 1),
            ),
            row(
                "zero-byte backends do not meet the floor",
                check,
                (0..MIN_SHELL_BACKENDS)
                    .flat_map(|index| {
                        [gone(verb(&format!("verb-{index:02}"))), put(verb(&format!("v{index}.sh")), "")]
                    })
                    .collect(),
                thin(0),
            ),
            row(
                "third-party payload, a nested checkout and a dangling link",
                check,
                vec![
                    put(verb("vendored/x"), bad),
                    put(verb("nested/.git/HEAD"), ""),
                    put(verb("nested/x"), bad),
                    link(&verb("dangling"), "nowhere"),
                ],
                clean(all, files),
            ),
            row(
                "a linked file and an unpruned directory",
                check,
                vec![
                    put("outside", bad),
                    link(&verb("linked"), "../../../outside"),
                    put(verb("venv/x"), bad),
                ],
                fail(format!(
                    "{}\n{}",
                    evals("linked", 2, "eval \"$1\""),
                    evals("venv/x", 2, "eval \"$1\"")
                )),
            ),
        ];
        rows.extend(PRUNED.iter().map(|dir| {
            row(
                format!("pruned directory {dir}"),
                check,
                vec![put(verb(&format!("lib/{dir}/x")), bad)],
                // A `.git` marks its parent as a checkout of its own.
                clean(all, files),
            )
        }));
        judge(&base, &rows);

        let kinds = [
            ("x.sh", "", true),
            ("x.bash", "", true),
            ("x", "#!/bin/sh -e", true),
            ("x", "#!/usr/bin/env -S bash -euo pipefail", true),
            ("x", "# shellcheck shell=bash", true),
            ("x", "#!/bin/busybox sh", true),
            ("x", "#!/bin/tcsh", true),
            ("x", "#!/usr/bin/bash-5.2", true),
            ("x", "#!/usr/bin/env -S -u HOME bash", true),
            ("x", "#!/usr/bin/env -S 'bash' -e", true),
            ("x", "#!/usr/bin/env nix-shell", true),
            ("x", "#!/usr/bin/env python3", false),
            ("x.ps1", "# netsh portproxy helper", false),
            ("x", "#!/usr/bin/env pwsh", false),
        ];
        report(kinds.iter().map(|(name, first, want)| {
            let got = shell_backend(name, first);
            let result = if got == *want {
                Ok(())
            } else {
                Err(format!("{name}: shell backend {got}, wanted {want}"))
            };
            (*first, result)
        }));
    }

    /// The real compilers on real sources, and a stand-in named by absolute path
    /// that accepts only `-c <compile program> <file>`: the wiring and the
    /// exit-to-verdict mapping both ways.
    #[cfg(unix)]
    #[test]
    fn lint_checks_map_the_ssot_compiler_onto_tracked_sources() {
        use std::os::unix::fs::PermissionsExt;
        const POLICY: &str = "usr/share/mios/mios.toml";
        let tools = tempfile::tempdir().unwrap();
        let stand_in = tools.path().join("python-stand-in");
        let ran = tools.path().join("ran");
        let executed = tools.path().join("executed");
        std::fs::write(
            &stand_in,
            format!(
                "#!/bin/sh\n\
                 if [ \"$#\" -ne 3 ] || [ \"$1\" != -c ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
                 case \"$2\" in *'compile(open(sys.argv[1]'*) ;; *) echo \"unexpected program: $2\" >&2; exit 64;; esac\n\
                 : > '{}'\n\
                 if grep -q PLANTED_SYNTAX_DEFECT \"$3\"; then echo 'SyntaxError: planted defect' >&2; exit 1; fi\n",
                ran.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stand_in, std::fs::Permissions::from_mode(0o755)).unwrap();

        let base = [
            put(POLICY, "[drift.lint]\npython='python3'\nshellcheck='shellcheck'\nshell_severity='error'\nshell_directories=['']\nshell_exclude=[]\npython_exclude=[]\n"),
            put("notes.txt", "neither language\n"),
        ];
        let python: &'static dyn Check = &PythonCompileLintCheck;
        let shell: &'static dyn Check = &ShellcheckLintCheck;
        let py = |subjects: &str| format!("Python syntax compiler: {subjects} examined");
        let sh = |subjects: &str| format!("ShellCheck: {subjects} examined");
        let good_py = || {
            put(
                "subject.py",
                format!("open('{}', 'w').write('x')\n", executed.display()),
            )
        };
        let good_sh = || put("subject.sh", "#!/bin/bash\necho \"$HOME\"\n");
        let bad_py = || put("subject.py", "def malformed(:\n");
        let bad_sh = || put("subject.sh", "#!/bin/bash\nif then\n");
        let use_stand_in = || {
            swap(
                POLICY,
                "python='python3'",
                format!("python='{}'", stand_in.display()),
            )
        };
        judge(
            &base,
            &[
                row(
                    "no Python source",
                    python,
                    vec![Edit::Git],
                    fail(py("no subjects")),
                ),
                row(
                    "no shell source",
                    shell,
                    vec![Edit::Git],
                    fail(sh("no subjects")),
                ),
                row(
                    "not a checkout",
                    python,
                    vec![good_py()],
                    Want::Says(vec!["git ls-files", "not a git repository"]),
                ),
                row(
                    "valid Python is compiled, not executed",
                    python,
                    vec![good_py(), Edit::Git],
                    pass(py("1 subject(s)")),
                ),
                row(
                    "valid shell",
                    shell,
                    vec![good_sh(), Edit::Git],
                    pass(sh("1 subject(s)")),
                ),
                row(
                    "malformed Python",
                    python,
                    vec![bad_py(), Edit::Git],
                    Want::Says(vec!["subject.py: python3 exit status: 1", "SyntaxError"]),
                ),
                row(
                    "malformed Python known by its shebang only",
                    python,
                    vec![
                        put("tool", "#!/usr/bin/env python3\ndef malformed(:\n"),
                        Edit::Git,
                    ],
                    Want::Says(vec!["tool: python3 exit status: 1", "SyntaxError"]),
                ),
                row(
                    "malformed shell",
                    shell,
                    vec![bad_sh(), Edit::Git],
                    Want::Says(vec!["subject.sh: shellcheck exit status: 1"]),
                ),
                row(
                    "missing compiler",
                    shell,
                    vec![
                        swap(
                            POLICY,
                            "shellcheck='shellcheck'",
                            "shellcheck='missing-mios-lint-compiler'",
                        ),
                        good_sh(),
                        Edit::Git,
                    ],
                    fail(format!(
                        "Required lint compiler missing-mios-lint-compiler: {ABSENT}"
                    )),
                ),
                row(
                    "blank compiler",
                    python,
                    vec![
                        swap(POLICY, "python='python3'", "python=' '"),
                        good_py(),
                        Edit::Git,
                    ],
                    fail("Invalid SSOT drift.lint.python"),
                ),
                row(
                    "unknown severity",
                    shell,
                    vec![swap(POLICY, "'error'", "'fatal'"), good_sh(), Edit::Git],
                    fail("Invalid SSOT drift.lint.shell_severity"),
                ),
                row(
                    "policy directory outside the tree",
                    shell,
                    vec![
                        swap(
                            POLICY,
                            "shell_directories=['']",
                            "shell_directories=['../outside']",
                        ),
                        good_sh(),
                        Edit::Git,
                    ],
                    fail("Unconfined lint policy path: ../outside"),
                ),
                row(
                    "tracked source deleted",
                    python,
                    vec![bad_py(), Edit::Git, gone("subject.py")],
                    fail("Tracked lint subject missing: subject.py"),
                ),
                row(
                    "untracked, excluded and linked sources are not subjects",
                    python,
                    vec![
                        swap(POLICY, "python_exclude=[]", "python_exclude=['skipped.py']"),
                        put("good.py", "x = 1\n"),
                        put("skipped.py", "def malformed(:\n"),
                        link("masked.py", "/dev/null"),
                        Edit::Git,
                        bad_py(),
                    ],
                    pass(py("1 subject(s)")),
                ),
                row(
                    "stand-in accepts",
                    python,
                    vec![use_stand_in(), put("subject.py", "x = 1\n"), Edit::Git],
                    pass(py("1 subject(s)")),
                ),
                row(
                    "stand-in refuses",
                    python,
                    vec![
                        use_stand_in(),
                        put("subject.py", "PLANTED_SYNTAX_DEFECT = (\n"),
                        Edit::Git,
                    ],
                    Want::Says(vec![
                        "subject.py: ",
                        "exit status: 1\nSyntaxError: planted defect",
                    ]),
                ),
            ],
        );
        assert!(ran.exists(), "the stand-in compiler never ran");
        assert!(!executed.exists(), "a linted Python source was executed");
    }
}
