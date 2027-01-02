// AI-hint: Checks that keep the gate itself honest: declared test and templates whose scaffolds conform.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_new.rs, src/mios-rs/mios-runtime/src/port/check_template_conformance.rs
use super::support::{
    at, native_bin, repr, repr_str, ssot, strings, text_lossy, tool_present, under, walk, Check,
    Walk, SSOT,
};
use regex::Regex;
use std::path::Path;
use std::process::Command;

pub const CHECKS: &[super::Named] = &[
    ("skip-list-covered", |c| {
        skip_list_covered(&c.root).unwrap_or_else(Check::cannot_run)
    }),
    ("template-self-conformance", |c| {
        let env = |name: &str| std::env::var_os(name);
        let miosd = native_bin(&c.root, "miosd", "MIOS_MIOSD_BIN", env, Path::new("/"));
        template_self_conformance(&c.root, miosd.as_deref()).unwrap_or_else(Check::cannot_run)
    }),
];
pub const TOOLS: &[super::Tool] = &[];

const TEMPLATES: &str = "usr/share/mios/templates";
/// Fewer template files than this means the corpus was emptied, not graded.
const MIN_TEMPLATES: usize = 20;

fn regex(pattern: &str) -> Result<Regex, String> {
    Regex::new(pattern).map_err(|e| e.to_string())
}

fn skip_list_covered(root: &Path) -> Result<Check, String> {
    if !root.join(SSOT).is_file() {
        return Err("a required SSOT file is missing, so nothing was compared".into());
    }
    let ssot = ssot(root)?;
    let suites = at(&ssot, "ci.globs.agent-pipe");
    let key = |name: &str| suites.and_then(|s| s.get(name));
    let named = |name: &str| key(name)?.as_str().filter(|v| !v.is_empty());

    let mut findings = Vec::new();
    if let (Some(dir), Some(glob)) = (named("dir"), named("glob")) {
        let none = toml::Value::Array(Vec::new());
        let skip = key("skip")
            .filter(|s| s.as_str() != Some(""))
            .unwrap_or(&none);
        let reason = key("skip_reason");
        let unexplained = reason.is_none_or(|r| r.as_str().is_some_and(|r| r.trim().is_empty()));
        match skip.as_array() {
            None => findings.push("[ci.globs.agent-pipe].skip is not a list".to_owned()),
            Some(skip) => {
                if !skip.is_empty() && unexplained {
                    findings.push("[ci.globs.agent-pipe].skip carries no skip_reason".to_owned());
                }
                let pattern = glob::Pattern::new(glob).ok();
                for entry in skip {
                    let is_suite = entry.as_str().is_some_and(|file| {
                        pattern.as_ref().is_some_and(|p| p.matches(file))
                            && root.join(dir).join(file).is_file()
                    });
                    if !is_suite {
                        findings.push(format!(
                            "[ci.globs.agent-pipe].skip names {}, which is no {dir}/{glob} suite -- a stale skip would exempt the next suite given that name",
                            repr(entry)
                        ));
                    }
                }
            }
        }
    } else {
        findings.push("[ci.globs.agent-pipe] is absent or names no dir/glob -- the agent-pipe suites would run in no tier".to_owned());
    }

    for workflow in [
        ".github/workflows/mios-ci.yml",
        ".forgejo/workflows/build-mios.yml",
    ] {
        let path = root.join(workflow);
        if !path.is_file() {
            continue;
        }
        let text = text_lossy(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if text.contains("SKIP=") {
            findings.push(format!(
                "{workflow} carries an inline SKIP= list, which shadows [ci.globs.agent-pipe].skip"
            ));
        }
    }
    Ok(Check::of(
        findings,
        "the skip list is SSOT-owned and no workflow shadows it",
    ))
}

/// Success, stdout and stderr of `command`, and how it ended when it said nothing.
fn run(command: &mut Command) -> Result<(bool, String, String, String), String> {
    let out = command
        .output()
        .map_err(|e| format!("{} could not be run: {e}", command.get_program().display()))?;
    let silent = format!("exit {}, no diagnostic", out.status.code().unwrap_or(-1));
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    Ok((
        out.status.success(),
        text(&out.stdout),
        text(&out.stderr),
        silent,
    ))
}

/// What a scaffold the grader never walks lacks of its template's own header and marker rules.
fn unwalked(rules: Option<&toml::Value>, dir: &Path, printed: &str) -> Result<Vec<String>, String> {
    let mut text = String::new();
    for file in walk(dir, Walk::default()) {
        text += &text_lossy(&file).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    if text.is_empty() {
        text = printed.to_owned();
    }
    if text.trim().is_empty() {
        return Ok(vec!["the scaffold is empty".into()]);
    }
    let rule = |key: &str| rules.and_then(|rules| rules.get(key));
    let header = rule("required_header").and_then(toml::Value::as_bool);
    let mut lacks = Vec::new();
    if header.unwrap_or(true) && !regex(r"AI-hint:[ \t]*\S")?.is_match(&text) {
        lacks.push("Missing AI-hint header".to_owned());
    }
    let markers = rules.map(|rules| strings(rules, "required_markers"));
    for marker in markers.unwrap_or_default() {
        if !text.contains(&marker) {
            lacks.push(format!("Missing required body marker '{marker}'"));
        }
    }
    Ok(lacks)
}

fn template_self_conformance(root: &Path, miosd: Option<&Path>) -> Result<Check, String> {
    let root = std::path::absolute(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let corpus = root.join(TEMPLATES);
    let tools = root.join("usr/libexec/mios");
    let (scaffolder, grader) = ("mios-new", "check-template-conformance");
    let mut missing = Vec::new();
    if !corpus.is_dir() {
        missing.push(TEMPLATES.to_owned());
    }
    if !root.join(SSOT).is_file() {
        missing.push(SSOT.to_owned());
    }
    for tool in [scaffolder, grader].map(|name| tools.join(name)) {
        if !tool_present(&root, &tool) {
            missing.push(under(&tool, &root));
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "template self-conformance subject missing: {}",
            missing.join(", ")
        ));
    }
    let miosd = miosd.ok_or(
        "miosd is not built, so no template was scaffolded -- build it: cd src/mios-rs && cargo build --release -p miosd",
    )?;

    let mut templates: Vec<String> = std::fs::read_dir(&corpus)
        .map_err(|e| format!("{}: {e}", corpus.display()))?
        .flatten()
        .filter(|entry| entry.path().is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| !name.starts_with('.'))
        .collect();
    if templates.len() < MIN_TEMPLATES {
        return Err(format!(
            "template corpus is {} file(s); the canonical set is far larger, so this run examined an incomplete corpus",
            templates.len()
        ));
    }
    templates.sort();
    templates.retain(|name| name != "conformance-grandfathered.list" && name != "PLACEHOLDERS.md");

    // Both tools read the settings of this tree, whichever checkout miosd was built in.
    let start = |tool: &str| {
        let mut command = Command::new(miosd);
        command
            .args(["run", tool])
            .env("MIOS_TOML_ROOT", &root)
            .env("MIOS_VENDOR_TOML", root.join(SSOT));
        command
    };
    let settings = ssot(&root)?;
    let walked = regex(r"\bchecked=[1-9]")?;
    let mut findings = Vec::new();
    let mut notes = Vec::new();
    let (mut scaffolded, mut accepted) = (0, 0);
    for template in &templates {
        // One root per template: match patterns anchor at the root, and two types can claim one
        // destination.
        let scaffold = tempfile::tempdir().map_err(|e| format!("no scratch directory: {e}"))?;
        // The scaffolder prefers installed templates unless told otherwise.
        let (ok, stdout, stderr, silent) = run(start(scaffolder)
            .args([template, "testmock"])
            .env("MIOS_DRIFT_CHECK_ROOT", scaffold.path())
            .env("MIOS_TEMPLATES_DIR", &corpus))?;
        if !ok {
            let said = if stderr.is_empty() { stdout } else { stderr };
            let said = Some(said.trim()).filter(|s| !s.is_empty());
            findings.push(format!(
                "Template {} failed to scaffold: {}",
                repr_str(template),
                said.unwrap_or(&silent)
            ));
            continue;
        }
        scaffolded += 1;
        let printed = stdout;

        // The grader lists files with git where it can, and an outer repository, such as one at /,
        // tracks nothing here. A strict run fails on a type it never walks; those are read below.
        let place = scaffold.path().canonicalize();
        let place = place.map_err(|e| format!("{}: {e}", scaffold.path().display()))?;
        let (ok, stdout, stderr, silent) = run(start(grader)
            .arg("--root")
            .arg(&place)
            .args(["--max-unconforming", "0"])
            .env("MIOS_THEME_ROOT", &root)
            .env("GIT_CEILING_DIRECTORIES", place.parent().unwrap_or(&place))
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("CI")
            .env_remove("MIOS_STRICT")
            .env_remove("MIOS_DRIFT_REQUIRE_TOOLS"))?;
        if ok && walked.is_match(&stdout) {
            accepted += 1;
            continue;
        }
        let lacks;
        let said = stdout + &stderr;
        let mut detail: Vec<_> = said
            .lines()
            .filter(|l| l.contains(": Missing") || l.contains("Out-of-order"))
            .map(str::trim)
            .collect();
        if ok {
            let rules = settings.get("templates").and_then(|t| t.get(template));
            lacks = unwalked(rules, &place, &printed)?;
            detail = lacks.iter().map(String::as_str).collect();
            if detail.is_empty() {
                notes.push(format!(
                    "template {} scaffolds nothing the conformance check reads, so only its header and markers were checked",
                    repr_str(template)
                ));
            }
        } else if detail.is_empty() {
            detail.push(
                Some(said.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&silent),
            );
        }
        findings.extend(detail.iter().map(|line| {
            format!(
                "template {} scaffolds a non-conforming file: {line}",
                repr_str(template)
            )
        }));
    }
    if scaffolded == 0 {
        return Err(format!(
            "no template scaffolded, so nothing was examined: {}",
            findings
                .first()
                .map_or("no template in the corpus", String::as_str)
        ));
    }
    if accepted == 0 && findings.is_empty() {
        return Err(
            "the conformance check read none of the scaffolds, so nothing was examined".into(),
        );
    }
    let summary =
        format!("{accepted} template(s) scaffold to a file the conformance check accepts");
    Ok(Check {
        notes,
        ..Check::of(findings, summary)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, SystemTime};

    fn put(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// Findings and notes of a check, or why it could not run.
    fn outcome(check: Result<Check, String>) -> Result<(Vec<String>, Vec<String>), String> {
        let check = check?;
        match check.cannot_run {
            Some(why) => Err(why),
            None => Ok((check.findings, check.notes)),
        }
    }

    fn report(failed: Vec<String>) {
        assert!(
            failed.is_empty(),
            "{} row(s) failed:\n{}",
            failed.len(),
            failed.join("\n")
        );
    }

    const SUITES: &str = "[ci.globs.agent-pipe]\ndir = \"d\"\nglob = \"test_*.py\"\n";

    #[test]
    fn a_skip_needs_a_suite_and_a_reason() {
        type Row = (
            &'static str,
            Vec<(&'static str, String)>,
            Result<Vec<String>, &'static str>,
        );
        let suites = |more: &str| {
            vec![
                (SSOT, format!("{SUITES}{more}")),
                ("d/test_a.py", String::new()),
                ("d/b.py", String::new()),
            ]
        };
        let with = |mut files: Vec<(&'static str, String)>, file, text: &str| {
            files.push((file, text.to_owned()));
            files
        };
        let found = |lines: &[&str]| Ok(lines.iter().map(|l| (*l).to_owned()).collect());

        let stale = |file: &str| {
            Ok(vec![format!("[ci.globs.agent-pipe].skip names {file}, which is no d/test_*.py suite -- a stale skip would exempt the next suite given that name")])
        };
        let no_suites = "[ci.globs.agent-pipe] is absent or names no dir/glob -- the agent-pipe suites would run in no tier";
        let unexplained = "[ci.globs.agent-pipe].skip carries no skip_reason";
        let (github, forgejo) = (
            ".github/workflows/mios-ci.yml",
            ".forgejo/workflows/build-mios.yml",
        );
        let explained = "skip = [\"test_a.py\"]\nskip_reason = \"why\"\n";

        let rows: Vec<Row> = vec![
            ("an explained skip of a suite", with(suites(explained), github, "run: x\n"), found(&[])),
            ("nothing skipped", suites("skip = []\n"), found(&[])),
            ("an unexplained skip", suites("skip = [\"test_a.py\"]\nskip_reason = \" \"\n"), found(&[unexplained])),
            ("a skip that is gone", suites("skip = [\"test_gone.py\"]\nskip_reason = \"why\"\n"), stale("'test_gone.py'")),
            ("a skip that is no suite", suites("skip = [\"b.py\"]\nskip_reason = \"why\"\n"), stale("'b.py'")),
            ("a skip that is no name", suites("skip = [3]\nskip_reason = \"why\"\n"), stale("3")),
            ("a skip that is no list", suites("skip = \"test_a.py\"\n"), found(&["[ci.globs.agent-pipe].skip is not a list"])),
            ("a skip list in each workflow", with(with(suites(explained), github, "run: SKIP=a x\n"), forgejo, "# SKIP=a\n"), found(&[
                ".github/workflows/mios-ci.yml carries an inline SKIP= list, which shadows [ci.globs.agent-pipe].skip",
                ".forgejo/workflows/build-mios.yml carries an inline SKIP= list, which shadows [ci.globs.agent-pipe].skip",
            ])),
            ("no agent-pipe table", vec![(SSOT, String::new())], found(&[no_suites])),
            ("an agent-pipe table without a glob", vec![(SSOT, "[ci.globs.agent-pipe]\ndir = \"d\"\n".into())], found(&[no_suites])),
            ("no settings file", vec![], Err("a required SSOT file is missing, so nothing was compared")),
        ];
        let mut failed = Vec::new();
        for (name, files, want) in rows {
            let tmp = tempfile::tempdir().unwrap();
            for (file, text) in &files {
                put(tmp.path(), file, text);
            }
            let got = outcome(skip_list_covered(tmp.path())).map(|(findings, _)| findings);
            if got != want.clone().map_err(str::to_owned) {
                failed.push(format!("{name}: got {got:?}, want {want:?}"));
            }
        }
        report(failed);
    }

    #[test]
    fn miosd_is_found_where_the_gate_script_looks() {
        const RELEASE: &str = "src/mios-rs/target/release/miosd";
        const MUSL: &str = "src/mios-rs/target/x86_64-unknown-linux-musl/release/miosd";
        const DEBUG: &str = "src/mios-rs/target/debug/miosd";
        const INSTALLED: &str = "sys/usr/bin/miosd";
        const NATIVE: &str = "MIOS_NATIVE_BIN_DIR";
        const NAMED: &str = "MIOS_MIOSD_BIN";
        // The files are written oldest first; a leading '-' is a file that cannot be run.
        type Row = (
            &'static str,
            &'static [&'static str],
            &'static [(&'static str, &'static str)],
            Option<&'static str>,
        );
        let rows: &[Row] = &[
            (
                "the named directory comes first",
                &["n/miosd", "own", RELEASE],
                &[(NATIVE, "n"), (NAMED, "own")],
                Some("n/miosd"),
            ),
            (
                "the named directory settles it",
                &["n/mios-gate", "own", RELEASE, INSTALLED],
                &[(NATIVE, "n"), (NAMED, "own")],
                None,
            ),
            (
                "then the named program",
                &["own", RELEASE],
                &[(NATIVE, ""), (NAMED, "own")],
                Some("own"),
            ),
            (
                "a named program that cannot be run",
                &["-own", RELEASE],
                &[(NAMED, "own")],
                Some(RELEASE),
            ),
            (
                "then the newest build",
                &[RELEASE, DEBUG, MUSL, INSTALLED],
                &[(NAMED, "")],
                Some(MUSL),
            ),
            (
                "a newest build that is older by profile",
                &[MUSL, RELEASE, DEBUG],
                &[],
                Some(DEBUG),
            ),
            (
                "a build that cannot be run",
                &[RELEASE, "-src/mios-rs/target/debug/miosd"],
                &[],
                Some(RELEASE),
            ),
            (
                "then the installed one",
                &[INSTALLED, "sys/usr/libexec/mios/miosd"],
                &[],
                Some("sys/usr/libexec/mios/miosd"),
            ),
            (
                "a build of the other workspace",
                &["tools/native/target/debug/miosd", INSTALLED],
                &[],
                Some("tools/native/target/debug/miosd"),
            ),
            (
                "only in /opt/mios/bin",
                &["sys/opt/mios/bin/miosd"],
                &[],
                Some("sys/opt/mios/bin/miosd"),
            ),
            ("only in /usr/bin", &[INSTALLED], &[], Some(INSTALLED)),
            (
                "nowhere",
                &["src/mios-rs/target/release/mios-gate"],
                &[],
                None,
            ),
        ];
        let mut failed = Vec::new();
        for (name, files, env, want) in rows {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            for (age, file) in files.iter().enumerate() {
                let (file, mode) = file
                    .strip_prefix('-')
                    .map_or((*file, 0o755), |f| (f, 0o644));
                put(root, file, "");
                let made = SystemTime::UNIX_EPOCH + Duration::from_secs(age as u64 * 60);
                let handle = std::fs::File::open(root.join(file)).unwrap();
                handle.set_modified(made).unwrap();
                handle
                    .set_permissions(PermissionsExt::from_mode(mode))
                    .unwrap();
            }
            let env = |name: &str| {
                let (_, value) = env.iter().find(|(key, _)| *key == name)?;
                Some(if value.is_empty() {
                    OsString::new()
                } else {
                    root.join(value).into()
                })
            };
            let got = native_bin(root, "miosd", NAMED, env, &root.join("sys"));
            if got != want.map(|file| root.join(file)) {
                failed.push(format!("{name}: got {got:?}, want {want:?}"));
            }
        }
        report(failed);
    }

    /// Written by a child process: a descriptor left open for writing in this one would make
    /// running the script fail while other tests start programs.
    fn script(path: &Path, text: &str) {
        let write = r#"printf '#!/bin/sh\n%s\n' "$2" >"$1" && chmod +x "$1""#;
        let done = Command::new("sh")
            .args(["-c", write, "sh"])
            .arg(path)
            .arg(text)
            .status();
        assert!(done.unwrap().success());
    }

    #[test]
    fn every_template_must_scaffold_to_a_conforming_file() {
        const WRITE: &str = r##"echo "# AI-hint: mark" >"$MIOS_DRIFT_CHECK_ROOT/$1""##;
        const SETTINGS: &str = "[templates.t00]\nrequired_header = false\n[templates.t01]\nrequired_markers = [\"mark\"]\n";
        const ACCEPT: &str = r#"echo "[conformance] checked=1 unconforming=0 ceiling=0""#;
        const TOOLS: [&str; 2] = [
            "usr/libexec/mios/mios-new",
            "usr/libexec/mios/check-template-conformance",
        ];
        type Outcome = Result<(&'static [&'static str], &'static [&'static str]), &'static str>;
        // What is taken from a tree of enough templates, what each tool does, and findings with notes.
        type Row = (
            &'static str,
            &'static [&'static str],
            Option<(&'static str, &'static str)>,
            Outcome,
        );
        let rows: &[Row] = &[
            ("every scaffold conforms", &[], Some((WRITE, ACCEPT)), Ok((&[], &[]))),
            (
                "a failed scaffold, a missing header and a silent failure",
                &[],
                Some((
                    r#"[ "$1" != t00 ] || { echo boom >&2; exit 1; }; touch "$MIOS_DRIFT_CHECK_ROOT/$1""#,
                    r#"[ ! -e "$2/t01" ] || { echo noise; echo "    t01: Missing AI-hint" >&2; exit 1; }
[ ! -e "$2/t02" ] || exit 3
echo "[conformance] checked=1""#,
                )),
                Ok((
                    &[
                        "Template 't00' failed to scaffold: boom",
                        "template 't01' scaffolds a non-conforming file: t01: Missing AI-hint",
                        "template 't02' scaffolds a non-conforming file: exit 3, no diagnostic",
                    ],
                    &[],
                )),
            ),
            (
                "a marker out of order, and a failure said on stdout alone",
                &[],
                Some((
                    r#"[ "$1" != t00 ] || { echo "no template"; exit 1; }; touch "$MIOS_DRIFT_CHECK_ROOT/$1""#,
                    r#"[ ! -e "$2/t01" ] || { echo "t01: Out-of-order or missing required ordered marker"; exit 1; }
[ ! -e "$2/t02" ] || { echo "t02: CR or CRLF line ending"; exit 1; }
echo "[conformance] checked=1""#,
                )),
                Ok((
                    &[
                        "Template 't00' failed to scaffold: no template",
                        "template 't01' scaffolds a non-conforming file: t01: Out-of-order or missing required ordered marker",
                        "template 't02' scaffolds a non-conforming file: t02: CR or CRLF line ending",
                    ],
                    &[],
                )),
            ),
            (
                "a scaffold the grader does not read keeps its own rules",
                &[],
                Some((
                    r##"case $1 in t00) echo plain >"$MIOS_DRIFT_CHECK_ROOT/$1" ;; t01) echo "# AI-hint: mark" ;;
*) echo x >"$MIOS_DRIFT_CHECK_ROOT/$1" ;; esac"##,
                    r#"if [ -e "$2/t00" ]; then echo "Warning: skipped" >&2
elif [ -z "$(ls "$2")" ]; then echo "[conformance] checked=0 unconforming=0"
else echo "[conformance] checked=12 unconforming=0"; fi"#,
                )),
                Ok((
                    &[],
                    &[
                        "template 't00' scaffolds nothing the conformance check reads, so only its header and markers were checked",
                        "template 't01' scaffolds nothing the conformance check reads, so only its header and markers were checked",
                    ],
                )),
            ),
            (
                "a scaffold the grader does not read breaks its own rules",
                &[],
                Some((
                    r##"case $1 in t00) ;; t01) echo "# AI-hint: x" ;; t02) echo "# AI-hint:" ;; *) echo x ;; esac >"$MIOS_DRIFT_CHECK_ROOT/$1""##,
                    r#"[ -e "$2/t00" ] || [ -e "$2/t01" ] || [ -e "$2/t02" ] || echo "[conformance] checked=1""#,
                )),
                Ok((
                    &[
                        "template 't00' scaffolds a non-conforming file: the scaffold is empty",
                        "template 't01' scaffolds a non-conforming file: Missing required body marker 'mark'",
                        "template 't02' scaffolds a non-conforming file: Missing AI-hint header",
                    ],
                    &[],
                )),
            ),
            ("a grader that reads nothing", &[], Some((WRITE, "exit 0")), Err("the conformance check read none of the scaffolds, so nothing was examined")),
            ("nothing scaffolds", &[], Some(("exit 1", ACCEPT)), Err("no template scaffolded, so nothing was examined: Template 't00' failed to scaffold: exit 1, no diagnostic")),
            ("no miosd", &[], None, Err("miosd is not built, so no template was scaffolded -- build it: cd src/mios-rs && cargo build --release -p miosd")),
            ("an emptied corpus", &["usr/share/mios/templates/t00"], Some((WRITE, ACCEPT)), Err("template corpus is 19 file(s); the canonical set is far larger, so this run examined an incomplete corpus")),
            ("no settings", &[SSOT], Some((WRITE, ACCEPT)), Err("template self-conformance subject missing: usr/share/mios/mios.toml")),
            ("no tool", &TOOLS, Some((WRITE, ACCEPT)), Err("template self-conformance subject missing: usr/libexec/mios/mios-new, usr/libexec/mios/check-template-conformance")),
            ("no corpus", &[TEMPLATES], Some((WRITE, ACCEPT)), Err("template self-conformance subject missing: usr/share/mios/templates")),
        ];
        let mut failed = Vec::new();
        for (name, gone, stub, want) in rows {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path();
            let listed = ["conformance-grandfathered.list", "PLACEHOLDERS.md"].map(str::to_owned);
            for template in (0..MIN_TEMPLATES - 2)
                .map(|i| format!("t{i:02}"))
                .chain(listed)
            {
                put(root, &format!("{TEMPLATES}/{template}"), "");
            }
            put(root, &format!("{TEMPLATES}/.hidden"), "");
            put(root, SSOT, SETTINGS);
            for tool in TOOLS {
                put(root, tool, "");
            }
            for path in gone.iter().map(|path| root.join(path)) {
                let removed = if path.is_dir() {
                    std::fs::remove_dir_all(path)
                } else {
                    std::fs::remove_file(path)
                };
                removed.unwrap();
            }
            let miosd = root.join("miosd");
            if let Some((scaffold, grade)) = stub {
                // Anything but the two calls the check should make ends with a status of its own.
                script(
                    &miosd,
                    &format!(
                        r#"[ "$1" = run ] && [ -n "$MIOS_VENDOR_TOML" ] || exit 9
tool=$2; shift 2
case "$tool $1" in
"mios-new t"*) [ "$2" = testmock ] && [ -d "$MIOS_TEMPLATES_DIR" ] || exit 9
{scaffold}
;;
"check-template-conformance --root") [ -d "$2" ] || exit 9
{grade}
;;
*) exit 9 ;;
esac"#
                    ),
                );
            }
            let miosd = stub.as_ref().map(|_| miosd.as_path());
            let got = outcome(template_self_conformance(root, miosd));
            let owned = |lines: &[&str]| lines.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
            let want = want
                .map(|(findings, notes)| (owned(findings), owned(notes)))
                .map_err(str::to_owned);
            if got != want {
                failed.push(format!("{name}: got {got:?}, want {want:?}"));
            }
        }
        report(failed);
    }
}
