// AI-hint: ShellCheck gate over the SSOT [drift.lint] shell subjects: repo-wide at shell_severity, files changed since the ratchet base at shell_changed_severity; a missing tool fails closed.
// AI-related: automation/lint-shell.sh, usr/share/mios/mios.toml, src/mios-rs/miosd/src/drift/security.rs
use crate::Report;
use std::path::Path;
use std::process::Command;

const CHECK: &str = "shell-lint";
const SEVERITIES: [&str; 4] = ["error", "warning", "info", "style"];

struct Policy {
    tool: String,
    severity: String,
    changed_severity: String,
    bases: Vec<String>,
    directories: Vec<String>,
    exclude: Vec<String>,
}

fn policy(root: &Path) -> Result<Policy, String> {
    let text = std::fs::read_to_string(root.join("usr/share/mios/mios.toml"))
        .map_err(|_| "usr/share/mios/mios.toml is unreadable".to_string())?;
    let doc: toml::Value =
        toml::from_str(&text).map_err(|e| format!("mios.toml does not parse: {e}"))?;
    let lint = doc
        .get("drift")
        .and_then(|d| d.get("lint"))
        .ok_or("mios.toml has no [drift.lint]")?;
    let word = |key: &str| {
        lint.get(key)
            .and_then(toml::Value::as_str)
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string)
            .ok_or(format!("[drift.lint].{key} is missing or empty"))
    };
    let list = |key: &str| -> Result<Vec<String>, String> {
        lint.get(key)
            .and_then(toml::Value::as_array)
            .ok_or(format!("[drift.lint].{key} is missing"))?
            .iter()
            .map(|v| v.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .ok_or(format!("[drift.lint].{key} holds a non-string"))
    };
    let p = Policy {
        tool: word("shellcheck")?,
        severity: word("shell_severity")?,
        changed_severity: word("shell_changed_severity")?,
        bases: list("ratchet_bases")?,
        directories: list("shell_directories")?,
        exclude: list("shell_exclude")?,
    };
    for s in [&p.severity, &p.changed_severity] {
        if !SEVERITIES.contains(&s.as_str()) {
            return Err(format!(
                "[drift.lint] severity {s:?} is not a ShellCheck level"
            ));
        }
    }
    for path in p.directories.iter().chain(&p.exclude) {
        if path.starts_with('/') || path.contains('\\') || path.split('/').any(|x| x == "..") {
            return Err(format!("unconfined [drift.lint] path: {path}"));
        }
    }
    Ok(p)
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .map_err(|_| "git is unavailable".to_string())?;
    if !out.status.success() {
        return Err(format!("git {} failed", args.join(" ")));
    }
    String::from_utf8(out.stdout).map_err(|_| "git printed a non-UTF-8 path".to_string())
}

/// Tracked shell sources in an SSOT directory: `*.sh` or a bash/sh shebang.
fn subjects(root: &Path, p: &Policy) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    for path in git(root, &["ls-files", "-z"])?
        .split('\0')
        .filter(|s| !s.is_empty())
    {
        if p.exclude.iter().any(|e| e == path) {
            continue;
        }
        let parent = path.rsplit_once('/').map_or("", |(d, _)| d);
        if !p.directories.iter().any(|d| d == parent) {
            continue;
        }
        let absolute = root.join(path);
        // A tracked symlink is linted where its target lives (a systemd mask points at /dev/null).
        if std::fs::symlink_metadata(&absolute).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        let data =
            std::fs::read(&absolute).map_err(|_| format!("tracked subject unreadable: {path}"))?;
        let first = data.split(|b| *b == b'\n').next().unwrap_or_default();
        let shebang = String::from_utf8_lossy(first);
        let shell = shebang.starts_with("#!")
            && (shebang.contains("bash") || shebang.ends_with("/sh") || shebang.ends_with(" sh"));
        if path.ends_with(".sh") || shell {
            files.push(path.to_string());
        }
    }
    if files.is_empty() {
        return Err(
            "no shell subject in the [drift.lint] directories; an empty census is not a pass"
                .into(),
        );
    }
    Ok(files)
}

/// One ShellCheck pass; a finding per line (gcc format), an unrunnable tool is an error.
fn shellcheck(
    root: &Path,
    tool: &str,
    severity: &str,
    files: &[String],
) -> Result<Vec<String>, String> {
    if files.is_empty() {
        return Ok(Vec::new());
    }
    let out = Command::new(tool)
        .arg(format!("--severity={severity}"))
        .arg("--format=gcc")
        .arg("--")
        .args(files)
        .current_dir(root)
        .output()
        .map_err(|_| format!("required ShellCheck is unavailable: {tool}"))?;
    match out.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(1) => {
            let findings: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| format!("{severity}: {l}"))
                .collect();
            if findings.is_empty() {
                return Err("ShellCheck failed (exit 1) but printed no finding".to_string());
            }
            Ok(findings)
        }
        code => Err(format!("ShellCheck could not run (exit {code:?})")),
    }
}

/// The first ratchet base that names a commit; an explicit override that does not is an error.
fn base(root: &Path, p: &Policy, explicit: Option<String>) -> Result<Option<String>, String> {
    let names = |r: &str| {
        git(
            root,
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{r}^{{commit}}"),
            ],
        )
        .is_ok()
    };
    if let Some(b) = explicit.filter(|b| !b.is_empty()) {
        return if names(&b) {
            Ok(Some(b))
        } else {
            Err(format!(
                "MIOS_RATCHET_BASE={b} does not name a commit in this checkout"
            ))
        };
    }
    Ok(p.bases.iter().find(|b| names(b)).cloned())
}

fn run(root: &Path, explicit_base: Option<String>) -> Result<Report, String> {
    let p = policy(root)?;
    let all = subjects(root, &p)?;
    let mut findings = shellcheck(root, &p.tool, &p.severity, &all)?;
    let summary = match base(root, &p, explicit_base)? {
        Some(b) => {
            let changed: Vec<String> = git(
                root,
                &["diff", "--name-only", "-z", "--diff-filter=ACMRT", &b],
            )?
            .split('\0')
            .filter(|f| all.iter().any(|s| s == f))
            .map(str::to_string)
            .collect();
            findings.extend(shellcheck(root, &p.tool, &p.changed_severity, &changed)?);
            format!(
                "{} shell subject(s) clean at {}; {} changed since {b} clean at {}",
                all.len(),
                p.severity,
                changed.len(),
                p.changed_severity
            )
        }
        None => format!(
            "{} shell subject(s) clean at {}; changed-file pass NOT run: no ratchet base resolves",
            all.len(),
            p.severity
        ),
    };
    Ok(Report {
        check: CHECK.into(),
        ok: findings.is_empty(),
        could_not_run: None,
        summary,
        findings,
    })
}

pub fn check(root: &Path) -> Report {
    run(root, std::env::var("MIOS_RATCHET_BASE").ok()).unwrap_or_else(|why| Report {
        check: CHECK.into(),
        ok: false,
        could_not_run: Some(why),
        summary: String::new(),
        findings: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const POLICY: &str = "[drift.lint]\nshellcheck = \"shellcheck\"\nshell_severity = \"error\"\n\
                          shell_changed_severity = \"warning\"\nratchet_bases = [\"HEAD~1\"]\n\
                          shell_directories = [\"\", \"bin\"]\nshell_exclude = [\"bin/skip.sh\"]\n";
    const BROKEN: &str = "#!/bin/bash\nif [ ; then\n";
    const UNUSED: &str = "#!/bin/bash\nunused=1\n";

    fn git_in(root: &Path, args: &[&str]) {
        let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(who)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn commit(root: &Path) {
        git_in(root, &["add", "."]);
        git_in(root, &["commit", "-qm", "a"]);
    }

    /// One commit: two shell subjects, and what is excluded, outside or not shell.
    fn repo(policy: &str) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (rel, body) in [
            ("usr/share/mios/mios.toml", policy),
            ("top.sh", "#!/bin/bash\necho ok\n"),
            ("bin/tool", "#!/usr/bin/env bash\necho ok\n"),
            ("bin/skip.sh", BROKEN),
            ("bin/data.txt", "not shell\n"),
            ("other/elsewhere.sh", BROKEN),
        ] {
            put(dir.path(), rel, body);
        }
        git_in(dir.path(), &["init", "-q"]);
        commit(dir.path());
        dir
    }

    fn put(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// Ok: each finding starts with the text at its place, and the summary holds the last
    /// field. Err: the check could not run, for that reason.
    type Want = Result<(&'static [&'static str], &'static str), &'static str>;

    #[test]
    fn selects_the_ssot_subjects_and_names_what_shellcheck_finds() {
        struct Case(
            &'static str,
            (&'static str, &'static str),
            fn(&Path),
            Option<&'static str>,
            Want,
        );
        const NONE: (&str, &str) = ("", "");
        const TOOL: &str = "shellcheck = \"shellcheck\"";
        const DIRS: &str = "[\"\", \"bin\"]";
        let cases = [
            Case("two clean subjects, no base", NONE, |_| {}, None, Ok((&[], "2 shell subject(s) clean at error; changed-file pass NOT run: no ratchet base resolves"))),
            Case("a broken subject", NONE, |r| put(r, "top.sh", BROKEN), None, Ok((&["error: top.sh:2:"], ""))),
            Case("a broken subject without the .sh name", NONE, |r| put(r, "bin/tool", BROKEN), None, Ok((&["error: bin/tool:2:"], ""))),
            Case("a warning in an unchanged subject", NONE, |r| { put(r, "top.sh", UNUSED); commit(r) }, Some("HEAD"), Ok((&[], "2 shell subject(s) clean at error; 0 changed since HEAD clean at warning"))),
            Case("a warning in a changed subject", NONE, |r| put(r, "top.sh", UNUSED), Some("HEAD"), Ok((&["warning: top.sh:2:"], ""))),
            Case("the first base that resolves", NONE, |r| { put(r, "top.sh", UNUSED); commit(r) }, None, Ok((&["warning: top.sh:2:"], "1 changed since HEAD~1"))),
            Case("an empty override", NONE, |_| {}, Some(""), Ok((&[], "NOT run"))),
            Case("an override that names nothing", NONE, |_| {}, Some("no-such-base"), Err("MIOS_RATCHET_BASE=no-such-base does not name a commit in this checkout")),
            Case("no tool", (TOOL, "shellcheck = \"missing-mios-shellcheck\""), |_| {}, None, Err("required ShellCheck is unavailable: missing-mios-shellcheck")),
            Case("a tool that fails without a finding", (TOOL, "shellcheck = \"false\""), |_| {}, None, Err("ShellCheck failed (exit 1) but printed no finding")),
            Case("no subject in the directories", (DIRS, "[\"nowhere\"]"), |_| {}, None, Err("an empty census is not a pass")),
            Case("a directory outside the tree", (DIRS, "[\"../outside\"]"), |_| {}, None, Err("unconfined [drift.lint] path: ../outside")),
            Case("an absolute exclusion", ("[\"bin/skip.sh\"]", "[\"/bin/skip.sh\"]"), |_| {}, None, Err("unconfined [drift.lint] path: /bin/skip.sh")),
            Case("a severity ShellCheck does not know", ("\"warning\"", "\"loud\""), |_| {}, None, Err("[drift.lint] severity \"loud\" is not a ShellCheck level")),
            Case("an empty tool name", (TOOL, "shellcheck = \" \""), |_| {}, None, Err("[drift.lint].shellcheck is missing or empty")),
            Case("no list of directories", ("shell_directories", "other"), |_| {}, None, Err("[drift.lint].shell_directories is missing")),
            Case("a list with a number in it", (DIRS, "[1]"), |_| {}, None, Err("[drift.lint].shell_directories holds a non-string")),
            Case("no table", ("[drift.lint]", "[other]"), |_| {}, None, Err("mios.toml has no [drift.lint]")),
            Case("an SSOT that does not parse", ("[drift.lint]", "[[["), |_| {}, None, Err("mios.toml does not parse")),
            Case("no SSOT", NONE, |r| fs::remove_file(r.join("usr/share/mios/mios.toml")).unwrap(), None, Err("usr/share/mios/mios.toml is unreadable")),
            Case("a tracked subject that is gone", NONE, |r| fs::remove_file(r.join("top.sh")).unwrap(), None, Err("tracked subject unreadable: top.sh")),
            Case("no git checkout", NONE, |r| fs::remove_dir_all(r.join(".git")).unwrap(), None, Err("git ls-files -z failed")),
            #[cfg(unix)]
            Case("a tracked link", NONE, |r| { std::os::unix::fs::symlink("gone", r.join("bin/link.sh")).unwrap(); commit(r) }, None, Ok((&[], "2 shell subject(s)"))),
        ];
        let mut bad = Vec::new();
        for Case(name, (from, to), plant, base, want) in cases {
            assert!(POLICY.contains(from), "{name}: {from} is not in the policy");
            let dir = repo(&POLICY.replacen(from, to, 1));
            plant(dir.path());
            let got =
                run(dir.path(), base.map(str::to_string)).map(|r| (r.ok, r.findings, r.summary));
            let as_wanted = match (&got, &want) {
                (Ok((ok, found, summary)), Ok((starts, says))) => {
                    *ok == starts.is_empty()
                        && summary.contains(says)
                        && (found.is_empty() == starts.is_empty())
                        && found
                            .iter()
                            .all(|f| starts.iter().any(|s| f.starts_with(s)))
                }
                (Err(why), Err(says)) => why.contains(says),
                _ => false,
            };
            if !as_wanted {
                bad.push(format!("{name}: want {want:?}, got {got:?}"));
            }
        }
        let dir = repo(POLICY);
        let chosen = subjects(dir.path(), &policy(dir.path()).unwrap());
        if chosen != Ok(vec!["bin/tool".to_string(), "top.sh".to_string()]) {
            bad.push(format!("the subjects of the clean repo: {chosen:?}"));
        }
        // The shipped policy reads, and lints every directory that holds the tree's own shell.
        match policy(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")) {
            Ok(shipped) => {
                for dir in [
                    "automation",
                    "tools",
                    "installation",
                    "tests",
                    "usr/lib/mios",
                    "usr/libexec/mios",
                ] {
                    if !shipped.directories.iter().any(|d| d == dir) {
                        bad.push(format!("shipped policy: {dir} is not linted"));
                    }
                }
            }
            Err(why) => bad.push(format!("shipped policy: {why}")),
        }
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
