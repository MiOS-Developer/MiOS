// AI-hint: Tests of commit hooks, verification snapshots and the hygiene of Python writers and temporary directories.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs, .githooks/pre-commit, tools/mios-verify-snapshot, tools/check-testhygiene.py, usr/libexec/mios/mios-git-pre-commit
use crate::support::*;
use std::{fs, os::unix::fs::PermissionsExt, path::Path};

#[rustfmt::skip]
pub const CASES: &[Case] = &[
    ("the git hook refuses a commit that drops a gate registration", registrations_hook),
    ("a verification snapshot stays at its commit", verify_snapshot),
    ("a temporary directory is removed when the test fails too", failure_path_cleanup),
    ("mios-git-pre-commit fixes, checks and blocks staged files", staged_file_tools),
    ("Python programs name the line ending of the text they write", pinned_newlines),
    ("mios-version-lint forgives a pin in soft mode, never an unread source", version_lint),
];

fn git(dir: &Path, args: &[&str]) -> Run {
    let git = run("git").dir(dir).env("GIT_CONFIG_SYSTEM", "/dev/null");
    git.args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
}
/// A new repository with these files staged.
fn staged(dir: &Path, files: &[(&str, &str)]) -> Check {
    for (path, content) in files {
        write(&dir.join(path), content);
    }
    git(dir, &["init", "-q"]).ok()?;
    git(dir, &["add", "-A"]).ok()?;
    Ok(())
}

fn registrations_hook() -> Check {
    let native = "tools/lib/native.sh";
    let dispatch = "    _run_check check_a\n";
    let gate = format!("check_a() {{\n    tools/check-a.sh\n}}\nmain() {{\n{dispatch}}}\n");
    let settings = "[tests.registration]\ngate = 'gate.sh'\nharness = 'neg.sh'\n\
        tool_globs = ['tools/check-*.sh']\nconsumers = ['*.sh']\n";
    let dir = tree(&[".githooks/pre-commit"]);
    let dir = dir.path();
    // The checker of this checkout, run on the scratch repository.
    let real = repo().join(native);
    let script = format!("#!/bin/sh\nexec '{}' \"$@\"\n", real.display());
    stand_in(dir, native, &script);
    let files = [
        ("gate.sh", gate.as_str()),
        ("neg.sh", ""),
        ("tools/check-a.sh", ""),
        ("usr/share/mios/mios.toml", settings),
    ];
    staged(dir, &files)?;
    git(dir, &["commit", "-qm", "base"]).ok()?;
    git(dir, &["config", "core.hooksPath", ".githooks"]).ok()?;
    write(&dir.join("note"), "x");
    git(dir, &["add", "note"]).ok()?;
    git(dir, &["commit", "-qm", "clean"]).ok()?;
    write(&dir.join("gate.sh"), &gate.replace(dispatch, ""));
    // Naming the file commits it through a temporary index, which the hook must read.
    let drop = || git(dir, &["commit", "-qm", "drop", "gate.sh"]);
    drop().refused("check_a was dispatched at HEAD")?;
    drop().env("MIOS_ALLOW_UNREGISTER", "check_a").ok()?;
    fs::remove_file(dir.join(native))?;
    git(dir, &["commit", "-qm", "unchecked", "--allow-empty"]).refused(native)?;
    Ok(())
}

fn verify_snapshot() -> Check {
    let dir = tempfile::tempdir()?;
    let (live, root) = (dir.path().join("live"), dir.path().join("snapshots"));
    staged(&live, &[("f", "one\n")])?;
    git(&live, &["commit", "-qm", "one"]).ok()?;
    let bare = |args: &[&str]| {
        run("tools/mios-verify-snapshot")
            .args(args)
            .env("MIOS_VERIFY_REPO", &live)
    };
    let tool = |args: &[&str]| bare(args).env("MIOS_VERIFY_ROOT", &root);

    assert_eq!(tool(&["create", "nope"]).done()?.code, 2);
    assert!(!root.exists(), "an unknown commit leaves nothing behind");
    let made = tool(&["create", "HEAD"]).ok()?;
    let made = made.trim();
    assert!(Path::new(made).starts_with(&root), "{made}");
    write(&live.join("f"), "two\n");
    git(&live, &["commit", "-qam", "two"]).ok()?;
    assert_eq!(fs::read_to_string(Path::new(made).join("f"))?, "one\n");
    has(&tool(&["list"]).ok()?, &[made])?;
    tool(&["remove", made]).ok()?;
    assert!(!Path::new(made).exists());

    let outside = live.to_str().unwrap();
    let shipped = setting(&["verify_snapshot", "root"]).as_str().unwrap();
    for (tool, root) in [
        (tool(&["remove", outside]), root.to_str().unwrap()),
        (bare(&["remove", outside]), shipped),
    ] {
        let done = tool.done()?;
        assert_eq!(done.code, 2);
        has(&done.err, &[&format!("refusing: not under {root}")])?;
    }
    assert!(live.join("f").exists());
    Ok(())
}

fn failure_path_cleanup() -> Check {
    let dir = tempfile::tempdir()?;
    let gate = |name: &str| {
        run("python3")
            .args(["tools/check-testhygiene.py", name])
            .env("MIOS_DRIFT_ROOT", dir.path())
    };
    for name in ["temp-fixture-cleanup", "failure-path-cleanup"] {
        gate(name).refused("git ls-files failed")?;
    }
    staged(dir.path(), &[])?;
    gate("failure-path-cleanup").refused("listed no tracked file")?;

    // Each suite fails on purpose; the gate must name exactly the ones that then leave a directory.
    let passing_only = "self.fail()\n        shutil.rmtree(d)";
    let last = "try:\n            self.fail()\n        finally:\n            shutil.rmtree(d)";
    let registered = "self.addCleanup(shutil.rmtree, d)\n        self.fail()";
    for (path, body, left) in [
        ("tests/test-finally.py", last, 0),
        ("tests/test-registered.py", registered, 0),
        ("tests/test-passing-only.py", passing_only, 1),
        ("tools/not-a-test.py", passing_only, 1),
    ] {
        let suite = format!(
            "import shutil, tempfile, unittest\nclass T(unittest.TestCase):\n    def test(self):\n        \
             d = tempfile.mkdtemp()\n        {body}\nunittest.main()\n"
        );
        write(&dir.path().join(path), &suite);
        let scratch = tempfile::tempdir()?;
        let suite = run("python3").args([dir.path().join(path)]);
        let suite = suite.env("TMPDIR", scratch.path());
        suite.refused("FAILED (failures=1)")?;
        assert_eq!(fs::read_dir(scratch.path())?.count(), left, "{path}");
    }
    git(dir.path(), &["add", "-A"]).ok()?;
    gate("temp-fixture-cleanup").ok()?;
    let settings = dir.path().join("usr/share/mios/mios.toml");
    let ceiling = |line: &str| write(&settings, &format!("[tests]\n{line}\n"));
    ceiling("");
    gate("failure-path-cleanup").refused("no [tests].max_failure_path_leaks")?;
    ceiling("max_failure_path_leaks = 0");
    let all = gate("failure-path-cleanup").refused("failure-path leaks 1 > ceiling 0")?;
    has(&all, &["tests/test-passing-only.py:4 makes a temporary"])?;
    ceiling("max_failure_path_leaks = 1");
    gate("failure-path-cleanup").ok()?;
    assert_eq!(gate("nope").done()?.code, 2);
    Ok(())
}

fn staged_file_tools() -> Check {
    for tool in ["ruff", "taplo", "shellcheck", "clippy"] {
        let tool = setting(&["git_pre_commit", "tools", tool]);
        regex::Regex::new(tool["match"].as_str().unwrap())?;
        assert!(!tool["check"].as_array().unwrap().is_empty());
    }
    let dir = tempfile::tempdir()?;
    // Strips trailing spaces with --fix, refuses BROKEN without.
    let ruff = r#"#!/bin/sh
for f; do if [ ! -f "$f" ]; then :
elif case "$*" in *--fix*) ;; *) false ;; esac; then sed -i 's/ *$//' "$f"
else ! grep -q BROKEN "$f" || exit 1
fi; done"#;
    stand_in(dir.path(), "bin/ruff", ruff);
    let needs = "[git_pre_commit.tools.nope]\nmatch = '\\.py$'\ncheck = ['mios-no-such-tool']\nrequired = true\n";
    write(&dir.path().join("needs.toml"), needs);
    let shipped = &repo().join("usr/share/mios/mios.toml");
    let needs = &dir.path().join("needs.toml");
    // Settings, file, its staged text, an edit not staged, the text staged afterwards, why it is blocked.
    let rows = [
        (shipped, "a.py", "x = 1  \n", "", "x = 1\n", ""),
        (shipped, "a.py", "BROKEN\n", "", "BROKEN\n", "ruff: FAILED"),
        (shipped, "a.py", "x = 1\n", "y = 2  \n", "x = 1\n", ""),
        (shipped, "a.txt", "BROKEN  \n", "", "BROKEN  \n", ""),
        (
            needs,
            "a.py",
            "x\n",
            "",
            "x\n",
            "mios-no-such-tool not installed",
        ),
    ];
    for (n, (settings, file, index, edit, after, blocked)) in rows.into_iter().enumerate() {
        let scratch = dir.path().join(n.to_string());
        staged(&scratch, &[(file, index)])?;
        if !edit.is_empty() {
            write(&scratch.join(file), edit);
        }
        let hook = run("python3").args([repo().join("usr/libexec/mios/mios-git-pre-commit")]);
        let hook = hook.dir(&scratch).env("MIOS_TOML", settings);
        let hook = hook.path_first(&dir.path().join("bin"));
        if blocked.is_empty() {
            hook.ok()?;
        } else {
            has(&hook.refused(blocked)?, &["commit blocked"])?;
        }
        let now = git(&scratch, &["show", &format!(":{file}")]).ok()?;
        assert_eq!(now, after, "staged, row {n}");
        let work = if edit.is_empty() { after } else { edit };
        let now = fs::read_to_string(scratch.join(file))?;
        assert_eq!(now, work, "working file, row {n}");
    }
    Ok(())
}

/// Prints file:line of every text-mode open() and write_text() without newline=, for the files named on stdin.
const UNPINNED: &str = r#"
import ast, sys
OTHER = {"tarfile", "gzip", "zipfile", "webbrowser", "os"}
for path in sys.stdin.read().splitlines():
    for n in ast.walk(ast.parse(open(path, encoding="utf-8").read(), path)):
        if not isinstance(n, ast.Call) or {k.arg for k in n.keywords} & {"newline", None}:
            continue
        name = getattr(n.func, "id", getattr(n.func, "attr", None))
        owner = getattr(getattr(n.func, "value", None), "id", None)
        mode = [a for a in n.args[1:2] + [k.value for k in n.keywords if k.arg == "mode"] if isinstance(a, ast.Constant)]
        text = mode and mode[-1].value in {"w", "a", "x", "wt", "at", "w+", "a+"}
        if (isinstance(n.func, ast.Attribute) and name == "write_text") or (name == "open" and owner not in OTHER and text):
            print(f"{path}:{n.lineno}")
"#;

fn pinned_newlines() -> Check {
    let dir = tempfile::tempdir()?;
    let (mut paths, mut wanted) = (Vec::new(), String::new());
    let refused = [
        r#"open("a", "w").write("x")"#,
        r#"open("a", mode="a", encoding="utf-8")"#,
        r#"p.write_text("x")"#,
    ];
    let accepted = [
        r#"open("a", "w", newline="\n")"#,
        r#"open("a", "wb")"#,
        r#"open("a")"#,
        r#"tarfile.open(f, "w")"#,
        r#"p.write_text("x", newline="\n")"#,
    ];
    for (n, line) in refused.iter().chain(&accepted).enumerate() {
        let path = dir.path().join(format!("{n}.py")).display().to_string();
        write(Path::new(&path), line);
        if n < refused.len() {
            wanted += &format!("{path}:1\n");
        }
        paths.push(path);
    }
    let programs = files(r"^(tools|usr/lib/mios)/[^/]+\.py$|^usr/libexec/mios/[^/]+$")
        .into_iter()
        .filter(|path| {
            let name = path.rsplit('/').next().unwrap();
            // A link to a program the checkout does not hold has no text.
            let Ok(bytes) = fs::read(repo().join(path)) else {
                return false;
            };
            let first = String::from_utf8_lossy(bytes.split(|b| *b == b'\n').next().unwrap());
            let python =
                name.ends_with(".py") || first.starts_with("#!") && first.contains("python");
            python && !name.starts_with("test_") && !name.starts_with("test-")
        });
    paths.extend(programs.map(String::from));
    assert!(paths.len() > 20, "{paths:?}");
    let scan = run("python3").args(["-c", UNPINNED]);
    let found = scan.input(&paths.join("\n")).ok()?;
    assert_eq!(found, wanted, "text written without newline=");
    Ok(())
}

fn version_lint() -> Check {
    let pin = "fetch=https://example.invalid/p/releases/download/v9.8.7/payload\n";
    let unread = "ERROR: source inspection failed";
    // The untracked file and its text, an exempt pattern, the path made unreadable, the folder below the
    // checkout to read, the exit code, and what is said. Soft mode turns only exit 1 into 0.
    for (file, text, exempt, closed, below, code, said) in [
        ("a.sh", "echo clean\n", "", "", "", 0, ""),
        ("a.sh", pin, "", "", "", 1, "a.sh:1: URL version literal"),
        ("a.sh", pin, "*.sh", "", "", 0, ""),
        ("a/tests/fixtures/a.sh", pin, "", "", "", 0, ""),
        ("a.sh", pin, "", "a.sh", "", 2, unread),
        ("in/a.sh", pin, "", "in", "", 2, unread),
        ("a.sh", pin, "", "", "absent", 2, unread),
    ] {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source");
        write(&source.join(file), text);
        let vendor = dir.path().join("mios.toml");
        let settings = format!("[build.float]\nexempt_globs = ['{exempt}']\n");
        write(&vendor, &settings);
        let mode = |bits| {
            let bits = fs::Permissions::from_mode(bits);
            fs::set_permissions(source.join(closed), bits)
        };
        if !closed.is_empty() {
            mode(0)?;
        }
        for soft in ["0", "1"] {
            // Root reads past file modes unless it gives those capabilities up.
            let confined = "[ $EUID != 0 ] || set -- setpriv --bounding-set=-dac_override,-dac_read_search \"$@\"; exec \"$@\"";
            let lint = run("bash").args(["-c", confined, "-"]);
            let lint = lint.args(["bash", "tools/lib/miosd.sh", "mios-version-lint"]);
            let lint = lint.args([source.join(below)]);
            let lint = lint.env("MIOS_VERSION_LINT_SOFT", soft);
            let lint = lint.env("MIOS_VENDOR_TOML", &vendor);
            let done = lint
                .env("MIOS_VENDOR_TOML_D", dir.path().join("none"))
                .done()?;
            let forgiven = soft == "1" && code == 1;
            let code = if forgiven { 0 } else { code };
            assert_eq!(done.code, code, "{done:?}");
            let softened = done.out.contains("SOFT mode enabled");
            assert_eq!((softened, done.out.is_empty()), (forgiven, !forgiven));
            has(&done.err, &[said])?;
            assert_eq!(done.err.is_empty(), said.is_empty(), "{done:?}");
        }
        if !closed.is_empty() {
            mode(0o700)?;
        }
    }
    Ok(())

/// Prose about an upstream program, whose version is not MiOS's.
const THIRD_PARTY: &str = "tools/patches/guacamole/README.md";

/// The shipped tree against its own gates.
pub const GATES: &[Case] = &[
    ("the shipped tree passes its standing gates", || {
        let root = repo().to_str().unwrap();
        for check in [
            "ratchet-direction",
            "credential-literals",
            "signature-policy",
        ] {
            native("mios-gate").args([check, "--root", root]).ok()?;
        }
        Ok(())
    }),
    (
        "the files shared with the bootstrap repo are the same",
        || {
            let sync = native("mios-gen").args(["bootstrap-sync", "--root"]);
            let mut sync = sync.args([repo().to_str().unwrap(), "--check"]);
            if let Some(tree) = std::env::var_os("MIOS_BOOTSTRAP_ROOT") {
                sync = sync.env("MIOS_BOOTSTRAP_ROOT", tree);
            }
            let sync = sync.done()?;
            let all = sync.out + &sync.err;
            if all.contains("bootstrap repo absent") {
                return skip("no mios-bootstrap checkout: set MIOS_BOOTSTRAP_ROOT");
            }
            assert_eq!(sync.code, 0, "{all}");
            Ok(())
        },
    ),
    ("no version literal beside the shipped one", || {
        let root = repo().to_str().unwrap();
        let gate = native("mios-gate").args(["version-literals-ssot", "--root", root]);
        let done = gate.done()?;
        let all = done.out + &done.err;
        let own = |line: &str| !line.trim().is_empty() && !line.contains(THIRD_PARTY);
        if done.code == 0 || (done.code == 1 && !all.lines().any(own)) {
            return Ok(());
        }
        Err(format!("exit {}\n{all}", done.code).into())
    }),
    ("every test file is registered once", || {
        let gate = native("mios-gate").args(["ci-suites.py", "--check"]);
        gate.env("MIOS_DRIFT_ROOT", repo()).ok().map(drop)
    }),
];
}
