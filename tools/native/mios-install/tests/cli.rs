// AI-hint: Integration tests for the mios-install CLI -- plan shape, SSOT-sourced values, and every refusal path that must never reach podman.
// AI-related: tools/native/mios-install/src/main.rs, tools/native/mios-install/src/lib.rs
// AI-functions: run, fixture

use std::fs;
use std::path::Path;
use std::process::Command;

fn run(args: &[&str]) -> (i32, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_mios-install"))
        .args(args)
        // SSOT values arrive through the environment first, as from a unit.
        .env("MIOS_IMAGE_REF", "registry.example/mios:test")
        .env("MIOS_BOOTC_INSTALL_BOUND_IMAGES", "stored")
        .env("MIOS_BOOTC_INSTALL_ROOT_MIN_GB", "80")
        .env("MIOS_LOCAL_TAG", "localhost/mios:test")
        .env("MIOS_SECURITY_COMPOSEFS_MODE", "verity")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    let mut s = String::from_utf8_lossy(&out.stdout).to_string();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.code().unwrap_or(-1), s)
}

fn fixture(sys: &Path, efi: bool) {
    let d = sys.join("block/vdz");
    fs::create_dir_all(d.join("queue")).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(d.join("device")).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        d.join("size"),
        format!("{}", 200u64 * 1024 * 1024 * 1024 / 512),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::write(d.join("queue/rotational"), "0").unwrap_or_else(|e| panic!("{e}"));
    if efi {
        fs::create_dir_all(sys.join("firmware/efi")).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn a_mock_dry_run_plans_the_images_own_bootc_on_the_best_disk() {
    let (code, out) = run(&["disk", "--auto-select", "--mock", "--dry-run", "--json"]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["image_ref"], "registry.example/mios:test");
    assert_eq!(v["target"]["device_path"], "/dev/nvme0n1");
    assert_eq!(v["executed"], false);
    let cmd: Vec<&str> = v["command"]
        .as_array()
        .unwrap_or_else(|| panic!("{out}"))
        .iter()
        .filter_map(|s| s.as_str())
        .collect();
    assert_eq!(&cmd[..2], ["podman", "run"]);
    assert!(cmd.join(" ").contains("registry.example/mios:test bootc install to-disk --wipe --bound-images stored /dev/nvme0n1"));
}

#[test]
fn the_disk_backing_the_running_system_is_refused() {
    let (code, out) = run(&["disk", "--target-disk", "/dev/sdb", "--mock", "--json"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("backs the running system"), "{out}");
}

#[test]
fn a_real_install_without_yes_is_refused_before_podman() {
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    fixture(t.path(), true);
    let sys = t.path().to_string_lossy().to_string();
    let (code, out) = run(&["disk", "--target-disk", "vdz", "--sysfs", &sys]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("pass --yes to confirm"), "{out}");
}

#[test]
fn legacy_bios_is_refused_unless_forced() {
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    fixture(t.path(), false);
    let sys = t.path().to_string_lossy().to_string();
    let (code, out) = run(&["disk", "--auto-select", "--sysfs", &sys, "--dry-run"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("UEFI"), "{out}");
    let (code, out) = run(&[
        "disk",
        "--auto-select",
        "--sysfs",
        &sys,
        "--dry-run",
        "--force",
    ]);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("/dev/vdz"), "{out}");
}

#[test]
fn a_filesystem_bootc_does_not_support_is_a_usage_error() {
    let (code, out) = run(&["disk", "--auto-select", "--mock", "--filesystem", "zfs"]);
    assert_eq!(code, 2, "{out}");
}

#[test]
fn the_filesystem_flag_is_passed_only_when_given() {
    let (_, out) = run(&[
        "disk",
        "--auto-select",
        "--mock",
        "--dry-run",
        "--filesystem",
        "btrfs",
    ]);
    assert!(
        out.contains("--bound-images stored --filesystem btrfs /dev/nvme0n1"),
        "{out}"
    );
}

#[test]
fn existing_root_plans_over_the_running_system_and_needs_yes() {
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    fixture(t.path(), true);
    let sys = t.path().to_string_lossy().to_string();
    let mounts = mount_table(t.path(), "ext4");
    let (code, out) = run(&[
        "existing-root",
        "--sysfs",
        &sys,
        "--mounts",
        &mounts,
        "--dry-run",
        "--cleanup",
        "--json",
    ]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    let cmd = v["command"]
        .as_array()
        .unwrap_or_else(|| panic!("{out}"))
        .iter()
        .filter_map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(cmd.contains("-v /:/target"), "{cmd}");
    assert!(cmd.ends_with("registry.example/mios:test bootc install to-existing-root --acknowledge-destructive --bound-images stored --cleanup"), "{cmd}");
    let (code, out) = run(&["existing-root", "--sysfs", &sys, "--mounts", &mounts]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("pass --yes to confirm"), "{out}");
}

fn mount_table(dir: &Path, root_fstype: &str) -> String {
    let p = dir.join("mounts");
    fs::write(
        &p,
        format!("/dev/vda4 / {root_fstype} rw 0 0\nproc /proc proc rw 0 0\n"),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    p.to_string_lossy().to_string()
}

#[test]
fn existing_root_refuses_verity_on_an_xfs_root_before_podman_unless_forced() {
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    fixture(t.path(), true);
    let sys = t.path().to_string_lossy().to_string();
    let mounts = mount_table(t.path(), "xfs");
    let (code, out) = run(&[
        "existing-root",
        "--sysfs",
        &sys,
        "--mounts",
        &mounts,
        "--yes",
    ]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("[security].composefs_mode"), "{out}");
    assert!(out.contains("\"xfs\""), "{out}");
    assert!(!out.contains("podman"), "{out}");
    let (code, out) = run(&[
        "existing-root",
        "--sysfs",
        &sys,
        "--mounts",
        &mounts,
        "--force",
        "--dry-run",
    ]);
    assert_eq!(code, 0, "{out}");
}

#[test]
fn disk_flags_are_refused_for_existing_root_and_vice_versa() {
    assert_eq!(run(&["existing-root", "--target-disk", "/dev/sda"]).0, 2);
    assert_eq!(run(&["disk", "--auto-select", "--mock", "--cleanup"]).0, 2);
}

#[test]
fn an_offline_install_loads_the_archive_and_tracks_the_registry_image() {
    let (code, out) = run(&[
        "disk",
        "--auto-select",
        "--mock",
        "--dry-run",
        "--json",
        "--source",
        "oci-archive:/mnt/mios-repo/mios-latest.tar",
    ]);
    assert_eq!(code, 0, "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!(v["preload"][0][0], "podman");
    assert_eq!(v["preload"][0][3], "/mnt/mios-repo/mios-latest.tar");
    let cmd = v["command"]
        .as_array()
        .unwrap_or_else(|| panic!("{out}"))
        .iter()
        .filter_map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        cmd.contains("localhost/mios:test bootc install to-disk"),
        "{cmd}"
    );
    assert!(
        cmd.ends_with("--target-imgref registry.example/mios:test /dev/nvme0n1"),
        "{cmd}"
    );
    assert_eq!(
        run(&["disk", "--auto-select", "--mock", "--source", "docker://x"]).0,
        2
    );
}

#[test]
fn filesystem_refuses_the_running_root_and_unmounted_directories() {
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    fixture(t.path(), true);
    let sys = t.path().to_string_lossy().to_string();
    let (code, out) = run(&["filesystem", "/", "--sysfs", &sys, "--dry-run"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("existing-root"), "{out}");
    let target = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let root = target.path().to_string_lossy().to_string();
    let (code, out) = run(&["filesystem", &root, "--sysfs", &sys, "--dry-run"]);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("not a mount point"), "{out}");
}

#[test]
fn filesystem_flags_are_checked_per_verb() {
    assert_eq!(run(&["filesystem", "--dry-run"]).0, 2, "root path required");
    assert_eq!(
        run(&["disk", "--auto-select", "--mock", "--skip-finalize"]).0,
        2
    );
    assert_eq!(run(&["filesystem", "/mnt/t", "--auto-select"]).0, 2);
    assert_eq!(run(&["filesystem", "/mnt/t", "--cleanup"]).0, 2);
}

#[test]
#[cfg(target_os = "linux")]
fn a_signed_download_is_checked_with_the_tool_the_environment_names() {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let path = |name: &str| dir.path().join(name).display().to_string();
    let (tool, manifest, file) = (path("tool"), path("m.json"), path("setup.exe"));
    let row = r#"{"artifacts":{"webview2":{"integrity":{"kind":"authenticode","signer":"Microsoft Corporation","size":3}}}}"#;
    fs::write(&manifest, row).unwrap_or_else(|e| panic!("{e}"));
    fs::write(&file, "abc").unwrap_or_else(|e| panic!("{e}"));
    // A child writes the tool: a fork in another test must not hold it open for writing while it runs.
    let script = r#"printf '#!/bin/sh\necho "Subject: /O=$SIGNER"; echo "Signature verification: ok"\n' >"$1" && chmod 755 "$1""#;
    let made = Command::new("sh")
        .args(["-c", script, "sh", &tool])
        .status();
    assert!(made.is_ok_and(|made| made.success()));
    let args = [
        "run",
        "resolve_latest.py",
        "verify",
        "--artifact",
        "webview2",
    ];
    for (signer, code, says) in [
        (
            "Microsoft Corporation",
            0,
            "OK webview2 setup.exe (authenticode)",
        ),
        ("Evil Corp", 2, "ABORT: setup.exe: signed, but not by"),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-install"))
            .args(args)
            .args(["--manifest", &manifest, "--file", &file])
            .envs([("OSSLSIGNCODE", &*tool), ("SIGNER", signer)])
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert_eq!(out.status.code(), Some(code), "{text}");
        assert!(text.contains(says), "{text}");
    }
}

#[test]
#[cfg(target_os = "linux")]
fn the_spec_is_written_private_and_the_logo_copy_follows_its_own_tree() {
    use std::os::unix::fs::PermissionsExt;
    const PASSWORD: &str = "Fixture-Only-Pw-7x!";
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let settings = repo.join("usr/share/mios/mios.toml");
    let t = tempfile::tempdir().unwrap_or_else(|e| panic!("{e}"));
    let render = |args: &[&Path]| {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-install"))
            .args(["run", "render_spec.py"])
            .args(args)
            .env("MIOS_ROOT", &repo)
            // Another settings file must not decide what a tree's own logo is.
            .env("MIOS_VENDOR_TOML", t.path().join("absent.toml"))
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        let said = [out.stdout, out.stderr].concat();
        let said = String::from_utf8_lossy(&said).into_owned();
        assert!(!said.contains(PASSWORD), "{said}");
        (out.status.code().unwrap_or(-1), said)
    };
    let read = |path: &Path| fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let write = |name: &str, data: &[u8]| {
        let path = t.path().join(name);
        fs::create_dir_all(path.parent().unwrap_or(t.path())).unwrap_or_else(|e| panic!("{e}"));
        fs::write(&path, data).unwrap_or_else(|e| panic!("{e}"));
        path
    };
    let layers = Path::new("--layers");
    let fixture = repo.join("tests/fixtures/mios-xbox/fixture-identity.toml");
    assert!(String::from_utf8_lossy(&read(&fixture)).contains(PASSWORD));

    let bad = write(
        "bad.toml",
        b"[windows.xbox.shell]\nexecution_policy = 'Bypass'\n",
    );
    let dest = t.path().join("refused.json");
    let (code, said) = render(&[layers, &settings, &fixture, &bad, Path::new("--out"), &dest]);
    assert_eq!(code, 2, "{said}");
    assert!(
        said.contains("windows.xbox.shell.execution_policy"),
        "{said}"
    );
    assert!(!dest.exists());

    let dest = t.path().join("xbox-spec.json");
    let (code, said) = render(&[layers, &settings, &fixture, Path::new("--out"), &dest]);
    assert_eq!(code, 0, "{said}");
    let mode = fs::metadata(&dest).map(|meta| meta.permissions().mode() & 0o777);
    assert_eq!(mode.unwrap_or_else(|e| panic!("{e}")), 0o600);
    let doc: serde_json::Value =
        serde_json::from_slice(&read(&dest)).unwrap_or_else(|e| panic!("{e}"));
    let given: toml::Value = String::from_utf8_lossy(&read(&settings))
        .parse()
        .unwrap_or_else(|e| panic!("{e}"));
    let given = serde_json::to_value(&given["windows"]["xbox"]);
    assert_eq!(doc["spec"], given.unwrap_or_else(|e| panic!("{e}")));

    let tree = t.path().join("tree");
    let source = doc["identity"]["oem_logo"]["source"].as_str();
    let source = source.unwrap_or_else(|| panic!("no logo source"));
    for name in ["usr/share/mios/mios.toml", source] {
        write(&format!("tree/{name}"), &read(&repo.join(name)));
    }
    let logo = "usr/share/mios/branding/mios-oem-logo.bmp";
    write("tree/usr/share/mios/branding/other", b"");
    let at_tree = |flag: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-install"))
            .args(["run", "render_spec.py", flag])
            .args((flag == "--check-fixture").then_some(&tree))
            .env("MIOS_ROOT", &tree)
            .env("MIOS_VENDOR_TOML", t.path().join("absent.toml"))
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.code().unwrap_or(-1), said)
    };
    let (code, said) = at_tree("--check-fixture");
    assert_eq!(code, 1, "{said}");
    assert!(said.contains(&format!("{logo}: missing")), "{said}");
    for flag in ["--write-oem-logo", "--check-fixture"] {
        let (code, said) = at_tree(flag);
        assert_eq!(code, 0, "{flag}: {said}");
    }
    let mut changed = read(&tree.join(logo));
    changed[200] ^= 1;
    write(&format!("tree/{logo}"), &changed);
    let (code, said) = at_tree("--check-fixture");
    assert_eq!(code, 1, "{said}");
    assert!(said.contains(&format!("{logo}: sha256")), "{said}");
    assert!(!said.contains(&format!("{logo}.json:")), "{said}");
}
