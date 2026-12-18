// AI-hint: Golden-master replay of the Python mios-dotfiles-render engine (task 2008): insta .snap per rendered artifact, trycmd .trycmd per verb, run in a MIOS_THEME_ROOT-pinned scratch tree so the output is host-independent.
// AI-related: usr/libexec/mios/mios-dotfiles-render, usr/share/mios/theme/templates, usr/share/mios/mios.toml, tests/test-task-2008-capture-golden-master-trycmd.py
// Regenerate after an INTENDED change: INSTA_UPDATE=always TRYCMD=overwrite cargo test -p miosd --test dotfiles_golden

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
        ("PYTHONHASHSEED", "0".into()),
        // The engine imports mios_cli (usr/libexec/mios) before it adds usr/lib/mios to
        // sys.path, so the scratch root names both; -s (not -I) keeps PYTHONPATH honoured.
        ("PYTHONPATH", format!("{r}/usr/libexec/mios:{r}/usr/lib/mios")),
        ("PYTHONNOUSERSITE", "1".into()),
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

/// `(surface, committed artifact path)` for every registry surface, asked of the engine itself.
fn registry(root: &Path) -> Vec<(String, String)> {
    let code = format!(
        "import importlib.machinery as m,importlib.util as u,json\n\
         l=m.SourceFileLoader('r',{tool:?});s=u.spec_from_loader('r',l);x=u.module_from_spec(s);l.exec_module(x)\n\
         print(json.dumps(sorted([n,x._committed_path(v)] for n,v in x.SURFACES.items())))",
        tool = root.join(TOOL).display().to_string()
    );
    let mut cmd = Command::new("python3");
    cmd.args(["-s", "-c", &code]).env_clear().env("PATH", std::env::var("PATH").unwrap_or_default());
    for (k, v) in pinned_env(root) {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("python3 runs");
    assert!(out.status.success(), "registry probe failed: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).expect("registry probe emits JSON")
}

/// A scratch MIOS_THEME_ROOT holding only what the engine reads and writes.
fn scratch_root(dir: &Path) -> PathBuf {
    let root = dir.join("root");
    for rel in [
        TOOL,
        "usr/libexec/mios/mios_cli.py",
        "usr/lib/mios/mios_toml.py",
        "usr/lib/mios/mios_theme_bridge.py",
        "usr/lib/mios/mios_people.py",
        "usr/lib/mios/mios_db_login.py",
        "usr/lib/mios/mios_db_config.py",
        "usr/share/mios/reference/alias-derivation.tsv",
        "usr/share/mios/mios.toml",
    ] {
        fs::create_dir_all(root.join(rel).parent().unwrap()).unwrap();
        fs::copy(repo().join(rel), root.join(rel)).unwrap();
    }
    copy_tree(&repo().join("usr/share/mios/theme"), &root.join("usr/share/mios/theme"));
    for (_, art) in registry(&root) {
        let src = repo().join(&art);
        if src.is_file() {
            fs::create_dir_all(root.join(&art).parent().unwrap()).unwrap();
            fs::copy(&src, root.join(&art)).unwrap();
        }
    }
    root
}

fn engine(root: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new("python3");
    cmd.arg("-s").arg(root.join(TOOL)).args(args).current_dir(root).env_clear();
    cmd.env("PATH", std::env::var("PATH").unwrap_or_default());
    for (k, v) in pinned_env(root) {
        cmd.env(k, v);
    }
    cmd.output().expect("engine runs")
}

/// insta: `render` every surface, then snapshot every rendered artifact (one .snap each).
#[test]
fn rendered_artifacts_match_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = scratch_root(tmp.path());
    let out = engine(&root, &["render"]);
    assert!(out.status.success(), "render failed: {}", String::from_utf8_lossy(&out.stderr));
    let surfaces = registry(&root);
    assert!(surfaces.len() >= 30, "registry shrank to {} surfaces", surfaces.len());
    let mut settings = insta::Settings::clone_current();
    settings.set_snapshot_path("snapshots");
    settings.set_prepend_module_to_snapshot(false);
    settings.set_omit_expression(true);
    settings.bind(|| {
        for (name, art) in &surfaces {
            let bytes = fs::read(root.join(art)).unwrap_or_else(|_| panic!("{name}: {art} not rendered"));
            insta::assert_snapshot!(format!("artifact-{name}"), String::from_utf8_lossy(&bytes));
        }
    });
}

fn trycmd_cases(cases: &str) {
    let tmp = tempfile::tempdir().unwrap();
    let root = scratch_root(tmp.path());
    let t = trycmd::TestCases::new();
    t.register_bin("mios-dotfiles-render", root.join(TOOL));
    for (k, v) in pinned_env(&root) {
        t.env(k, v);
    }
    t.case(cases);
    t.run();
}

/// trycmd, read-only verbs: whole-tree and per-surface `check`, `diff`, usage and error exits.
#[test]
fn replay_read_only_verbs() {
    trycmd_cases("tests/cmd/ro-*.trycmd");
}

/// trycmd, verbs that write into the scratch root (`render`, `capture`), on their own root.
#[test]
fn replay_writing_verbs() {
    trycmd_cases("tests/cmd/rw-*.trycmd");
}

/// Negative: a palette edit in the scratch SSOT must change a rendered artifact (the fixtures bite).
#[test]
fn palette_edit_changes_the_projection() {
    let tmp = tempfile::tempdir().unwrap();
    let root = scratch_root(tmp.path());
    let before = engine(&root, &["render", "btop"]);
    assert!(before.status.success());
    let theme = root.join("etc/btop/themes/mios.theme");
    let was = fs::read_to_string(&theme).unwrap();
    let toml_path = root.join("usr/share/mios/mios.toml");
    let toml = fs::read_to_string(&toml_path).unwrap();
    assert!(toml.contains("#363450"), "main bg token moved; update this negative case");
    fs::write(&toml_path, toml.replace("#363450", "#010203")).unwrap();
    assert!(engine(&root, &["render", "btop"]).status.success());
    assert_ne!(was, fs::read_to_string(&theme).unwrap(), "palette edit left the artifact unchanged");
    assert_eq!(engine(&root, &["check", "btop"]).status.code(), Some(0));
}
