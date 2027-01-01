// AI-hint: Two-sided integration test suite for mios-template-compile (ADR-0021, Law 14).
// AI-doc: usr/share/doc/mios/manual/tools.md
// AI-related: tools/native/mios-template-compile/src/main.rs, automation/98-drift-checks.sh, src/mios-rs/mios-tests/src/repo_checks/faults/mod.rs

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn get_repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("Failed to find repo root from CARGO_MANIFEST_DIR")
        .to_path_buf()
}

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mios-template-compile")
}

#[test]
fn test_compile_templates_cli_e2e() {
    let source = get_repo_root().join("usr/share/mios");
    let fixture = tempfile::Builder::new()
        .prefix("mios-template-compile-")
        .tempdir()
        .expect("create compiler fixture");
    let root = fixture.path();
    let templates_dir = root.join("usr/share/mios/templates");
    fs::create_dir_all(&templates_dir).expect("create fixture templates directory");
    fs::copy(
        source.join("mios.toml"),
        root.join("usr/share/mios/mios.toml"),
    )
    .expect("copy mios.toml");
    for entry in fs::read_dir(source.join("templates")).expect("read authored templates") {
        let entry = entry.expect("read template directory entry");
        if entry.path().is_file() {
            fs::copy(entry.path(), templates_dir.join(entry.file_name())).expect("copy template");
        }
    }
    let bin_path = bin();

    // 1. Positive control: standard check mode passes with exit code 0
    let output = Command::new(bin_path)
        .arg("--root")
        .arg(root)
        .arg("--check")
        .output()
        .expect("Failed to execute mios-template-compile --check");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(
        output.status.success(),
        "mios-template-compile --check failed with code {:?}\nstdout: {}\nstderr: {}",
        output.status.code(),
        stdout,
        stderr
    );
    // The expected count comes from the SSOT and the tree, not a literal that goes
    // stale at every new template: each [templates.<type>] key whose file sits in
    // usr/share/mios/templates/ (a pass needs every template file registered).
    let ssot: toml::Value = toml::from_str(
        &fs::read_to_string(root.join("usr/share/mios/mios.toml")).expect("read mios.toml"),
    )
    .expect("parse mios.toml");
    let expected_count = ssot["templates"]
        .as_table()
        .expect("mios.toml has a [templates] table")
        .keys()
        .filter(|name| templates_dir.join(name).is_file())
        .count();
    assert!(expected_count > 0, "no registered template files");
    let expected = format!(
        "[compile-templates] PASS: All {expected_count} templates compiled/validated successfully."
    );
    assert!(
        stdout.contains(&expected),
        "Expected success message not found in stdout: {}",
        stdout
    );

    // 2. A planted bytecode cache leaves the template count and status unchanged.
    let pycache = templates_dir.join("__pycache__");
    fs::create_dir(&pycache).expect("plant bytecode cache directory");
    fs::write(pycache.join("x.pyc"), b"\xff\x00").expect("plant bytecode cache file");
    let output_json = Command::new(bin_path)
        .arg("--root")
        .arg(root)
        .arg("--check")
        .arg("--format")
        .arg("json")
        .output()
        .expect("Failed to execute mios-template-compile --format json --check");

    assert!(
        output_json.status.success(),
        "planted bytecode cache caused a false failure: {}",
        String::from_utf8_lossy(&output_json.stderr)
    );
    let json_val: serde_json::Value =
        serde_json::from_slice(&output_json.stdout).expect("Failed to parse JSON output");
    assert_eq!(json_val["status"], "clean");
    assert_eq!(json_val["subcommand"], "compile-templates");
    assert_eq!(json_val["violations"], 0);
    assert_eq!(json_val["templates_count"], expected_count);

    // 3. A real authored template still fails validation with the cache present.
    let toml_tmpl = templates_dir.join("toml-config");
    {
        let mut mutated = fs::read_to_string(&toml_tmpl).expect("read toml-config");
        mutated.push_str("\nINVALID_SYNTAX_BOGUS {{\n");
        fs::write(&toml_tmpl, mutated.as_bytes()).expect("write mutated toml-config");

        let neg_output = Command::new(bin_path)
            .arg("--root")
            .arg(root)
            .arg("--check")
            .output()
            .expect("Failed to execute negative control");

        assert_eq!(neg_output.status.code(), Some(1));
        let neg_stderr = String::from_utf8_lossy(&neg_output.stderr);
        assert!(
            neg_stderr
                .contains("[compile-templates] FAIL: 1 template(s) failed compilation/validation:"),
            "Expected FAIL message in stderr, got: {}",
            neg_stderr
        );
        assert!(
            neg_stderr.contains("toml-config: TOML Parse Error:"),
            "Expected toml-config TOML Parse Error in stderr, got: {}",
            neg_stderr
        );

        // Also test JSON output format on failure
        let neg_json_output = Command::new(bin_path)
            .arg("--root")
            .arg(root)
            .arg("--check")
            .arg("--format")
            .arg("json")
            .output()
            .expect("Failed to execute negative JSON control");

        assert_eq!(neg_json_output.status.code(), Some(1));
        let neg_json: serde_json::Value = serde_json::from_slice(&neg_json_output.stderr)
            .expect("Failed to parse JSON error output");
        assert_eq!(neg_json["status"], "drift");
        assert_eq!(neg_json["violations"], 1);
        assert_eq!(neg_json["templates_count"], expected_count);
        assert!(neg_json["failures"]["toml-config"]
            .as_str()
            .unwrap()
            .contains("TOML Parse Error:"));
        fs::copy(source.join("templates/toml-config"), &toml_tmpl)
            .expect("restore fixture template");
    }

    // 4. Negative control: inject an unregistered template
    let unreg_tmpl = templates_dir.join("unregistered-test-template");
    {
        fs::write(&unreg_tmpl, b"valid = \"content\"\n").expect("write unregistered template");

        let neg_output = Command::new(bin_path)
            .arg("--root")
            .arg(root)
            .arg("--check")
            .output()
            .expect("Failed to execute unregistered negative control");

        assert!(
            !neg_output.status.success(),
            "Expected failure on unregistered template, but got exit code 0"
        );
        let neg_stderr = String::from_utf8_lossy(&neg_output.stderr);
        assert!(
            neg_stderr
                .contains("unregistered-test-template: Not registered in mios.toml [templates.*]"),
            "Expected unregistered failure in stderr, got: {}",
            neg_stderr
        );
        fs::remove_file(&unreg_tmpl).expect("remove unregistered fixture template");
    }

    // 5. Negative control: missing directory
    let missing_output = Command::new(bin_path)
        .arg("--root")
        .arg(root.join("nonexistent_path_42"))
        .arg("--check")
        .output()
        .expect("Failed to execute missing root control");

    assert!(
        !missing_output.status.success(),
        "Expected failure on nonexistent root, but got exit code 0"
    );
    let missing_stderr = String::from_utf8_lossy(&missing_output.stderr);
    assert!(
        missing_stderr.contains("[compile-templates] Templates directory not found:"),
        "Expected directory not found error in stderr, got: {}",
        missing_stderr
    );

    // 6. Post-restoration check: tree passes cleanly
    let restored_output = Command::new(bin_path)
        .arg("--root")
        .arg(root)
        .arg("--check")
        .output()
        .expect("Failed to execute post-restoration check");

    assert!(
        restored_output.status.success(),
        "Post-restoration check failed"
    );
}

fn fixture_root(source: &std::path::Path) -> tempfile::TempDir {
    let fixture = tempfile::Builder::new()
        .prefix("mios-template-walk-")
        .tempdir()
        .expect("create walk fixture");
    let templates_dir = fixture.path().join("usr/share/mios/templates");
    fs::create_dir_all(&templates_dir).expect("create fixture templates directory");
    fs::copy(
        source.join("mios.toml"),
        fixture.path().join("usr/share/mios/mios.toml"),
    )
    .expect("copy mios.toml");
    for entry in fs::read_dir(source.join("templates")).expect("read templates") {
        let entry = entry.expect("read entry");
        if entry.path().is_file() {
            fs::copy(entry.path(), templates_dir.join(entry.file_name())).expect("copy template");
        }
    }
    fixture
}

fn check(root: &std::path::Path) -> std::process::Output {
    Command::new(bin())
        .arg("--root")
        .arg(root)
        .arg("--check")
        .output()
        .expect("run mios-template-compile --check")
}

#[test]
fn test_walk_skips_editor_and_build_leftovers() {
    let fixture = fixture_root(&get_repo_root().join("usr/share/mios"));
    let templates_dir = fixture.path().join("usr/share/mios/templates");
    for name in ["x~", "x.swp", "#x#"] {
        fs::write(templates_dir.join(name), b"\xff\x00{{ junk").expect("plant leftover");
    }
    fs::create_dir(templates_dir.join("__pycache__")).expect("plant cache dir");
    fs::write(templates_dir.join("__pycache__/x.pyc"), b"\xff").expect("plant pyc");
    let out = check(fixture.path());
    assert!(
        out.status.success(),
        "leftovers caused a false failure: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn test_walk_still_fails_unregistered_real_file() {
    let fixture = fixture_root(&get_repo_root().join("usr/share/mios"));
    let templates_dir = fixture.path().join("usr/share/mios/templates");
    fs::write(templates_dir.join("x~"), b"junk").expect("plant leftover");
    fs::write(templates_dir.join("real-unregistered"), b"a = 1\n").expect("plant real file");
    let out = check(fixture.path());
    assert!(!out.status.success(), "unregistered file must still fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("real-unregistered: Not registered in mios.toml [templates.*]"));
    assert!(
        !stderr.contains("x~:"),
        "leftover must not be reported: {stderr}"
    );
}

#[test]
fn a_broken_template_is_refused_by_the_validator_of_its_type() {
    const TOML: &str = "../mios.toml";
    let source = get_repo_root().join("usr/share/mios");
    #[rustfmt::skip]
    let rows: [(&str, &str, &str, &[&str]); 11] = [
        ("rust", "pub fn hello() {", "pub fn hello( {", &["rust", "unclosed"]),
        ("typescript", "console.log(\"Hello", "console.log(\"Hello\n", &["typescript", "unterminated"]),
        ("powershell", "param()", "param(", &["powershell", "unclosed"]),
        ("systemd-unit", "[Service]", "[Servce]", &["systemd-unit", "unknown section"]),
        ("systemd-unit", "Type=simple", "Type simple", &["systemd-unit", "not Key=Value"]),
        ("quadlet-container", "Image={{image}}\n", "", &["quadlet-container", "Image="]),
        ("adr", "## Decision", "## Decide", &["adr", "## Decision"]),
        ("roadmap", "<!-- ROADMAP_INDEX_END -->", "", &["roadmap", "ROADMAP_INDEX"]),
        // A type with neither a validator nor a reason to go without one.
        (TOML, "\n[templates.rust]\n", "\n[templates.newtype]\nmatch = 'x'\n[templates.rust]\n",
            &["newtype", "fail-closed"]),
        (TOML, "\npam = \"PAM ", "\n# pam = \"PAM ", &["pam", "fail-closed"]),
        (TOML, "[template_validation.unvalidated]\n",
            "[template_validation.unvalidated]\nrust = 'x'\nyaml = ''\n",
            &["stale allowlist entry", "no reason"]),
    ];
    for (file, old, new, wanted) in rows {
        let fixture = fixture_root(&source);
        let templates_dir = fixture.path().join("usr/share/mios/templates");
        if new.contains("newtype") {
            fs::write(templates_dir.join("newtype"), "x\n").unwrap();
        }
        let path = templates_dir.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(old), "{file} has no {old}");
        fs::write(&path, text.replacen(old, new, 1)).unwrap();
        let out = check(fixture.path());
        let printed = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
        assert_eq!(out.status.code(), Some(1), "{file}: {printed}");
        for text in wanted {
            assert!(printed.contains(text), "{file}: no {text} in {printed}");
        }
    }
}
