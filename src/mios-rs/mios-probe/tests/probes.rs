// AI-hint: Integration tests for mios-probe: every threshold comes from SSOT, and an unreadable input never reads as ready.
// AI-related: src/mios-rs/mios-probe/src/main.rs, usr/share/mios/mios.toml

use std::fs;
use std::path::Path;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_mios-probe")
}

fn tree(dir: &Path, toml: &str) {
    fs::create_dir_all(dir.join("usr/share/mios")).unwrap();
    fs::write(dir.join("usr/share/mios/mios.toml"), toml).unwrap();
    fs::write(dir.join("VERSION"), "9.9.9\n").unwrap();
}

const FULL: &str = r#"
[preflight]
min_windows_build = 22000
min_disk_free_gb = 1
min_ram_gb = 1
require_virt = true
require_admin = true

[preflight.build]
required_tools = ["sh"]
min_disk_free_gb = 1

[build.images]
order = ["os"]

[build.images.os]
containerfile = "Containerfile"
"#;

fn run(dir: &Path, args: &[&str]) -> (i32, String) {
    let out = Command::new(bin())
        .args(args)
        .arg("--root")
        .arg(dir)
        .arg("--no-color")
        // The caller's own user tier must not leak into a fixture tree.
        .env("MIOS_USER_TOML", dir.join("no-user/mios.toml"))
        .env_remove("MIOS_VENDOR_TOML")
        .env_remove("MIOS_HOST_TOML")
        .output()
        .unwrap();
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

#[test]
fn a_satisfied_build_host_is_clean() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), FULL);
    fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(0, code, "{out}");
    assert!(out.contains("All pre-flight checks passed"), "{out}");
    assert!(
        out.contains("v9.9.9"),
        "the VERSION file is the title's source: {out}"
    );
}

#[test]
fn a_host_tier_override_is_the_threshold_probed() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), FULL);
    fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
    fs::create_dir_all(d.path().join("etc/mios")).unwrap();
    fs::write(
        d.path().join("etc/mios/mios.toml"),
        "[preflight.build]\nrequired_files = [\"host-only-file\"]\n",
    )
    .unwrap();
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(1, code, "{out}");
    assert!(out.contains("host-only-file missing"), "{out}");
}

#[test]
fn a_missing_required_file_fails_and_names_it() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), FULL);
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(1, code, "{out}");
    assert!(out.contains("Containerfile missing"), "{out}");
    assert!(out.contains("1 error(s)"), "{out}");
}

#[test]
fn each_image_target_containerfile_is_required_from_its_one_declaration() {
    // Renaming the os target's Containerfile moves the requirement with it;
    // nothing else names the file.
    let d = tempfile::tempdir().unwrap();
    tree(
        d.path(),
        &FULL.replace(
            "containerfile = \"Containerfile\"",
            "containerfile = \"Containerfile.os\"",
        ),
    );
    fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(1, code, "{out}");
    assert!(out.contains("Containerfile.os missing"), "{out}");
}

#[test]
fn the_required_tool_list_comes_from_ssot_not_from_code() {
    let d = tempfile::tempdir().unwrap();
    tree(
        d.path(),
        &FULL.replace(
            r#"required_tools = ["sh"]"#,
            r#"required_tools = ["definitely-not-a-real-tool"]"#,
        ),
    );
    fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(1, code, "{out}");
    assert!(
        out.contains("definitely-not-a-real-tool not found"),
        "{out}"
    );
}

#[test]
fn the_disk_floor_comes_from_ssot_not_from_code() {
    // The defect this crate exists to fix: the shell probe compared against a
    // literal 20 while [preflight].min_disk_free_gb said 280.
    let d = tempfile::tempdir().unwrap();
    tree(
        d.path(),
        &FULL.replace("min_disk_free_gb = 1\n", "min_disk_free_gb = 999999\n"),
    );
    fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
    let (_code, out) = run(d.path(), &["build"]);
    assert!(
        out.contains("[WARN]"),
        "an unreachable floor must warn: {out}"
    );
}

/// `df -BG` rounds up, so one KiB short of the floor must still read as too little.
#[test]
fn free_disk_space_is_never_rounded_up() {
    use std::os::unix::fs::PermissionsExt;
    const GIB: u64 = 1024 * 1024;
    for (floor, free, enough, shown) in [
        (27, 27 * GIB - 1, false, "26G"),
        (27, 27 * GIB, true, "27G"),
        (27, 27 * GIB + GIB / 2, true, "27G"),
        (1, GIB - 1, false, "0G"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let build = "[preflight.build]\nrequired_tools = [\"sh\"]\nmin_disk_free_gb = ";
        let toml = FULL.replace(&format!("{build}1"), &format!("{build}{floor}"));
        tree(d.path(), &toml);
        fs::write(d.path().join("Containerfile"), "FROM scratch\n").unwrap();
        let df = d.path().join("bin/df");
        fs::create_dir_all(df.parent().unwrap()).unwrap();
        let answer = format!(
            "#!/bin/sh\ncase \"$*\" in *-BG*) set -- {}G ;; *) set -- {free} ;; esac\n\
             echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             echo \"/dev/x 104857600 1 $1 70% /\"\n",
            free.div_ceil(GIB)
        );
        fs::write(&df, answer).unwrap();
        fs::set_permissions(&df, fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            df.parent().unwrap().display(),
            std::env::var("PATH").unwrap()
        );
        let out = Command::new(bin())
            .args(["build", "--no-color", "--root"])
            .arg(d.path())
            .env("PATH", path)
            .env("MIOS_USER_TOML", d.path().join("no-user/mios.toml"))
            .env_remove("MIOS_VENDOR_TOML")
            .env_remove("MIOS_HOST_TOML")
            .output()
            .unwrap();
        let out = String::from_utf8_lossy(&out.stdout).to_string();
        let line = out.lines().find(|l| l.contains("Disk space")).unwrap();
        assert_eq!(line.contains("OK"), enough, "{line}");
        assert!(line.contains(shown), "{line}");
    }
}

#[test]
fn a_missing_ssot_cannot_run_and_never_reads_as_ready() {
    let d = tempfile::tempdir().unwrap();
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(2, code, "{out}");
    assert!(out.contains("is missing"), "{out}");
}

#[test]
fn a_malformed_ssot_cannot_run() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), "[[[not toml");
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(2, code, "{out}");
    assert!(out.contains("did not parse"), "{out}");
}

#[test]
fn a_missing_threshold_cannot_run_rather_than_skipping_it() {
    let d = tempfile::tempdir().unwrap();
    tree(
        d.path(),
        "[preflight]\n[preflight.build]\nrequired_tools = []\n",
    );
    let (code, out) = run(d.path(), &["build"]);
    assert_eq!(2, code, "{out}");
    assert!(out.contains("min_disk_free_gb is missing"), "{out}");
}

#[test]
fn a_platform_inapplicable_threshold_says_so_instead_of_passing() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), FULL);
    let (_code, out) = run(d.path(), &["host"]);
    assert!(out.contains("[N/A]") || out.contains("[WARN]"), "{out}");
    assert!(out.contains("Windows build"), "{out}");
    // The point: it must never be silently absent from the report.
    assert!(out.contains("Virtualization"), "{out}");
    assert!(out.contains("Administrator"), "{out}");
}

#[test]
fn json_carries_the_same_verdict_per_probe() {
    let d = tempfile::tempdir().unwrap();
    tree(d.path(), FULL);
    let (code, out) = run(d.path(), &["build", "--format", "json"]);
    assert_eq!(1, code, "{out}");
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("valid JSON");
    assert_eq!("preflight", v["probe"]);
    assert_eq!("failed", v["status"]);
    let probes = v["probes"].as_array().unwrap();
    assert!(probes
        .iter()
        .any(|p| p["key"] == "file.Containerfile" && p["verdict"] == "fail"));
}

#[test]
fn an_unknown_probe_set_cannot_run() {
    let out = Command::new(bin()).arg("no-such-set").output().unwrap();
    assert_eq!(Some(2), out.status.code());
}

/// `enroll-mok.sh --key KEY --status` asks a question; it must not enroll the key.
#[test]
fn a_status_flag_turns_an_enrollment_into_a_question() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let dir = tempfile::tempdir().unwrap();
    let ask = |more: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-mok"))
            .args(["enroll", "--key", "x.der"])
            .args(more)
            .env("PATH", "/none")
            .env("MIOS_ROOT", &root)
            .env("MIOS_MOK_LOG_DIR", dir.path())
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    assert_eq!(ask(&["--status"]), "No-secureboot\n");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    assert!(ask(&[]).contains("=== 'MiOS' MOK Enrollment ==="));
    assert_eq!(
        fs::read_dir(&dir).unwrap().count(),
        1,
        "the log goes where it is told"
    );
}
