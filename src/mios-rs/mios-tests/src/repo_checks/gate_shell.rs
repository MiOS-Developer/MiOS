// AI-hint: Tests of the drift gate's shell runner: what a planted check may return, missing tools, the bash budget, Law dispatch, the suite registry, and the negative suite's own guards.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs, automation/98-drift-checks.sh, automation/99-postcheck.sh, tests/drift-gate-negatives.sh, tools/drift-checks.py, tools/ci-suites.py
use crate::support::*;
use std::{fs, os::unix::fs::symlink, path::Path};

const GATE: &str = "automation/98-drift-checks.sh";
const NEGATIVES: &str = "tests/drift-gate-negatives.sh";
const SSOT: &str = "usr/share/mios/mios.toml";
const UNIT_CHECKS: [&str; 3] = [
    "check_unit_security",
    "check_preset_roster_complete",
    "check_unit_dependency_closure",
];

/// The real gate over another tree.
fn gate(root: &Path, check: &str) -> Run {
    run("bash")
        .args([GATE, check])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
}

/// A copy of the gate in `root` that also has `check_planted`: run by its name, or as the only check of a full run.
fn planted(root: &Path, body: &str, full: bool) -> Run {
    let script = root.join(GATE);
    let (head, end) = text(GATE).rsplit_once("\nmain \"$@\"").unwrap();
    assert_eq!(end.trim(), "", "the gate no longer ends in its main");
    let end = "    _assert_read_only \"the gate run";
    assert_eq!(head.matches(end).count(), 1);
    let head = head
        .replace("\n    _run_check check_", "\n    : ")
        .replace(end, &format!("    _run_check check_planted\n{end}"));
    let copy = format!("{head}\ncheck_planted() {{\n{body}\n}}\nmain \"$@\"\n");
    write(&script, &copy);
    let run = run("bash")
        .args([script])
        .env("MIOS_DRIFT_CHECK_ROOT", root);
    if full {
        run
    } else {
        run.args(["check_planted"])
    }
}

fn git(root: &Path, args: &[&str]) -> Check {
    let user = ["-c", "user.name=t", "-c", "user.email=t@t", "-C"];
    run("git").args(user).args([root]).args(args).ok()?;
    Ok(())
}

/// A repository of these files.
fn repository(files: &[(&str, &str)]) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    for (path, content) in files {
        write(&dir.path().join(path), content);
    }
    git(dir.path(), &["init", "-q"])?;
    git(dir.path(), &["add", "-A"])?;
    git(dir.path(), &["commit", "-qm", "x", "--allow-empty"])?;
    Ok(dir)
}

/// A PATH with what the gate needs, and no python3.
fn without_python(dir: &Path) -> String {
    for tool in "bash cat cp cut dirname git grep head mktemp rm sed tr".split(' ') {
        let found = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(tool))
            .find(|path| path.is_file())
            .unwrap();
        symlink(found, dir.join(tool)).unwrap();
    }
    dir.display().to_string()
}

fn each_failure_is_reported() -> Check {
    // What the check does, its exit, and what the run must and must not say.
    type Row = (&'static str, i32, &'static [&'static str], &'static str);
    let rows: [Row; 5] = [
        (
            "_violation one\n_violation two\nfalse\n_violation three",
            1,
            &[
                "VIOLATION: check_planted: one\n",
                "VIOLATION: check_planted: two\n",
                "VIOLATION: check_planted: three\n",
            ],
            "exited with",
        ),
        (
            "return 17",
            1,
            &["VIOLATION: check_planted exited with status 17 and no diagnostic"],
            "without recording",
        ),
        (
            "echo '  '; return 2",
            1,
            &["VIOLATION: check_planted exited with status 2 and no diagnostic"],
            "without recording",
        ),
        (
            "echo any wording >&2; return 4",
            1,
            &[
                "any wording\n",
                "VIOLATION: check_planted exited with status 4 without recording a gate violation",
            ],
            "no diagnostic",
        ),
        ("return 0", 0, &[], "VIOLATION"),
    ];
    for (body, code, says, never) in rows {
        for full in [false, true] {
            let dir = tempfile::tempdir()?;
            let done = planted(dir.path(), body, full).done()?;
            let what = format!("{body:?}, full run {full}: {done:?}");
            assert_eq!(done.code, code, "{what}");
            has(&done.err, says).map_err(|e| format!("{e} in {what}"))?;
            lacks(&done.err, &[never]).map_err(|e| format!("{e} in {what}"))?;
            let verdict = if code == 0 { "] PASS: no" } else { "] FAIL: " };
            assert_eq!((done.out + &done.err).contains(verdict), full, "{what}");
        }
    }
    let dir = tempfile::tempdir()?;
    let soft = planted(dir.path(), "_violation one", true).env("MIOS_DRIFT_CHECK_SOFT", "1");
    has(&soft.done()?.err, &["one", "FAIL: 1 drift violation"])?;
    let unknown = gate(dir.path(), "check_nope").done()?;
    assert_eq!(unknown.code, 2);
    has(&unknown.err, &["Unknown check function: check_nope"])
}

/// The gate's main starts a check only through the guard that reports a silent failure.
fn unguarded(script: &str) -> Vec<&str> {
    let main = script.split("\nmain() {\n").nth(1).unwrap();
    let main = main.split("\n}\n").next().unwrap();
    let starts = main.lines().map(str::trim);
    starts.filter(|line| line.starts_with("check_")).collect()
}

fn every_check_is_guarded() -> Check {
    let bare = "\nmain() {\n    _run_check check_a\n    check_b\n}\ncheck_c\n";
    assert_eq!(unguarded(bare), ["check_b"]);
    assert_eq!(unguarded(text(GATE)), [""; 0]);
    let least = setting(&["drift", "runner", "min_checks"]).as_integer();
    let guarded = text(GATE).matches("\n    _run_check check_").count();
    assert!(guarded >= 250.max(least.unwrap() as usize), "{guarded}");
    Ok(())
}

fn missing_python_is_named() -> Check {
    let body = "_need_python || return 0\necho it ran";
    for full in [false, true] {
        let (dir, bin) = (tempfile::tempdir()?, tempfile::tempdir()?);
        let path = without_python(bin.path());
        let bare = |name: &str, value: &str| {
            planted(dir.path(), body, full)
                .env("PATH", &path)
                .env(name, value)
        };
        for (name, value) in [
            ("CI", "true"),
            ("MIOS_STRICT", " yes "),
            ("MIOS_DRIFT_REQUIRE_TOOLS", "1"),
        ] {
            let all = bare(name, value).refused("VIOLATION: check_planted: python3 is required")?;
            lacks(&all, &["SKIPPED:", "it ran"])?;
        }
        for (name, value) in [("CI", "false"), ("MIOS_DRIFT_REQUIRE_TOOLS", "0")] {
            let done = bare(name, value).done()?;
            assert_eq!(done.code, 0, "{done:?}");
            has(
                &done.err,
                &[
                    "SKIPPED: 1 check(s)",
                    "skipped: check_planted (python3 missing)",
                ],
            )?;
            lacks(
                &(done.out.clone() + &done.err),
                &["VIOLATION", "it ran", "PASS: "],
            )?;
            has(&done.out, &["PASS-WITH-SKIPS: "])?;
        }
        stand_in(bin.path(), "python3", "#!/bin/sh\n");
        let done = bare("CI", "true").done()?;
        assert_eq!(done.code, 0, "{done:?}");
        lacks(&done.err, &["VIOLATION", "SKIPPED"])?;
        has(&done.out, &["it ran"])?;
    }
    Ok(())
}

fn native_checks_fail_closed() -> Check {
    let dir = tempfile::tempdir()?;
    // Two of the checks first ask mios-gen for the Quadlets that must be there.
    for check in &UNIT_CHECKS[1..] {
        gate(dir.path(), check)
            .env("MIOS_NATIVE_BIN_DIR", dir.path())
            .refused("generated Quadlet inputs unavailable; build mios-gen")?;
    }
    stand_in(dir.path(), "mios-gen", "#!/bin/sh\necho a.container\n");
    let quadlet = dir.path().join("usr/share/containers/systemd/a.container");
    write(&quadlet, "");
    for check in UNIT_CHECKS {
        let run = || gate(dir.path(), check).env("MIOS_NATIVE_BIN_DIR", dir.path());
        fs::remove_file(dir.path().join("mios-gate")).ok();
        for strict in ["0", "1"] {
            run()
                .env("MIOS_DRIFT_REQUIRE_TOOLS", strict)
                .refused("mios-gate is not built")?;
        }
        stand_in(
            dir.path(),
            "mios-gate",
            "#!/bin/sh\necho x.service\nexit 1\n",
        );
        run().refused("x.service")?;
        stand_in(dir.path(), "mios-gate", "#!/bin/sh\n");
        run().ok()?;
    }
    Ok(())
}

fn bash_budget() -> Check {
    let lines = |n| "#!/usr/bin/env bash\n".to_string() + &"echo x\n".repeat(n);
    let functions = |n| "#!/bin/sh\n".to_string() + &"f() { :; }\n".repeat(n);
    let python = "#!/usr/bin/env python3\n".to_string() + &"x=1\n".repeat(400);
    let (old, over) = ("automation/old.sh", "bash over 200 lines or 8 functions");
    // The file, its text, the grandfathered files, and what is refused.
    let rows: [(&str, String, &[&str], &[&str]); 7] = [
        ("automation/a.sh", lines(199), &[], &[]),
        (
            "usr/libexec/mios/new",
            lines(200),
            &[],
            &[over, "usr/libexec/mios/new"],
        ),
        ("automation/a.sh", functions(8), &[], &[]),
        (
            "automation/a.sh",
            functions(9),
            &[],
            &[over, "automation/a.sh"],
        ),
        (old, lines(250), &[old], &[]),
        (
            old,
            lines(10),
            &[old, "automation/gone.sh"],
            &["gone or now within budget", old, "automation/gone.sh"],
        ),
        ("automation/x.py", python, &[], &[]),
    ];
    for (path, content, roster, refused) in rows {
        let roster: String = roster.iter().map(|file| format!("  {file:?},\n")).collect();
        let table = format!("[laws.thin_glue]\nmax_lines = 200\nmax_functions = 8\nroots = [\"automation\", \"usr/libexec/mios\"]\ngrandfathered = [\n{roster}]\n");
        let dir = repository(&[(path, &content), (SSOT, &table)])?;
        let run = || gate(dir.path(), "check_bash_thin_glue_budget");
        let Some(why) = refused.first() else {
            run().ok().map_err(|e| format!("{path}: {e}"))?;
            continue;
        };
        has(&run().refused(why)?, refused)?;
        write(&dir.path().join(SSOT), "[laws]\n");
        run().refused("[laws.thin_glue] max_lines/max_functions/roots missing")?;
    }
    Ok(())
}

fn silent_skips_are_found() -> Check {
    let block = |inside: &str| {
        format!("if ! command -v shellcheck >/dev/null 2>&1; then\n    {inside}\n    exit 0\nfi\n")
    };
    for (script, silent) in [
        (block("echo skipping"), true),
        ("command -v shellcheck || exit 0\n".into(), true),
        (
            block("[ \"$MIOS_DRIFT_REQUIRE_TOOLS\" = 1 ] && exit 1"),
            false,
        ),
    ] {
        let dir = tempfile::tempdir()?;
        write(&dir.path().join("automation/lint-x.sh"), &script);
        let run = || gate(dir.path(), "check_no_silent_tool_skips");
        has(&run().ok()?, &[if silent { "WARNING" } else { "clean" }])?;
        let strict = run().env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
        if silent {
            has(&strict.refused("Silent tool skips found")?, &["lint-x.sh"])?;
        } else {
            strict.ok()?;
        }
    }
    Ok(())
}

/// A runner that logs its call and refuses one Law.
const LAW_RUNNER: &str = "#!/bin/sh\necho \"$MIOS_ROOT $*\"\n[ \"$2\" != \"$REFUSE\" ]\n";

fn laws_have_one_definition() -> Check {
    let laws = setting(&["laws", "laws"]).as_array().unwrap();
    for (id, check) in [
        (3, "99-postcheck.sh:check_bound_images"),
        (6, "98-drift-checks.sh:check_quadlet_privilege"),
        (18, "98-drift-checks.sh:check_bash_thin_glue_budget"),
    ] {
        let law = laws.iter().find(|law| law["id"].as_integer() == Some(id));
        assert_eq!(law.unwrap()["enforced_by"].as_str(), Some(check));
    }
    let dir = tempfile::tempdir()?;
    let native = dir.path().join("tools/native/target/debug");
    let runner = stand_in(&native, "mios-drift-runner", LAW_RUNNER);
    stand_in(
        &dir.path().join("src/mios-rs/target/debug"),
        "miosd",
        "#!/bin/sh\n",
    );
    let law6 = |refuse| gate(dir.path(), "check_quadlet_privilege").env("REFUSE", refuse);
    has(
        &law6("").ok()?,
        &[&format!("{} --law 6\n", dir.path().display())],
    )?;
    law6("6").refused("violates Law 6")?;

    // The image check asks the same runner, about the installed root.
    let part = text("automation/99-postcheck.sh")
        .split_once("\n_law_runner=")
        .and_then(|(_, rest)| rest.split_once("\ndone\n"))
        .ok_or("99-postcheck.sh has no Law dispatch")?
        .0;
    let script = format!("set -euo pipefail\nmios_log() {{ :; }}; mios_ok() {{ echo \"$*\"; }}; mios_skip() {{ echo \"$*\"; }}\ndie() {{ echo \"$*\"; exit 1; }}\n_law_runner={part}\ndone\n");
    let image = |refuse| {
        let run = run("bash").args(["-c", &script]).env("REFUSE", refuse);
        run.env("MIOS_DRIFT_RUNNER", &runner)
    };
    let done = image("").done()?;
    assert_eq!(
        (done.code, done.err.as_str()),
        (0, "/ --law 6\n/ --law 3\n")
    );
    has(
        &done.out,
        &["UNPRIVILEGED-QUADLETS holds", "BOUND-IMAGES holds"],
    )?;
    image("6").refused("UNPRIVILEGED-QUADLETS: native Law 6 check failed")?;
    image("3").refused("BOUND-IMAGES: native Law 3 check failed")?;
    Ok(())
}

fn gates_only_read() -> Check {
    let dir = repository(&[("a.txt", "a\n")])?;
    for full in [false, true] {
        planted(dir.path(), "cat \"$ROOT/a.txt\"", full).ok()?;
        planted(dir.path(), "echo x >>\"$ROOT/a.txt\"", full)
            .refused("a drift gate must be read-only: a.txt")?;
        git(dir.path(), &["checkout", "-q", "a.txt"])?;
    }
    let quadlet = "[Container]\nEnvironment=A=${MIOS_PORTS_MCP}\n";
    let mut files = vec![("usr/share/containers/systemd/x.container", quadlet)];
    for read in [
        SSOT,
        "tools/lib/userenv.sh",
        "usr/share/mios/reference/env-baseline.txt",
    ] {
        files.push((read, text(read)));
    }
    let dir = repository(&files)?;
    let root = dir.path();
    let lint = run("bash").args(["automation/97-ssot-lint.sh"]);
    let done = lint.env("MIOS_SSOT_LINT_ROOT", root).done()?;
    if done.err.contains("mios-ssot-lint is unavailable") {
        return skip("mios-ssot-lint is not built");
    }
    has(&(done.out + &done.err), &["checked 1 placeholder(s)"])?;
    let changed = run("git").args(["status", "--porcelain"]).dir(root).ok()?;
    assert_eq!(changed, "");
    Ok(())
}

fn a_silent_python_check_is_named() -> Check {
    const TOOL: &str = "tools/drift-checks.py";
    // The real dispatcher with one check replaced.
    const PROBE: &str = "import sys\ntool, body = sys.argv[1:]\nsrc = open(tool).read().replace('if __name__ == \"__main__\":', 'if False:')\ng = {'__file__': tool, '__name__': 'dc'}\nexec(compile(src, tool, 'exec'), g)\ng['SUBCOMMANDS']['planted'] = eval(body)\nsys.exit(g['_run_checked']('planted'))\n";
    let silent = "planted";
    for (body, code, out, named) in [
        ("lambda: sys.exit(1)", 1, silent, true),
        ("lambda: 2", 2, silent, true),
        ("lambda: (print('  '), 1)[1]", 1, silent, true),
        (
            "lambda: (print('any wording'), 1)[1]",
            1,
            "any wording",
            false,
        ),
        (
            "lambda: (print('bad', file=sys.stderr), 1)[1]",
            1,
            "",
            false,
        ),
        (
            "lambda: __import__('subprocess').call(['echo', 'from child']) or 1",
            1,
            "from child",
            false,
        ),
        ("lambda: 0", 0, "", false),
    ] {
        let done = run("python3")
            .args(["-I", "-c", PROBE, TOOL, body])
            .done()?;
        let what = format!("{body}: {done:?}");
        assert_eq!(done.code, code, "{what}");
        assert_eq!(done.out.contains("no diagnostic"), named, "{what}");
        assert!(done.out.contains(out), "{what}");
        assert!(code != 0 || done.out.trim().is_empty(), "{what}");
    }
    Ok(())
}

fn a_negative_test_restores_the_tree() -> Check {
    let part = |name: &str| {
        let (_, rest) = text(NEGATIVES)
            .split_once(&format!("\n{name}() {{\n"))
            .unwrap();
        format!("{name}() {{\n{}\n}}\n", rest.split("\n}\n").next().unwrap())
    };
    let runner = part("_tree_fingerprint") + &part("_run_test");
    let leaked = "case_x (unrestored git porcelain diff)\n";
    // Whether a.txt had an uncommitted change before, what the test does, and what is reported.
    for (dirty, body, failed) in [
        (false, "echo z >a.txt; echo a >a.txt", "\n"),
        (false, "return 1", "case_x\n"),
        (false, "echo leak >probe", leaked),
        (false, "echo leak >probe; return 1", leaked),
        (false, "mkdir keep; echo k >keep/f", leaked),
        (true, "echo other >a.txt", leaked),
    ] {
        let dir = repository(&[("a.txt", "a\n")])?;
        if dirty {
            write(&dir.path().join("a.txt"), "dirty\n");
        }
        let script = format!("ROOT=$PWD\n_FAILED=()\n{runner}case_x() {{ {body}; }}\ncase_after() {{ :; }}\n_run_test case_x\n_run_test case_after\nprintf '%s\\n' \"${{_FAILED[@]}}\"\n");
        let seen = run("bash").args(["-c", &script]).dir(dir.path()).ok()?;
        assert_eq!(seen, failed, "{body}");
    }
    Ok(())
}

/// Each negative test must fail when its gate accepts everything, or it never tested that gate.
fn negative_tests_need_their_gate() -> Check {
    let pairs = setting(&["drift", "negative_gates", "pairs"])
        .as_array()
        .unwrap();
    let mut pairs: Vec<_> = pairs
        .iter()
        .map(|pair| pair.as_str().unwrap().split_once('=').unwrap())
        .collect();
    pairs.sort_unstable();
    assert!(
        pairs.windows(2).all(|two| two[0].0 != two[1].0),
        "a test twice"
    );
    assert!(pairs.len() >= 19, "{} pairs", pairs.len());

    let dir = tempfile::tempdir()?;
    let clone = run("git").args(["clone", "-q", "--shared"]);
    clone.args([repo(), dir.path()]).ok()?;
    for path in [SSOT, NEGATIVES] {
        fs::write(dir.path().join(path), text(path))?;
    }
    let accept = "#!/usr/bin/env bash\n[[ \"${1:-}\" == \"$ACCEPT\" ]] && exit 0\n";
    fs::write(dir.path().join(GATE), accept.to_string() + text(GATE))?;
    git(dir.path(), &["commit", "-qam", "x"])?;
    let mut wrong = Vec::new();
    for (test, check) in pairs {
        let started = text(NEGATIVES)
            .lines()
            .any(|l| l.trim() == format!("_run_test {test}"));
        let defined = text(GATE).contains(&format!("\n{check}() {{"));
        let done = run("bash")
            .args([NEGATIVES, test])
            .dir(dir.path())
            .env("ACCEPT", check)
            .done()?;
        let name = check.trim_start_matches("check_");
        let named = |line: &str| line.contains("ERROR:") && line.to_lowercase().contains(name);
        if !started || !defined || done.code == 0 || !done.err.lines().any(named) {
            wrong.push(format!("{test}={check}: {done:?}"));
        }
        git(dir.path(), &["reset", "-q", "--hard"])?;
        git(dir.path(), &["clean", "-fdq"])?;
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

/// The suite runner reads the registry through this program; mios-gate's own copy has its own tests.
fn every_suite_runs_somewhere() -> Check {
    let glob = |dir: &str| {
        format!("[ci.globs.g]\ndir = \"{dir}\"\nglob = \"test*.py\"\ntier = \"unit\"\n")
    };
    let entry =
        |table: &str, path: &str, why: &str| format!("[ci.{table}]\n\"{path}\" = \"{why}\"\n");
    let b = "other/test_b.py";
    // The ceilings, the rest of the registry, and the findings that name these files.
    let rows: [(i32, String, &[&str]); 9] = [
        (
            1,
            String::new(),
            &["other/test_b.py is a tracked test file that no tier or glob claims"],
        ),
        (1, glob("other"), &[]),
        (
            1,
            glob("tests"),
            &["other/test_b.py is a", "tests/test-a.py is claimed by 2"],
        ),
        (1, entry("unclaimed", b, "needs a node runner"), &[]),
        (
            1,
            entry("unclaimed", b, " "),
            &["other/test_b.py carries no reason"],
        ),
        (
            0,
            entry("unclaimed", b, "r") + "\"gone/test_c.py\" = \"r\"\n",
            &[
                "gone/test_c.py is not a tracked test file outside the scan; stale",
                "unclaimed test files 2 > ceiling 0",
            ],
        ),
        (1, entry("exempt", b, "task_7 returns it"), &[]),
        (
            1,
            entry("exempt", b, ""),
            &["[ci.exempt] other/test_b.py carries no reason"],
        ),
        (
            1,
            entry("exempt", b, "see subtask_12x"),
            &["[ci.exempt] other/test_b.py names no owning task_NNNN"],
        ),
    ];
    let program = |root: &Path, option: &str| {
        let run = run("python3").args(["tools/ci-suites.py", option]);
        run.env("MIOS_DRIFT_ROOT", root)
    };
    for (most, more, wanted) in rows {
        let registry = format!("[ci]\nmax_unclaimed_suites = {most}\nmax_exempt_suites = 1\n[ci.tiers]\nunit = [\"tests/test-a.py\"]\n{more}");
        let dir = repository(&[("tests/test-a.py", "x"), (b, "x"), (SSOT, &registry)])?;
        let done = program(dir.path(), "--check").done()?;
        let named = |line: &&str| {
            ["test_b", "test-a", "test_c", "unclaimed"]
                .iter()
                .any(|n| line.contains(n))
        };
        let found: Vec<&str> = done.out.lines().filter(named).collect();
        let what = format!("{more}: {done:?}");
        // The small tree lacks the workflows, so the program refuses it in every row.
        assert_eq!((done.code, found.len()), (1, wanted.len()), "{what}");
        has(&found.join("\n"), wanted).map_err(|e| format!("{e} in {what}"))?;
    }
    let skips = program(repo(), "--tool-skips").ok()?;
    let table = setting(&["ci", "tool_skips"]).as_table().unwrap();
    assert!(skips
        .lines()
        .filter(|line| !line.is_empty())
        .eq(table.keys()));
    Ok(())
}

fn watchdog_stays_off() -> Check {
    // An armed watchdog resets the machine that runs the tests. Reading its state never arms it.
    if let Ok(state) = fs::read_to_string("/sys/class/watchdog/watchdog0/state") {
        assert_eq!(state.trim(), "inactive");
    }
    Ok(())
}

/// The gate's version check on a small tree, with a stand-in for each native program it can ask.
fn version_check(
    delegated: bool,
    program: &str,
    edit: (&str, &str),
) -> Result<Done, Box<dyn std::error::Error>> {
    let osr = "VERSION=\"1.2.3\"\nVERSION_ID=\"45\"\nPLATFORM_ID=\"platform:f45\"\nPRETTY_NAME=\"MiOS 1.2.3\"\nCPE_NAME=\"cpe:/o:x:mios:1.2.3\"\n";
    assert!(osr.contains(edit.0));
    let ssot = format!("[meta]\nmios_version = \"1.2.3\"\n[versions]\nfedora = \"45\"\n[migration]\nuse_rust_version_check = {delegated}\n");
    let dir = tempfile::tempdir()?;
    for (path, content) in [
        ("VERSION", "1.2.3\n"),
        (SSOT, &ssot),
        ("Containerfile", "ARG MIOS_VERSION=1.2.3\n"),
        ("usr/lib/os-release", &osr.replacen(edit.0, edit.1, 1)),
    ] {
        write(&dir.path().join(path), content);
    }
    let bin = dir.path().join("bin");
    stand_in(&bin, "mios-gate", "#!/bin/sh\n");
    stand_in(
        &bin,
        "mios-version-check",
        &format!("#!/bin/sh\n{program}\n"),
    );
    let script = repo().join(GATE);
    let run = run("bash")
        .args([script.to_str().unwrap(), "check_version_ssot"])
        .dir(dir.path());
    run.env("MIOS_DRIFT_CHECK_ROOT", dir.path())
        .env("MIOS_NATIVE_BIN_DIR", bin)
        .done()
}

fn the_version_check_needs_a_verdict() -> Check {
    const DRIFT: &str = "echo '    fake-rust-surface drift' >&2; exit 1";
    const CLEAN: &str = "== mios.toml [meta].mios_version";
    let passes = |done: Done| {
        assert_eq!(done.code, 0, "{done:?}");
        has(&done.out, &[CLEAN])?;
        lacks(&(done.out + &done.err), &["fake-rust-surface", "VIOLATION"])
    };
    let fails = |done: Done, why: &str| {
        assert_eq!(done.code, 1, "{done:?}");
        lacks(&done.out, &[CLEAN])?;
        has(&(done.out + &done.err), &[why, "VIOLATION"])
    };
    let same = ("", "");
    // Off, the native program is not asked and the shell compares by itself.
    passes(version_check(false, DRIFT, same)?)?;
    for (from, to, why) in [
        (
            "MiOS 1.2.3",
            "MiOS 9.9.9",
            "os-release PRETTY_NAME version = [9.9.9]",
        ),
        // A line that lost its marker is named whole, as the native program names it.
        (
            "MiOS 1.2.3",
            "Other 1.2.3",
            "os-release PRETTY_NAME version = [PRETTY_NAME=",
        ),
        (
            ":mios:1.2.3",
            ":other:1.2.3",
            "os-release CPE_NAME version = [CPE_NAME=",
        ),
    ] {
        fails(version_check(false, DRIFT, (from, to))?, why)?;
    }
    // On, its verdict counts. Without one nothing was compared, which must not pass.
    passes(version_check(true, "echo PASS", same)?)?;
    fails(version_check(true, DRIFT, same)?, "fake-rust-surface drift")?;
    for program in [
        "echo 'ERROR: cannot read' >&2; exit 2",
        "exit 126",
        "exit 1",
    ] {
        fails(version_check(true, program, same)?, "without a verdict")?;
    }
    Ok(())
}

pub const CASES: &[Case] = &[
    (
        "gate: every violation and every silent failure is reported",
        each_failure_is_reported,
    ),
    (
        "gate: main starts every check through the guard",
        every_check_is_guarded,
    ),
    (
        "gate: a check without python3 fails where tools are required, else is named",
        missing_python_is_named,
    ),
    (
        "gate: a native check without its program fails",
        native_checks_fail_closed,
    ),
    (
        "gate: the bash budget and its shrink-only roster",
        bash_budget,
    ),
    (
        "gate: a lint that silently skips a missing tool is found",
        silent_skips_are_found,
    ),
    (
        "gate: Laws 3 and 6 are asked of the native runner",
        laws_have_one_definition,
    ),
    (
        "gate: the gate and the settings lint only read",
        gates_only_read,
    ),
    (
        "gate: a Python check that fails silently is named",
        a_silent_python_check_is_named,
    ),
    (
        "gate: a negative test must restore the tree",
        a_negative_test_restores_the_tree,
    ),
    (
        "gate: a negative test fails when its gate accepts everything",
        negative_tests_need_their_gate,
    ),
    (
        "gate: a suite that runs nowhere or twice is found",
        every_suite_runs_somewhere,
    ),
    (
        "gate: the version check fails when its native program gives no verdict",
        the_version_check_needs_a_verdict,
    ),
    (
        "gate: no test armed the hardware watchdog",
        watchdog_stays_off,
    ),
];
