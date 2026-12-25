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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    const POLICY: &str = "[drift.lint]\npython='python3'\nshellcheck='shellcheck'\nshell_severity='error'\nshell_directories=['']\nshell_exclude=[]\npython_exclude=[]\n";

    #[test]
    fn real_compilers_detect_source_mutations_without_executing_python_and_refuse_empty_or_missing_tools(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir_all(temp.path().join("usr/share/mios"))?;
        let policy = temp.path().join("usr/share/mios/mios.toml");
        std::fs::write(&policy, POLICY)?;
        for args in [vec!["init", "-q"], vec!["add", "usr/share/mios/mios.toml"]] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(temp.path())
                .args(args)
                .status()?
                .success());
        }
        let ctx = DriftCtx::new(temp.path().into(), false);
        assert!(compiler_lint(&ctx, true).is_err());
        assert!(compiler_lint(&ctx, false).is_err());
        let python = temp.path().join("subject.py");
        let shell = temp.path().join("subject.sh");
        std::fs::write(
            &python,
            "open('SHOULD-NOT-EXECUTE', 'w').write('executed')\n",
        )?;
        std::fs::write(&shell, "#!/bin/bash\necho \"$HOME\"\n")?;
        assert!(Command::new("git")
            .arg("-C")
            .arg(temp.path())
            .args(["add", "subject.py", "subject.sh"])
            .status()?
            .success());
        assert!(compiler_lint(&ctx, true)?.contains("1 subject"));
        assert!(!temp.path().join("SHOULD-NOT-EXECUTE").exists());
        assert!(!temp.path().join("__pycache__").exists());
        assert!(compiler_lint(&ctx, false)?.contains("1 subject"));
        std::fs::write(&python, "def malformed(:\n")?;
        assert!(compiler_lint(&ctx, true)
            .is_err_and(|e| e.contains("subject.py") && e.contains("SyntaxError")));
        std::fs::write(&shell, "#!/bin/bash\nif then\n")?;
        assert!(compiler_lint(&ctx, false).is_err_and(|e| e.contains("subject.sh")));
        std::fs::write(
            &policy,
            POLICY.replace(
                "shellcheck='shellcheck'",
                "shellcheck='missing-mios-lint-compiler'",
            ),
        )?;
        assert!(compiler_lint(&ctx, false).is_err_and(|e| e.contains("Required lint compiler")));
        std::fs::write(
            &policy,
            POLICY.replace("shell_directories=['']", "shell_directories=['../outside']"),
        )?;
        assert!(compiler_lint(&ctx, false).is_err_and(|e| e.contains("Unconfined")));
        Ok(())
    }
}

#[cfg(test)]
mod eval_tests {
    use super::*;

    #[test]
    fn eval_safety_flags_eval_and_os_system_with_location_honours_td1_and_fails_thin_or_absent_corpus(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let ctx = DriftCtx::new(temp.path().into(), false);
        assert!(eval_safety(&ctx)
            .is_err_and(|e| e.contains("required source directory usr/libexec/mios is missing")));
        let dir = temp.path().join(VERB_DIR);
        std::fs::create_dir_all(dir.join("lib"))?;
        std::fs::create_dir_all(dir.join(".cache"))?;
        for index in 0..MIN_SHELL_BACKENDS {
            std::fs::write(
                dir.join(format!("verb-{index:02}")),
                "#!/usr/bin/env bash\necho ok # eval is only named in a comment\n# eval \"$1\"\n",
            )?;
        }
        // Not shell: PowerShell (the legacy "sh" substring matched "netsh") and Python.
        std::fs::write(
            dir.join("Setup-Proxy.ps1"),
            "# configures netsh portproxy\n$mode = 'eval'\n",
        )?;
        std::fs::write(
            dir.join("mios-model"),
            "#!/usr/bin/env python3\nmodel.eval()\n",
        )?;
        std::fs::write(dir.join("test_safety.py"), "import os\nos.system('ls')\n")?;
        std::fs::write(dir.join(".cache/stale.py"), "import os\nos.system('ls')\n")?;
        std::fs::write(
            dir.join("native.sh"),
            "\x7fELF\neval \"$1\"\nos.system('ls')\n",
        )?;
        assert!(eval_safety(&ctx)?.contains(&format!("{MIN_SHELL_BACKENDS} shell verb backend(s)")));
        std::fs::write(
            dir.join("verb-03"),
            "#!/bin/bash\ninputs=\"$(mios-resolver --emit=build-shell)\"\neval \"$inputs\"\n",
        )?;
        assert!(eval_safety(&ctx).is_err_and(|e| e.contains(
            "usr/libexec/mios/verb-03:3: eval in a shell verb backend: eval \"$inputs\""
        )));
        std::fs::write(dir.join("verb-03"), "#!/bin/bash\ninputs=\"$(mios-resolver --emit=build-shell)\"\n# TD-1: eval-safe, input=mios-resolver --emit=build-shell, not agent-controlled\neval \"$inputs\"\n")?;
        assert!(eval_safety(&ctx).is_ok());
        std::fs::write(dir.join("lib/helper.sh"), "run() {\n  eval \"$@\"\n}\n")?;
        assert!(
            eval_safety(&ctx).is_err_and(|e| e.contains("usr/libexec/mios/lib/helper.sh:2: eval"))
        );
        std::fs::remove_file(dir.join("lib/helper.sh"))?;
        std::fs::write(
            dir.join("lib/run.py"),
            "import os\n\nos.system(f'rm {path}')\n",
        )?;
        assert!(eval_safety(&ctx)
            .is_err_and(|e| e.contains("usr/libexec/mios/lib/run.py:3: os.system() is forbidden")));
        std::fs::remove_file(dir.join("lib/run.py"))?;
        std::fs::remove_file(dir.join("verb-00"))?;
        assert!(eval_safety(&ctx).is_err_and(|e| e.contains(&format!(
            "only {} shell verb backend(s)",
            MIN_SHELL_BACKENDS - 1
        ))));
        Ok(())
    }

    #[test]
    fn shell_backends_are_recognised_by_extension_or_first_line() {
        assert!(shell_backend("x.sh", ""));
        assert!(shell_backend("x", "#!/bin/sh -e"));
        assert!(shell_backend("x", "#!/usr/bin/env -S bash -euo pipefail"));
        assert!(!shell_backend("x", "#!/usr/bin/env python3"));
        assert!(!shell_backend("x.ps1", "# netsh portproxy helper"));
        assert!(!shell_backend("x", "#!/usr/bin/env pwsh"));
        assert!(shell_backend("x", "# shellcheck shell=bash"));
        assert!(shell_backend("x", "#!/bin/busybox sh"));
        assert!(shell_backend("x", "#!/bin/tcsh"));
        assert!(shell_backend("x", "#!/usr/bin/bash-5.2"));
        assert!(shell_backend("x", "#!/usr/bin/env -S -u HOME bash"));
        assert!(shell_backend("x", "#!/usr/bin/env -S 'bash' -e"));
        assert!(shell_backend("x", "#!/usr/bin/env nix-shell"));
    }

    #[cfg(unix)]
    #[test]
    fn eval_behind_a_link_or_in_any_unpruned_directory_is_found() {
        let temp = tempfile::tempdir().unwrap();
        let ctx = DriftCtx::new(temp.path().into(), false);
        let dir = temp.path().join(VERB_DIR);
        for sub in ["venv", "vendored", "nested/.git"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for index in 0..MIN_SHELL_BACKENDS {
            std::fs::write(dir.join(format!("v{index}")), "#!/bin/sh\necho ok\n").unwrap();
        }
        let bad = "#!/bin/sh\neval \"$1\"\n";
        // Pruned: third-party payload and a nested checkout; a dangling link has no content.
        std::fs::write(dir.join("vendored/x"), bad).unwrap();
        std::fs::write(dir.join("nested/x"), bad).unwrap();
        std::os::unix::fs::symlink("nowhere", dir.join("dangling")).unwrap();
        assert!(eval_safety(&ctx).is_ok());
        std::fs::write(dir.join("venv/x"), bad).unwrap();
        std::fs::write(temp.path().join("outside"), bad).unwrap();
        std::os::unix::fs::symlink("../../../outside", dir.join("linked")).unwrap();
        let text = eval_safety(&ctx).unwrap_err();
        assert!(
            text.contains("usr/libexec/mios/linked:2: eval")
                && text.contains("usr/libexec/mios/venv/x:2: eval"),
            "{text}"
        );
    }
}

#[cfg(test)]
mod empty_subject_tests {
    use super::*;
    use std::path::Path;

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn passes(check: &dyn Check, root: &Path) -> bool {
        matches!(
            check.run(&DriftCtx::new(root.into(), false)),
            Verdict::Pass(_)
        )
    }

    #[test]
    fn zero_byte_shell_backends_do_not_meet_the_floor() {
        let temp = tempfile::tempdir().unwrap();
        for i in 0..MIN_SHELL_BACKENDS {
            put(temp.path(), &format!("usr/libexec/mios/v{i}.sh"), "");
        }
        assert!(!passes(&CLIEvalSafetyCheck, temp.path()));
        for i in 0..MIN_SHELL_BACKENDS {
            put(
                temp.path(),
                &format!("usr/libexec/mios/v{i}.sh"),
                "#!/bin/sh\necho ok\n",
            );
        }
        assert!(passes(&CLIEvalSafetyCheck, temp.path()));
    }

    /// `check_python_lint` runs the SSOT `[drift.lint].python` compiler on every
    /// tracked Python file. The fixture names a stand-in by absolute path: it
    /// accepts only `-c <compile program> <file>`, records that it ran, and
    /// exits 1 on a file carrying the planted marker -- the compiler's exit
    /// contract. This proves the wiring and the exit-to-verdict mapping, not
    /// CPython's parser (the real-compiler test above covers that).
    #[cfg(unix)]
    #[test]
    fn python_lint_check_maps_the_ssot_compiler_exit_both_ways() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let tools = tempfile::tempdir().unwrap();
        let root = temp.path();
        let compiler = tools.path().join("python-stand-in");
        let marker = tools.path().join(".fake-ran");
        std::fs::write(
            &compiler,
            format!(
                "#!/bin/sh\n\
                 if [ \"$#\" -ne 3 ] || [ \"$1\" != -c ]; then echo \"unexpected arguments: $*\" >&2; exit 64; fi\n\
                 case \"$2\" in *'compile(open(sys.argv[1]'*) ;; *) echo \"unexpected program: $2\" >&2; exit 64;; esac\n\
                 : > '{}'\n\
                 if grep -q PLANTED_SYNTAX_DEFECT \"$3\"; then echo 'SyntaxError: planted defect' >&2; exit 1; fi\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
        put(
            root,
            "usr/share/mios/mios.toml",
            &format!(
                "[drift.lint]\npython='{}'\nshellcheck='shellcheck'\nshell_severity='error'\nshell_directories=['']\nshell_exclude=[]\npython_exclude=[]\n",
                compiler.display()
            ),
        );
        put(root, "subject.py", "x = 1\n");
        put(root, "notes.txt", "not python\n");
        for args in [vec!["init", "-q"], vec!["add", "."]] {
            assert!(Command::new("git")
                .arg("-C")
                .arg(root)
                .args(args)
                .status()
                .unwrap()
                .success());
        }
        let ctx = DriftCtx::new(root.into(), false);
        let verdict = PythonCompileLintCheck.run(&ctx);
        assert!(marker.exists(), "stand-in compiler never ran: {verdict:?}");
        assert!(
            matches!(verdict, Verdict::Pass(ref t) if t.contains("Python syntax compiler: 1 subject")),
            "{verdict:?}"
        );
        put(root, "subject.py", "PLANTED_SYNTAX_DEFECT = (\n");
        let verdict = PythonCompileLintCheck.run(&ctx);
        assert!(
            matches!(verdict, Verdict::Fail(ref t) if t.contains("subject.py") && t.contains("SyntaxError: planted defect")),
            "{verdict:?}"
        );
    }
}
