// AI-hint: Golden-master replay of mios-dotfiles-render, started as the link to miosd it is installed as: insta .snap per rendered artifact, trycmd .trycmd per verb, run in a MIOS_THEME_ROOT-pinned scratch tree so the output is host-independent.
// AI-related: src/mios-rs/mios-runtime/src/port/mios_dotfiles_render.rs, src/mios-rs/miosd/src/dotfiles/, usr/share/mios/theme/templates, usr/share/mios/mios.toml, tests/test-task-2008-capture-golden-master-trycmd.py
// Regenerate after an INTENDED change: INSTA_UPDATE=always TRYCMD=overwrite cargo test -p miosd --test dotfiles_golden

use miosd::dotfiles::json_merge::json_merge;
use miosd::dotfiles::registry::Registry;
use regex::Regex;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const MIOSD: &str = env!("CARGO_BIN_EXE_miosd");
const TOOL: &str = "usr/libexec/mios/mios-dotfiles-render";
/// HOME used by every recorded run; `diff` prints it, so it is fixed text.
const GOLDEN_HOME: &str = "/nonexistent-golden-home";

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// The env that pins the engine to `root` and switches the host/user TOML layers off.
fn pinned_env(root: &Path) -> Vec<(String, String)> {
    let r = root.display().to_string();
    [
        ("MIOS_THEME_ROOT", r.clone()),
        ("MIOS_TOML_ROOT", r.clone()),
        ("MIOS_VENDOR_TOML", format!("{r}/usr/share/mios/mios.toml")),
        ("MIOS_VENDOR_TOML_D", format!("{r}/usr/lib/mios/mios.d")),
        ("MIOS_HOST_TOML", "/nonexistent.toml".into()),
        ("MIOS_HOST_TOML_D", "/nonexistent.d".into()),
        ("MIOS_USER_TOML", "/nonexistent.toml".into()),
        ("MIOS_USER_TOML_D", "/nonexistent.d".into()),
        ("MIOS_BOOTSTRAP_ROOT", format!("{r}/no-bootstrap")),
        ("HOME", GOLDEN_HOME.into()),
        ("USERPROFILE", GOLDEN_HOME.into()),
        ("LC_ALL", "C".into()),
        // The theme bridge shells out to mios-gen for keymap rows: pin it absent so the
        // recording does not depend on whether this host has the generator installed.
        ("MIOS_GEN", "/nonexistent-golden-mios-gen".into()),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect()
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let (src, dst) = (entry.path(), to.join(entry.file_name()));
        if entry.file_type().unwrap().is_dir() {
            copy_tree(&src, &dst);
        } else {
            fs::copy(&src, &dst).unwrap();
        }
    }
}

/// `(surface, committed artifact path)` for every registry surface in the scratch mios.toml.
fn registry(root: &Path) -> Vec<(String, String)> {
    let registry = Registry::from_root(root).expect("registry loads");
    let mut surfaces: Vec<_> = registry
        .surfaces()
        .iter()
        .map(|s| (s.name.clone(), s.committed_path().unwrap().to_string()))
        .collect();
    surfaces.sort();
    surfaces
}

/// A scratch MIOS_THEME_ROOT holding only what the engine reads and writes.
fn scratch_root(dir: &Path) -> PathBuf {
    let root = dir.join("root");
    for rel in [
        "usr/share/mios/reference/alias-derivation.tsv",
        "usr/share/mios/mios.toml",
    ] {
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        fs::copy(repo().join(rel), root.join(rel)).unwrap();
    }
    fs::create_dir_all(root.join(TOOL).parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(MIOSD, root.join(TOOL)).unwrap();
    copy_tree(
        &repo().join("usr/share/mios/theme"),
        &root.join("usr/share/mios/theme"),
    );
    for (_, art) in registry(&root) {
        let src = repo().join(&art);
        if src.is_file() {
            fs::create_dir_all(root.join(&art).parent().unwrap()).unwrap();
            fs::copy(&src, root.join(&art)).unwrap();
        }
    }
    root
}

fn engine(root: &Path, args: &[&str]) -> Output {
    start(&root.join(TOOL), root, args)
}

fn start(program: &Path, root: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(program);
    cmd.args(args).current_dir(root).env_clear();
    cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
    for (k, v) in pinned_env(root) {
        cmd.env(k, v);
    }
    cmd.output().expect("miosd runs")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The recordings of the engine itself: one insta .snap per artifact, one trycmd file per verb.
#[test]
fn engine_replays_the_recorded_artifacts_and_verbs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = scratch_root(tmp.path());
    let out = engine(&root, &["render"]);
    assert!(out.status.success(), "render: {}", text(&out.stderr));
    let surfaces = registry(&root);
    let count = surfaces.len();
    assert!(count >= 30, "registry shrank to {count} surfaces");
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("snapshots");
    settings.set_prepend_module_to_snapshot(false);
    settings.set_omit_expression(true);
    // Every recording is replayed before the test fails, so one stale recording hides no other.
    let mut failed = Vec::new();
    for (name, art) in &surfaces {
        let replay = || {
            let bytes =
                fs::read(root.join(art)).unwrap_or_else(|_| panic!("{name}: {art} not rendered"));
            insta::assert_snapshot!(format!("artifact-{name}"), String::from_utf8_lossy(&bytes));
        };
        if catch_unwind(AssertUnwindSafe(|| settings.bind(replay))).is_err() {
            failed.push(name.as_str());
        }
    }

    // Verbs that write into the scratch root (`render`, `capture`), then the read-only ones
    // (`check`, `diff`, usage and error exits), each on a root of its own.
    for cases in ["tests/cmd/rw-*.trycmd", "tests/cmd/ro-*.trycmd"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = scratch_root(tmp.path());
        let t = trycmd::TestCases::new();
        // The recordings hold stderr before stdout; the program writes them in turn.
        let ordered = tmp.path().join("ordered");
        let script = format!(
            "#!/bin/sh\nout=$('{}' \"$@\"); code=$?\n[ -z \"$out\" ] || printf '%s\\n' \"$out\"\nexit $code\n",
            root.join(TOOL).display()
        );
        fs::write(&ordered, script).unwrap();
        fs::set_permissions(&ordered, fs::Permissions::from_mode(0o755)).unwrap();
        t.register_bin("mios-dotfiles-render", ordered);
        for (k, v) in pinned_env(&root) {
            t.env(k, v);
        }
        t.case(cases);
        if catch_unwind(AssertUnwindSafe(|| t.run())).is_err() {
            failed.push(cases);
        }
    }
    assert!(failed.is_empty(), "recordings that differ: {failed:?}");
}

/// `miosd dotfiles` verbs and `json_merge` on live runs, where the text depends on the SSOT.
#[test]
fn dotfiles_verbs_forward_sync_render_capture_and_merge() {
    let tmp = tempfile::tempdir().unwrap();

    // Every verb reaches its program with the names and flags it was given; any other verb is refused.
    for (args, code, stdout, stderr) in [
        (
            &["render", "x"][..],
            1,
            "",
            "[mios-dotfiles-render] render: ",
        ),
        (&["check", "x"], 0, "check x\n", ""),
        (
            &["capture"],
            2,
            "",
            "[mios-dotfiles-render] capture needs a surface name (or 'all')\n",
        ),
        (&["apply", "x", "y"], 0, "apply x y\n", ""),
        (&["apply", "x", "--dry-run"], 0, "apply x --dry-run\n", ""),
        (&["diff", "x"], 0, "diff x\n", ""),
        (&["bogus"], 2, "", "error: invalid value 'bogus'"),
    ] {
        let mut cmd = Command::new(MIOSD);
        cmd.arg("dotfiles")
            .args(args)
            .current_dir(tmp.path())
            .env("MIOS_DOTFILES_ENGINE", "/bin/echo");
        let out = cmd.output().unwrap();
        let err = text(&out.stderr);
        assert_eq!(out.status.code(), Some(code), "{args:?}: {err}");
        assert_eq!(text(&out.stdout), stdout, "{args:?}");
        assert!(err.starts_with(stderr), "{args:?}: {err}");
    }

    let root = scratch_root(tmp.path());
    let toml_path = root.join("usr/share/mios/mios.toml");
    let ssot = fs::read_to_string(&toml_path).unwrap();
    let template = root.join("usr/share/mios/theme/templates/btop-mios.theme.tmpl");
    let artifact = root.join("etc/btop/themes/mios.theme");

    // `status` and `sync` start the engine by its installed path and read what it reports.
    let home = tmp.path().join("home");
    fs::create_dir(&home).unwrap();
    let live = home.join(".config/btop/themes/mios.theme");
    for (args, says, written) in [
        (["status", "btop"], "  btop  would-change  ", false),
        (["sync", "btop"], "  btop  applied       ", true),
        (["status", "btop"], "  btop  up-to-date    ", true),
    ] {
        let mut cmd = Command::new(MIOSD);
        cmd.arg("dotfiles")
            .args(args)
            .env_clear()
            .envs(pinned_env(&root))
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &home);
        let out = cmd.output().unwrap();
        let (stdout, err) = (text(&out.stdout), text(&out.stderr));
        let line = format!("{says}{}\n", live.display());
        assert_eq!(out.status.code(), Some(0), "{args:?}: {err}");
        assert!(stdout.contains(&line), "{args:?}: {stdout}");
        assert_eq!(live.is_file(), written, "{args:?}");
    }

    let label = "a palette edit changes the artifact";
    assert!(engine(&root, &["render", "btop"]).status.success());
    let was = fs::read_to_string(&artifact).unwrap();
    assert!(
        ssot.contains("#363450"),
        "main bg token moved; update this negative case"
    );
    fs::write(&toml_path, ssot.replace("#363450", "#010203")).unwrap();
    assert!(
        engine(&root, &["render", "btop"]).status.success(),
        "{label}"
    );
    assert_ne!(was, fs::read_to_string(&artifact).unwrap(), "{label}");
    let check = engine(&root, &["check", "btop"]).status.code();
    assert_eq!(check, Some(0), "{label}");
    fs::write(&toml_path, &ssot).unwrap();

    // `render` and `capture` with --root: byte fidelity, the lossy refusal and the guards.
    let run = |args: &[&str]| {
        let at = root.display().to_string();
        let args = [&["dotfiles"], args, &["--root", &at]].concat();
        let out = start(Path::new(MIOSD), &root, &args);
        (out.status.code().unwrap(), text(&out.stderr))
    };
    fs::remove_file(&artifact).unwrap();
    let label = "render writes bytes and capture round trips";
    assert_eq!(run(&["render", "btop"]), (0, String::new()), "{label}");
    let rendered = fs::read_to_string(&artifact).unwrap();
    assert!(
        !rendered.is_empty() && !rendered.contains("@MIOS:"),
        "{label}"
    );
    assert_eq!(run(&["capture", "btop"]).0, 0, "{label}");
    // Equal palette values share one token, so the second render is compared, not the template.
    assert_eq!(run(&["render", "btop"]).0, 0, "{label}");
    assert_eq!(fs::read_to_string(&artifact).unwrap(), rendered, "{label}");

    let label = "capture refuses a lossy round trip";
    let upper = Regex::new("#[0-9A-F]{6}").unwrap();
    let hex = upper
        .find_iter(&rendered)
        .map(|m| m.as_str())
        .find(|hex| hex.to_lowercase() != *hex)
        .unwrap();
    fs::write(&artifact, rendered.replacen(hex, &hex.to_lowercase(), 1)).unwrap();
    let before = fs::read(&template).unwrap();
    let (code, err) = run(&["capture", "btop"]);
    assert_eq!(code, 1, "{label}");
    assert!(err.contains("LOSSY round-trip"), "{label}: {err}");
    assert_eq!(fs::read(&template).unwrap(), before, "{label}");

    let label = "render preserves CRLF";
    fs::write(&template, [&before[..], b"# line @MIOS:bg@\r\n"].concat()).unwrap();
    assert_eq!(run(&["render", "btop"]).0, 0, "{label}");
    let bytes = fs::read(&artifact).unwrap();
    assert!(bytes.ends_with(b"\r\n"), "{label}");
    assert!(!bytes.windows(2).any(|pair| pair == b"\r\r"), "{label}");

    for (args, code, says) in [
        (
            &["capture", "btop-conf"][..],
            0,
            &["settings surface", "hand-authored", "skipping"][..],
        ),
        (
            &["capture", "vscode-colors"],
            0,
            &["kind=json-merge", "skipping"],
        ),
        (&["capture"], 2, &[]),
        (&["capture", "nope"], 2, &[]),
    ] {
        let (got, err) = run(args);
        assert_eq!(got, code, "{args:?}: {err}");
        assert!(
            says.iter().all(|part| err.contains(part)),
            "{args:?}: {err}"
        );
    }

    // `json_merge` against the renderer, the committed fixtures and small documents.
    let surfaces = Registry::from_root(&root).unwrap();
    let color = Regex::new("#[0-9A-Fa-f]{6,8}").unwrap();
    let colorless = |text: &str| color.replace_all(text, "#").into_owned();
    let names = |merged: &str| -> Vec<String> {
        let doc: serde_json::Value = serde_json::from_str(merged).unwrap();
        let schemes = doc["schemes"].as_array().unwrap().iter();
        schemes
            .map(|s| s["name"].as_str().unwrap().into())
            .collect()
    };
    for (name, fixture) in [
        ("vscode-colors", "vscode-settings"),
        ("windows-terminal", "windows-terminal-settings"),
    ] {
        // The same template as a whole-file surface is the owned subtree before the merge.
        let template = &surfaces.get(name).unwrap().template;
        let more = format!("\n[dotfiles.registry.owned-{name}]\ntemplate = \"{template}\"\ntarget = \"owned-{name}\"\n");
        fs::write(&toml_path, format!("{ssot}{more}")).unwrap();
        let render = |surface: &str| {
            let to = tmp.path().join(surface);
            let out = engine(&root, &["render", surface, "--out", to.to_str().unwrap()]);
            assert!(out.status.success(), "{surface}: {}", text(&out.stderr));
            fs::read_to_string(to).unwrap()
        };
        let committed = |kind: &str| {
            let path = format!("usr/share/mios/theme/fixtures/{fixture}.{kind}.json");
            fs::read_to_string(repo().join(path)).unwrap()
        };
        let merged = json_merge(&render(&format!("owned-{name}")), &committed("base")).unwrap();
        assert_eq!(
            merged,
            render(name),
            "{name}: matches the renderer byte for byte"
        );
        // The committed palette may lag the live one: structure, order and foreign keys must match.
        assert_eq!(
            colorless(&merged),
            colorless(&committed("expected")),
            "{name}: matches the committed file"
        );
        if name == "windows-terminal" {
            let schemes = names(&merged);
            assert!(
                schemes.iter().any(|s| s == "Campbell"),
                "foreign scheme survives: {schemes:?}"
            );
            let ours = schemes.iter().filter(|s| *s == "MiOS").count();
            assert_eq!(ours, 1, "one MiOS scheme");
            let doc: serde_json::Value = serde_json::from_str(&merged).unwrap();
            let help = "https://aka.ms/terminal-documentation";
            assert_eq!(doc["$help"], help, "url survives");
        }
    }
    for (label, owned, base, exit, says) in [
        (
            "unparseable base",
            "{\"a\": 1}",
            "{\"schemes\": [",
            2,
            "REFUSED",
        ),
        ("unparseable owned", "{\"a\": ", "{}", 3, ""),
    ] {
        let refused = json_merge(owned, base).unwrap_err();
        assert_eq!(refused.exit, exit, "{label}");
        let message = refused.message;
        assert!(message.contains(says), "{label}: {message}");
    }
    let schemes = json_merge(
        r#"{"schemes": [{"name": "MiOS", "x": 1}]}"#,
        r#"{"schemes": [{"name": "Mine"}, {"name": "Other"}]}"#,
    );
    assert_eq!(
        names(&schemes.unwrap()),
        ["Mine", "Other", "MiOS"],
        "schemes never replaced wholesale"
    );
    assert_eq!(
        json_merge(r#"{"list": [1]}"#, r#"{"z": 1, "list": [1, 2], "a": 2.50}"#).unwrap(),
        "{\n  \"z\": 1,\n  \"list\": [\n    1\n  ],\n  \"a\": 2.50\n}\n",
        "non-keyed array replaced and foreign order kept"
    );
}
