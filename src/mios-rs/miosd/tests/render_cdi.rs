// AI-hint: Golden-fixture tests for `miosd render-cdi`: byte-identical CDI YAML from the SSOT and from replayed tool output, a GPU-less root that still succeeds, and the unit/module phases.
// AI-related: src/mios-rs/miosd/src/render_cdi.rs, src/mios-rs/miosd/tests/fixtures/cdi, usr/share/mios/mios.toml [gpu.render_cdi]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/cdi")
        .join(name)
}

/// A scratch root holding the real SSOT.
fn scratch() -> tempfile::TempDir {
    let t = tempfile::tempdir().unwrap();
    let dst = t.path().join("usr/share/mios");
    fs::create_dir_all(&dst).unwrap();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../usr/share/mios/mios.toml");
    fs::copy(src, dst.join("mios.toml")).unwrap();
    t
}

fn render(root: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_miosd"))
        .arg("render-cdi")
        .arg("--root")
        .arg(root)
        .args(extra)
        .env("PATH", "/nonexistent")
        .output()
        .unwrap()
}

#[test]
fn ssot_spec_matches_golden() {
    let t = scratch();
    for n in [
        "dev/nvidiactl",
        "dev/nvidia0",
        "dev/dxg",
        "usr/lib/wsl/.keep",
    ] {
        let p = t.path().join(n);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }
    let o = render(
        t.path(),
        &["--phase", "spec", "--vendor", "nvidia", "--stdout"],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(o.stdout, fs::read(fixture("nvidia-ssot.yaml")).unwrap());
    let again = render(
        t.path(),
        &["--phase", "spec", "--vendor", "nvidia", "--stdout"],
    );
    assert_eq!(o.stdout, again.stdout, "render must be deterministic");
}

#[test]
fn replayed_tool_output_matches_golden() {
    let t = scratch();
    let replay = tempfile::tempdir().unwrap();
    fs::copy(
        fixture("nvidia-ctk.cdi.out"),
        replay.path().join("nvidia-ctk.cdi.out"),
    )
    .unwrap();
    let o = render(
        t.path(),
        &[
            "--phase",
            "spec",
            "--vendor",
            "nvidia",
            "--stdout",
            "--replay",
            replay.path().to_str().unwrap(),
        ],
    );
    assert!(o.status.success());
    assert_eq!(o.stdout, fs::read(fixture("nvidia-replay.yaml")).unwrap());
}

#[test]
fn gpu_less_root_succeeds_and_writes_no_spec() {
    let t = scratch();
    let o = render(t.path(), &["--phase", "spec"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(!t.path().join("etc/cdi").exists());
}

#[test]
fn bad_device_in_ssot_fails() {
    let t = scratch();
    let host = t.path().join("etc/mios");
    fs::create_dir_all(&host).unwrap();
    fs::write(
        host.join("mios.toml"),
        "[gpu.cdi.nvidia]\ndevice = \"all\"\n",
    )
    .unwrap();
    let o = render(
        t.path(),
        &["--phase", "spec", "--vendor", "nvidia", "--stdout"],
    );
    assert!(!o.status.success());
}

#[test]
fn unit_phases_link_and_gate() {
    let t = scratch();
    let units = t.path().join("usr/lib/systemd/system");
    fs::create_dir_all(&units).unwrap();
    // refresh requires its official units: missing => failure
    assert!(!render(t.path(), &["--phase", "refresh"]).status.success());
    for u in [
        "nvidia-cdi-refresh.path",
        "nvidia-cdi-refresh.service",
        "mios-gpu-status.service",
    ] {
        fs::write(units.join(u), "").unwrap();
    }
    assert!(render(t.path(), &["--phase", "refresh"]).status.success());
    assert!(render(t.path(), &["--phase", "passthrough"])
        .status
        .success());
    let wants = units.join("multi-user.target.wants");
    assert_eq!(
        fs::read_link(wants.join("mios-gpu-status.service")).unwrap(),
        Path::new("../mios-gpu-status.service")
    );
    assert!(wants.join("nvidia-cdi-refresh.path").exists());
    // vm-gating appends hv_sock once
    let conf = t.path().join("usr/lib/modules-load.d");
    fs::create_dir_all(&conf).unwrap();
    for _ in 0..2 {
        assert!(render(t.path(), &["--phase", "vm-gating"]).status.success());
    }
    assert_eq!(
        fs::read_to_string(conf.join("mios.conf")).unwrap(),
        "hv_sock\n"
    );
}
