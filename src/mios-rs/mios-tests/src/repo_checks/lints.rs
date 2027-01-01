// AI-hint: Tests of the lint runners and their settings: shell, Python, clippy, cargo-deny, lock files.
// AI-related: src/mios-rs/mios-tests/src/repo_checks.rs, src/mios-rs/mios-tests/src/support.rs
use crate::support::*;
use regex::Regex;
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fs,
    os::unix::fs::symlink,
    path::Path,
};

const GATE: &str = "automation/98-drift-checks.sh";
const SSOT: &str = "usr/share/mios/mios.toml";
const WORKSPACES: [&str; 2] = ["tools/native", "src/mios-rs"];

fn words(path: &[&str]) -> Vec<&'static str> {
    let list = setting(path).as_array().unwrap().iter();
    list.map(|word| word.as_str().unwrap()).collect()
}

fn parsed(path: &str) -> toml::Table {
    text(path).parse().unwrap()
}

/// A copy of PATH in `dir` without these programs.
fn without(dir: &Path, programs: &[&str]) -> std::path::PathBuf {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).unwrap();
    for from in std::env::split_paths(&std::env::var_os("PATH").unwrap()) {
        for entry in fs::read_dir(from).into_iter().flatten().flatten() {
            if !programs.iter().any(|p| entry.file_name() == *p) {
                symlink(entry.path(), bin.join(entry.file_name())).ok(); // the first on PATH wins
            }
        }
    }
    bin
}

/// One check of the drift gate over the tree in `root`.
fn gate(root: &Path, check: &str) -> Run {
    run("bash")
        .args([GATE, check])
        .env("MIOS_DRIFT_CHECK_ROOT", root)
        .env("MIOS_DRIFT_ROOT", root)
        .env("MIOS_TOML_ROOT", repo())
        .limit(300)
}

/// `automation/lint-python.sh` over a small tracked tree, without the real pyflakes and ruff.
fn python_lint(files: &[(&str, &str)]) -> Result<(tempfile::TempDir, Run), Box<dyn Error>> {
    let dir = tree(&["automation/lint-python.sh", SSOT]);
    for (path, body) in files {
        write(&dir.path().join(path), body);
    }
    let git = |args: &[&str]| run("git").dir(dir.path()).args(args).ok();
    git(&["init", "-q"])?;
    git(&["add", "-A"])?;
    // Outside the tracked set, and first where Python looks for a module.
    let absent = dir.path().join("absent");
    for module in ["ruff.py", "pyflakes.py"] {
        write(&absent.join(module), "raise ImportError\n");
    }
    let lint = run("bash")
        .args(["automation/lint-python.sh"])
        .dir(dir.path())
        .env("PATH", without(&absent, &["ruff", "pyflakes"]))
        .env("PYTHONPATH", &absent);
    let lint = with_programs(lint, &absent.join("programs"));
    Ok((dir, lint))
}

fn imports_tomli(body: &str) -> bool {
    Regex::new(r"(?m)^\s*import tomli\b")
        .unwrap()
        .is_match(body)
}

fn names_tmp(line: &str) -> bool {
    Regex::new(r"/tmp\b").unwrap().is_match(line) && !line.contains("tmpfiles")
}

/// A second `set -u` right after `set -euo pipefail`.
fn repeats_set(body: &str) -> bool {
    Regex::new(r"(?m)^set -euo pipefail\n(?:\s*\n|umask [^\n]*\n)*set -(?:eu|u)$")
        .unwrap()
        .is_match(body)
}

/// Prints a cargo call, and fails where the workspace holds a file named `bad-VERB`.
const CARGO: &str = r#"#!/bin/sh
echo "$PWD :: $* :: $RUSTFLAGS" >> "$CARGO_LOG"
[ ! -e "bad-$1" ] || { echo "error: planted"; exit 101; }
"#;

/// Two workspaces with one crate each.
fn crates(source: &str) -> tempfile::TempDir {
    let dir = tree(&[SSOT]);
    for workspace in WORKSPACES {
        let at = dir.path().join(workspace);
        write(
            &at.join("Cargo.toml"),
            "[workspace]\nmembers = ['demo']\nresolver = '2'\n",
        );
        add_crate(&at.join("demo"), "demo", source);
    }
    dir
}
fn add_crate(at: &Path, name: &str, source: &str) {
    let manifest = format!("[package]\nname = '{name}'\nversion = '0.1.0'\nedition = '2021'\n");
    write(&at.join("Cargo.toml"), &manifest);
    write(&at.join("src/lib.rs"), source);
}

/// Crates locked twice that `[bans].skip` in tools/native/deny.toml does not list yet; the list may only shrink.
const UNLISTED_DUPLICATES: &str = "anstream anstyle-parse base64 block-buffer const-oid cpufeatures crypto-common digest fallible-iterator hmac md-5 quick-xml sha2 shlex";

/// Fixed files that `[drift.tomli_fallback].grandfathered` still names; empty once mios.toml drops them.
const FIXED_FALLBACKS: [&str; 2] = ["usr/bin/mios", "usr/libexec/mios/mios-mcp-server"];

fn rustup_home() -> std::ffi::OsString {
    let home = || std::env::var_os("HOME").unwrap_or_default();
    std::env::var_os("RUSTUP_HOME").unwrap_or_else(|| Path::new(&home()).join(".rustup").into())
}

pub const CASES: &[Case] = &[
    ("the shell lint reads every shell directory", || {
        let dirs = words(&["drift", "lint", "shell_directories"]);
        for dir in "automation tools installation tests usr/lib/mios usr/libexec/mios".split(' ') {
            assert!(dirs.contains(&dir), "{dir}");
        }
        Ok(())
    }),
    ("the lint scripts run their program over this tree", || {
        let top = repo().canonicalize()?;
        for (script, program, asked) in [
            ("lint-shell.sh", "mios-gate", "shell-lint --root ROOT ::"),
            ("97-ssot-lint.sh", "mios-ssot-lint", ":: ROOT"),
        ] {
            let bin = tempfile::tempdir()?;
            let lint = || {
                run("bash")
                    .args([format!("automation/{script}")])
                    .env("MIOS_NATIVE_BIN_DIR", bin.path())
            };
            lint().refused(&format!("required native {program} is unavailable"))?;
            let body = "#!/bin/sh\necho \"$* :: $MIOS_SSOT_LINT_ROOT\"\nexit 3\n";
            stand_in(bin.path(), program, body);
            let done = lint().done()?;
            assert_eq!(done.code, 3, "{script} passes the verdict on");
            has(&done.out, &[&asked.replace("ROOT", top.to_str().unwrap())])?;
        }
        Ok(())
    }),
    ("the Python lint covers every tracked Python file", || {
        let python = "#!/usr/bin/env python3\n";
        let files = [
            ("usr/lib/mios/agent-pipe/server.py", "", true),
            ("usr/share/mios/owui/pipes/pipe.py", "", true),
            ("automation/cicd/weights.py", "", true),
            ("tests/test-x.py", "", true),
            ("usr/libexec/mios/python-tool", python, true),
            ("usr/libexec/mios/shell-tool", "#!/bin/bash\n", false),
            ("usr/share/mios/templates/python-tool", python, false),
            ("tests/templates/golden.snap", python, false),
        ];
        let (dir, lint) = python_lint(&files.map(|(path, body, _)| (path, body)))?;
        let seen = lint.env("MIOS_LINT_PYTHON_LIST", "1").ok()?;
        let seen: Vec<_> = seen.lines().map(Path::new).collect();
        for (path, _, covered) in files {
            let covers = seen.contains(&&*dir.path().join(path));
            assert_eq!(covers, covered, "{path}");
        }
        Ok(())
    }),
    ("the Python lint runs ruff with the shipped rules", || {
        let rules = |key| words(&["ci", "python", "ruff", key]);
        for rule in ["F", "B", "S", "E"] {
            assert!(rules("select").contains(&rule), "{rule}");
        }
        for rule in ["S307", "S602"] {
            assert!(!rules("ignore").contains(&rule), "{rule}");
        }
        let lint = |ruff: Option<u8>| {
            let (dir, lint) = python_lint(&[("a.py", "import os\n")])?;
            let bin = dir.path().join("absent/bin");
            stand_in(&bin, "pyflakes", "#!/bin/sh\n");
            if let Some(code) = ruff {
                let script = format!("#!/bin/sh\necho \"asked: $*\" >&2\nexit {code}\n");
                stand_in(&bin, "ruff", &script);
            }
            Ok::<_, Box<dyn Error>>((dir, lint))
        };
        let (_dir, clean) = lint(Some(0))?;
        let clean = clean.done()?;
        assert_eq!(clean.code, 0, "{}", clean.err);
        let select = format!("lint.select={:?}", rules("select")).replace(", ", ",");
        has(&clean.err, &[&select, "lint.per-file-ignores=", "/a.py"])?;
        let (_dir, failing) = lint(Some(1))?;
        failing.refused("ruff check reported violations")?;
        let (_dir, absent) = lint(None)?;
        has(&absent.ok()?, &["SKIP: ruff absent"])?;
        let (_dir, absent) = lint(None)?;
        let absent = absent.env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
        absent.refused("FAIL: ruff absent").map(drop)
    }),
    ("the strictly typed files are the ones mypy checks", || {
        let (strict, next) = (
            words(&["typing", "mypy", "strict_files"]),
            words(&["typing", "mypy", "next_files"]),
        );
        let every: BTreeSet<_> = strict.iter().chain(&next).copied().collect();
        assert!(!strict.is_empty() && every.contains("usr/lib/mios/mios_toml.py"));
        assert_eq!(every.len(), strict.len() + next.len(), "listed twice");
        for path in every {
            assert!(repo().join(path).is_file(), "{path}");
        }
        let checked = parsed("pyproject.toml")["tool"]["mypy"]["files"].clone();
        for path in checked.as_array().unwrap() {
            assert!(strict.contains(&path.as_str().unwrap()), "{path}");
        }
        let plan = setting(&["typing", "mypy", "shrink_plan"]).as_str();
        has(&plan.unwrap().to_lowercase(), &["promote"])
    }),
    (
        "mypy accepts the strict files, not an untyped function",
        || {
            if !installed("mypy") {
                return skip("mypy is not installed");
            }
            let dir = tempfile::tempdir()?;
            let mypy = |files: &[&Path]| {
                let args = ["--config-file", "pyproject.toml", "--cache-dir"].map(Path::new);
                let args = args.into_iter().chain([dir.path()]);
                run("mypy").args(args.chain(files.to_vec())).limit(300)
            };
            mypy(&[]).ok()?;
            let file = dir.path().join("m.py");
            write(&file, "def f(x: int) -> int:\n    return x\n");
            mypy(&[&file]).ok()?;
            write(&file, "def f(x):\n    return x\n");
            mypy(&[&file]).refused("[no-untyped-def]").map(drop)
        },
    ),
    ("only the shared resolver falls back to tomli", || {
        let list = |key| words(&["drift", "tomli_fallback", key]);
        assert_eq!(list("shared"), ["usr/lib/mios/mios_toml.py"]);
        assert!(imports_tomli(
            "try:\n    import tomllib\nexcept ImportError:\n    import tomli as tomllib\n"
        ));
        assert!(!imports_tomli(
            "import mios_toml\nimport tomllib\nimport tomlisten\n"
        ));
        let roots = files(&format!("^({})/", list("scan_roots").join("|")));
        assert!(roots.contains(&list("shared")[0]), "the scan sees no files");
        let found: BTreeSet<_> = roots
            .into_iter()
            .filter(|path| !path.contains("/native/") && !path.ends_with(".json"))
            .filter(|path| {
                let body = fs::read(repo().join(path)).unwrap_or_default(); // a link may dangle
                imports_tomli(&String::from_utf8_lossy(&body))
            })
            .filter(|path| !list("shared").contains(path))
            .collect();
        let mut allowed: BTreeSet<_> = list("grandfathered").into_iter().collect();
        let new: Vec<_> = found.difference(&allowed).collect();
        assert!(new.is_empty(), "a new fallback: {new:?}");
        allowed.retain(|path| !FIXED_FALLBACKS.contains(path));
        let fixed: Vec<_> = allowed.difference(&found).collect();
        assert!(fixed.is_empty(), "drop from grandfathered: {fixed:?}");
        Ok(())
    }),
    ("no Python tool uses a fixed /tmp path", || {
        let key = |name| setting(&["drift", "lint", name]);
        assert_eq!(key("python_forbid_tmp_literal").as_bool(), Some(true));
        let allowed = words(&["drift", "lint", "python_tmp_literal_allow"]);
        assert!(allowed.contains(&"test_*.py") && !allowed.contains(&"mios-finetune-dataset"));
        assert!(names_tmp("x = \"/tmp/foo.log\"") && names_tmp("dir='/tmp'"));
        assert!(!names_tmp("tempfile.mkstemp()") && !names_tmp("/usr/lib/tmpfiles.d"));
        for path in files(r"^usr/libexec/mios/.*\.py$") {
            let name = path.rsplit('/').next().unwrap();
            let link = repo().join(path).is_symlink(); // a ported program
            if link || name.starts_with("test_") || name.starts_with("test-") {
                continue;
            }
            for (at, line) in text(path).lines().enumerate() {
                assert!(!names_tmp(line), "{path}:{}: {line}", at + 1);
            }
        }

        let ruff = &parsed("pyproject.toml")["tool"]["ruff"]["lint"];
        let s108 = |rules: &toml::Value| rules.as_array().unwrap().contains(&"S108".into());
        let ignores = ruff["per-file-ignores"].as_table().unwrap();
        assert!(s108(&ruff["select"]), "ruff must look for them too");
        assert!(ignores
            .iter()
            .any(|(files, r)| files.contains("test") && s108(r)));
        assert!(!ignores.keys().any(|files| files.starts_with("usr/libexec")));
        Ok(())
    }),
    ("every listed tool answers --help and --version", || {
        let dir = tree(&["VERSION"]);
        let tools = words(&["cli_contract", "tools"]);
        assert!(tools.len() >= 27, "{}", tools.len());
        let scaffold = setting(&["cli_contract", "scaffold"]).as_str().unwrap();
        for tool in tools {
            let path = format!("usr/libexec/mios/{tool}");
            let ported = repo().join(&path).is_symlink();
            // A Python tool is only started when it answers these flags first.
            assert!(
                ported || text(&path).contains("mios_cli.standard_flags("),
                "{tool}"
            );
            let ask = |flag| {
                let start = if ported {
                    miosd(tool)
                } else {
                    run("python3").args([&path])
                };
                start
                    .args([flag])
                    .env("MIOS_VERSION_FILE", dir.path().join("VERSION"))
                    .env("PYTHONDONTWRITEBYTECODE", "1")
            };
            let help = ask("--help").ok().map_err(|e| format!("{tool}: {e}"))?;
            assert!(!help.trim().is_empty(), "{tool}");
            let version = ask("--version").ok().map_err(|e| format!("{tool}: {e}"))?;
            has(&version, &[text("VERSION").trim()]).map_err(|e| format!("{tool}: {e}"))?;
        }
        // Data after `--`, a longer flag, and an import are no request.
        let code = "import mios_cli as c\nc.standard_flags(argv=['--', '--help'])\nc.standard_flags(argv=['--helpful', '--versions'])\nexec('c.standard_flags(argv=[\"--help\"])', {'c': c, '__name__': 'lib'})\nprint('went on')\nc.standard_flags(argv=['--version'])\nprint('too far')";
        let folder = repo().join(scaffold);
        assert!(folder.is_file(), "{scaffold}");
        let said = run("python3")
            .args(["-c", code])
            .env("PYTHONPATH", folder.parent().unwrap())
            .ok()?;
        assert!(
            said.starts_with("went on\n") && said.lines().count() == 2,
            "{said}"
        );
        Ok(())
    }),
    ("the tagger and both header gates agree", || {
        let dir = tempfile::tempdir()?;
        for (path, body) in [
            (SSOT, "# AI-hint: x\n[ai_tag]\nmax_unconforming = 0\n[templates.any]\nmatch = '.'\nrequired_header = true\n"),
            ("tagged.sh", "#!/bin/bash\n# AI-hint: tagged\n"),
            ("bare.sh", "#!/bin/bash\ntrue\n"),
            ("empty-hint.py", "# AI-hint: \n# AI-related: x\n"),
            ("wrapped.md", "<!-- AI-hint: \n     wrapped text -->\n"),
            ("nothing-after.md", "<!-- AI-hint:\n     wrapped text -->\n"),
            ("script", "#!/bin/sh\ntrue\n"),
            ("plain", "no shebang\n"),
            ("binary.sh", "#!/bin/sh\n\0"),
            ("node_modules/x.js", "1\n"),
            ("TASKS.md", "tasks\n"),
        ] {
            write(&dir.path().join(path), body);
        }
        let root = dir.path().to_str().unwrap();
        let code = "import sys\nfrom mios_tools import ai_tag as t\nd = sys.argv[1]\nps = list(t.walk([d]))\nprint(len(ps), *sorted(p[len(d) + 1:] for p in ps if not t.hint_for(p, open(p).read(), d)))";
        let found = run("python3")
            .args(["-c", code, root])
            .env("PYTHONPATH", repo().join("usr/lib/mios"))
            .ok()?;
        let (total, missing) = found.trim().split_once(' ').ok_or("nothing is missing")?;
        assert_eq!(missing, "bare.sh empty-hint.py nothing-after.md script");

        let tool = |name| {
            let tool = miosd(name).args(["--root", root]);
            // This tree's templates, not those of an installed MiOS.
            tool.env("MIOS_TOML_ROOT", root)
                .env("MIOS_THEME_ROOT", root)
                .env("MIOS_CONFORM_BIN", dir.path().join("none"))
        };
        let coverage = tool("mios-ai-hint-coverage").args(["--json"]).done()?.out;
        let coverage: serde_json::Value = serde_json::from_str(&coverage)?;
        assert_eq!(coverage["total"].to_string(), total);
        let listed: Vec<_> = missing.split(' ').map(|p| format!("{root}/{p}")).collect();
        assert_eq!(coverage["missing"], serde_json::json!(listed));
        let conforms = tool("check-template-conformance");
        let refusal = conforms.refused(&format!("checked={total} unconforming=4 "))?;
        for path in missing.split(' ') {
            has(&refusal, &[&format!("    {path}: Missing AI-hint header")])?;
        }

        // The hints of compiled programs are read once, and again when the settings change.
        let code = "import sys
from mios_tools import ai_tag as t
def read(hint):
    open(sys.argv[1] + '/usr/share/mios/mios.toml', 'w').write(f'[aihints.a]\\npath = \"bin/a\"\\nhint = \"{hint}\"\\n')
    found = t.sidecar_registry(sys.argv[1])
    print(found['bin/a']['hint'], found is t.sidecar_registry(sys.argv[1]))
read('first')
read('second one')";
        let hints = run("python3").args(["-c", code, root]);
        let hints = hints.env("PYTHONPATH", repo().join("usr/lib/mios"));
        assert_eq!(hints.ok()?, "first True\nsecond one True\n");

        let wrapper = run("python3").args(["usr/libexec/mios/mios-ai-tag", "--help"]);
        has(&wrapper.ok()?, &["usage: mios-ai-tag"])
    }),
    (
        "the Rust gates run fmt, clippy and tests in both workspaces",
        || {
            let dir = tree(&[SSOT]);
            let at = |path: &str| dir.path().join(path);
            for workspace in WORKSPACES {
                write(&at(workspace).join("Cargo.toml"), "[workspace]\n");
            }
            stand_in(&at("cargo"), "cargo", CARGO);
            let check = |name| {
                fs::remove_file(at("log")).ok();
                let gate = gate(dir.path(), name).path_first(&at("cargo"));
                gate.env("CARGO_LOG", at("log"))
            };
            let calls = |name| {
                check(name).ok()?;
                Ok::<_, Box<dyn Error>>(fs::read_to_string(at("log"))?)
            };
            // The one call of a verb in a workspace.
            let call = |log: &str, workspace: &str, verb: &str| {
                let mut found = log
                    .lines()
                    .filter(|l| l.contains(&format!("{workspace} :: {verb} ")));
                let one = found
                    .next()
                    .unwrap_or_else(|| panic!("{workspace}: {verb}\n{log}"));
                one.to_owned()
            };

            let quality = calls("check_rust_quality")?;
            let lint = calls("check_native_lint")?;
            for workspace in WORKSPACES {
                has(&call(&quality, workspace, "fmt"), &["--all -- --check"])?;
                has(&call(&quality, workspace, "test"), &["--workspace"])?;
                has(
                    &call(&quality, workspace, "clippy --workspace"),
                    &["-- -D warnings"],
                )?;
                has(&call(&lint, workspace, "fmt --all"), &["-- --check"])?;
                let clippy = call(&lint, workspace, "clippy --workspace");
                has(&clippy, &["--all-targets -- -D warnings", "-Dwarnings"])?;
            }
            // The system crates may not panic either.
            let strict = ["unwrap_used", "panic", "todo"].map(|l| format!("-D clippy::{l}"));
            let strict = strict.each_ref().map(String::as_str);
            has(&call(&quality, "src/mios-rs", "clippy"), &strict)?;
            lacks(&call(&quality, "tools/native", "clippy"), &["clippy::"])?;
            for name in ["mios-ssot-lint", "mios-version-check"] {
                let main = text(&format!("tools/native/{name}/src/main.rs"));
                has(
                    main,
                    &["#![deny(clippy::unwrap_used, clippy::panic, clippy::todo)]"],
                )?;
            }

            for (workspace, verb, why) in [
                (
                    "tools/native",
                    "clippy",
                    "tools/native clippy -D warnings failed",
                ),
                ("src/mios-rs", "fmt", "src/mios-rs is not rustfmt-clean"),
                ("src/mios-rs", "test", "src/mios-rs cargo test failed"),
            ] {
                let bad = at(workspace).join(format!("bad-{verb}"));
                write(&bad, "");
                check("check_rust_quality").refused(why)?;
                fs::remove_file(bad)?;
            }
            let bin = without(dir.path(), &["cargo"]);
            for name in ["check_rust_quality", "check_native_lint"] {
                let bare = || check(name).env("PATH", &bin);
                assert_eq!(bare().done()?.code, 0, "{name} skips without cargo");
                assert!(!at("log").exists());
                bare()
                    .env("MIOS_DRIFT_REQUIRE_TOOLS", "1")
                    .refused("cargo missing")?;
            }
            fs::remove_file(at("src/mios-rs/Cargo.toml"))?;
            check("check_rust_quality")
                .refused("src/mios-rs/Cargo.toml is missing")
                .map(drop)
        },
    ),
    (
        "the native lint refuses a warning and a badly formatted file",
        || {
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
            // Ahead of rustup's own cargo-clippy, which would download a toolchain into the empty HOME.
            let beside = Path::new(&cargo).parent().unwrap();
            let clippy = run(&cargo).args(["clippy", "--version"]).path_first(beside);
            if clippy.done()?.code != 0 {
                return skip("clippy is not installed");
            }
            let lint = |source| {
                let dir = crates(source);
                let gate = gate(dir.path(), "check_native_lint");
                (dir, gate.path_first(beside))
            };
            let (_dir, clean) = lint("pub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n");
            clean.ok()?;
            let (_dir, warns) = lint("pub fn one() -> u32 {\n    let unused = 1;\n    1\n}\n");
            warns.refused("clippy -D warnings failed")?;
            let (_dir, ugly) = lint("pub fn add(a:u32,b:u32)->u32{a+b}\n");
            ugly.refused("fmt --check failed").map(drop)
        },
    ),
    ("every crate is a workspace member that CI tests", || {
        if !installed("cargo") {
            return skip("cargo is not installed");
        }
        const STEPS: &str = "      - run: |\n          cargo test --workspace\n          cargo test --workspace --exclude x\n";
        const WORKFLOW: &str = ".github/workflows/mios-ci.yml";
        let cargo = std::env::var("CARGO").unwrap_or_default();
        let check =
            |root: &Path| gate(root, "check_native_workspace_gated").env("MIOS_CARGO_BIN", &cargo);
        check(repo()).ok()?;
        let one = STEPS.replacen("          cargo test --workspace\n", "", 1);
        let missing_step = "CI workflows run cargo test --workspace 1 time(s) for 2 workspaces";
        for (orphan, workflow, why) in [
            ("", STEPS, ""),
            (
                "tools/native/orphan",
                STEPS,
                "tools/native/orphan has a Cargo.toml",
            ),
            (
                "src/mios-rs/stray",
                STEPS,
                "src/mios-rs/stray has a Cargo.toml",
            ),
            ("", &one, missing_step),
            ("", "", "run cargo test --workspace 0 time(s)"),
        ] {
            let dir = crates("");
            if !orphan.is_empty() {
                add_crate(&dir.path().join(orphan), "orphan", "");
            }
            if !workflow.is_empty() {
                write(&dir.path().join(WORKFLOW), workflow);
            }
            if why.is_empty() {
                has(&check(dir.path()).ok()?, &["fully member-covered"])?;
            } else {
                check(dir.path()).refused(why)?;
            }
        }
        Ok(())
    }),
    (
        "crates share one version and the lock files are tracked",
        || {
            let drift = |root: &Path| {
                let code = format!("eval \"$(sed -n '/^_cargo_manifest_version_drift() {{/,/^}}/p' {GATE})\" && _cargo_manifest_version_drift \"$@\"");
                let root = root.to_str().unwrap();
                run("bash")
                    .args(["-c", &code, "x", root, text("VERSION").trim()])
                    // rustup looks for its toolchains here; with an empty home it downloads one.
                    .env("RUSTUP_HOME", rustup_home())
                    .ok()
            };
            let own = text("VERSION").trim();
            for (package, found) in [
                (
                    "version = \"9.9.9\"\n",
                    "tools/native/deep/down/new/Cargo.toml version = [9.9.9]",
                ),
                ("version.workspace = true\n", ""),
                (
                    &format!("version = \"{own}\"\n[dependencies]\nz = {{ version = \"1\" }}\n"),
                    "",
                ),
                (
                    "version.workspace = true\n[dependencies]\nversion = \"7\"\n",
                    "",
                ),
                (
                    "version = {}\n",
                    "tools/native/Cargo.toml: cargo metadata failed",
                ),
            ] {
                let dir = tempfile::tempdir()?;
                let workspace = |at: &str, member: &str, version: &str, package: &str| {
                    let at = dir.path().join(at);
                    write(&at.join("Cargo.toml"), &format!("[workspace]\nresolver = \"2\"\nmembers = [\"{member}\"]\n[workspace.package]\nversion = \"{version}\"\n"));
                    write(
                        &at.join(member).join("Cargo.toml"),
                        &format!("[package]\nname = \"x\"\nedition = \"2021\"\n{package}"),
                    );
                    write(&at.join(member).join("src/lib.rs"), "");
                };
                workspace("tools/native", "deep/down/new", own, package);
                let said = drift(dir.path())?;
                assert_eq!(said.is_empty(), found.is_empty(), "{package}: {said}");
                has(&said, &[found])?;
                workspace("src/mios-rs", "miosd", "7.7.7", "version = \"8.8.8\"\n");
                has(
                    &drift(dir.path())?,
                    &[
                        "src/mios-rs/Cargo.toml version = [7.7.7]",
                        "src/mios-rs/miosd/Cargo.toml version = [8.8.8]",
                    ],
                )?;
            }
            assert_eq!(drift(repo())?, "");
            assert_eq!(files(r"^(tools/native|src/mios-rs)/Cargo\.lock$").len(), 2);
            for path in files(r"^tools/native/[^/]+/Cargo\.toml$") {
                let version = &parsed(path)["package"]["version"];
                assert!(
                    !version.is_str(),
                    "{path} must take the workspace's version"
                );
            }
            Ok(())
        },
    ),
    ("the supply chain policy denies what it must", || {
        let policy = parsed("tools/native/deny.toml");
        let allowed: Vec<_> = policy["licenses"]["allow"]
            .as_array()
            .unwrap()
            .iter()
            .collect();
        for license in ["MIT", "Apache-2.0", "BSD-3-Clause", "ISC", "Unicode-3.0"] {
            assert!(allowed.contains(&&license.into()), "{license}");
        }
        for license in allowed {
            lacks(license.as_str().unwrap(), &["GPL", "MPL", "EUPL", "CDDL"])?;
        }
        for (table, key) in [
            ("bans", "multiple-versions"),
            ("sources", "unknown-registry"),
            ("sources", "unknown-git"),
            ("advisories", "yanked"),
        ] {
            assert_eq!(policy[table][key].as_str(), Some("deny"), "{table}.{key}");
        }
        let sources = |key: &str| policy["sources"][key].as_array().unwrap().len();
        assert_eq!((sources("allow-git"), sources("allow-registry")), (0, 1));

        let lock = parsed("tools/native/Cargo.lock");
        let mut locked = BTreeMap::<_, BTreeSet<_>>::new();
        for package in lock["package"].as_array().unwrap() {
            let field = |key| package[key].as_str().unwrap();
            locked
                .entry(field("name"))
                .or_default()
                .insert(field("version"));
        }
        let twice: BTreeSet<_> = locked
            .iter()
            .filter(|c| c.1.len() > 1)
            .map(|c| *c.0)
            .collect();
        let skipped = policy["bans"]["skip"].as_array().unwrap().iter();
        let skipped: BTreeSet<_> = skipped.map(|c| c["crate"].as_str().unwrap()).collect();
        let stale: Vec<_> = skipped.difference(&twice).collect();
        assert!(stale.is_empty(), "no longer locked twice: {stale:?}");
        let known: BTreeSet<_> = UNLISTED_DUPLICATES.split(' ').collect();
        let gone: Vec<_> = known.difference(&twice).collect();
        assert!(gone.is_empty(), "drop from UNLISTED_DUPLICATES: {gone:?}");
        let new: Vec<_> = twice
            .iter()
            .filter(|c| !skipped.contains(*c) && !known.contains(*c))
            .collect();
        assert!(new.is_empty(), "a new duplicate crate: {new:?}");
        Ok(())
    }),
    ("the supply chain gate runs cargo-deny", || {
        let dir = tempfile::tempdir()?;
        let bin = without(dir.path(), &["cargo", "cargo-deny"]);
        let check = || gate(repo(), "check_cargo_deny").env("PATH", &bin);
        let absent = check().done()?;
        assert_eq!(absent.code, 0, "{}", absent.err);
        has(&absent.err, &["cargo-deny absent"])?;
        let required = check().env("MIOS_DRIFT_REQUIRE_TOOLS", "1");
        required.refused("cargo-deny is not installed")?;

        stand_in(&bin, "cargo-deny", "#!/bin/sh\n");
        let log = dir.path().join("log");
        let cargo = |code| {
            let script = format!("#!/bin/sh\necho \"$@\" > {}\nexit {code}\n", log.display());
            stand_in(&bin, "cargo", &script);
        };
        cargo(0);
        check().ok()?;
        let asked = fs::read_to_string(&log)?;
        assert!(asked.starts_with("deny --manifest-path "), "{asked}");
        assert!(
            asked.ends_with("/tools/native/Cargo.toml check\n"),
            "{asked}"
        );
        cargo(1);
        check()
            .refused("cargo deny check failed (exit 1)")
            .map(drop)
    }),
    ("the audited shell scripts are clean", || {
        let tool = |name: &str| format!("usr/libexec/mios/{name}");
        let verbs = "mios-apps mios-coderun-session mios-env-probe mios-flatpak-init mios-flatpak-install mios-gui mios-screenshot mios-steamcmd mios-tool-clone mios-window";
        let verbs: Vec<_> = verbs.split(' ').map(tool).collect();
        for verb in &verbs {
            assert!(!repeats_set(text(verb)), "{verb}");
        }
        let [strict, again] = ["set -euo pipefail\n", "set -euo pipefail\n\nset -u\n"];
        assert!(repeats_set(&text(&verbs[0]).replacen(strict, again, 1)));

        let log = "usr/lib/mios/log.sh";
        let audited = [tool("capability-audit.sh"), log.into()];
        for path in &audited {
            // Helpers nothing calls.
            lacks(
                text(path),
                &[
                    "check_pass()",
                    "check_status()",
                    "mios_check_err()",
                    "mios_check_skip()",
                ],
            )?;
        }
        has(text(log), &["mios_check_ok()"])?;
        run("bash").args([log, "--selftest"]).ok()?;

        if !installed("shellcheck") {
            return skip("shellcheck is not installed");
        }
        // Up to 0.10 these four also report code that 0.11 accepts.
        let version = run("shellcheck").args(["--version"]).ok()?;
        let old = Regex::new(r"version: 0\.(\d|10)\.")?.is_match(&version);
        let except = if old {
            "SC2002,SC2015,SC2119,SC2120"
        } else {
            ""
        };
        let check = || run("shellcheck").args([&format!("--exclude={except}")]);
        check().args(audited.iter().chain(&verbs)).ok()?;
        let dir = tempfile::tempdir()?;
        let planted = dir.path().join("planted");
        write(
            &planted,
            &format!("{}\nx=$(true)\n", text(&tool("mios-gui"))),
        );
        check().args([planted]).refused("SC2034").map(drop)
    }),
];
