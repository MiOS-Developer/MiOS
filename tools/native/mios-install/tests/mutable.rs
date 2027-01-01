// AI-hint: Isolated native mutable-deployment fixtures, including durable rollback and negative RPM controls.
// AI-related: ../src/mutable.rs, ../src/mutable_rpm.rs
// AI-functions: fixture_tests
#![cfg(target_os = "linux")]
use mios_install::{mutable as m, mutable_rpm as rpm};
use serde_json::{json, Value};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
struct Fixture {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    artifact: PathBuf,
    root: PathBuf,
    source: PathBuf,
    bin: PathBuf,
    commit: String,
}
fn command(args: &[&str]) -> String {
    let out = Command::new(args[0]).args(&args[1..]).output().unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}
fn write(root: &Path, name: &str, data: &str) {
    let p = root.join(name);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().to_owned();
        let artifact = base.join("artifact");
        let root = base.join("host");
        let source = base.join("source");
        let bin = base.join("bin");
        for p in [&artifact.join("rootfs"), &root, &source, &bin] {
            fs::create_dir_all(p).unwrap();
        }
        let shim="#!/bin/sh\ncase \"$*\" in\n*FILENAMES*) cat \"$2/.fixture-owners\";;\n*) cat \"$2/.fixture-packages\";;\nesac\n";
        write(&bin, "rpm", shim);
        fs::set_permissions(bin.join("rpm"), fs::Permissions::from_mode(0o755)).unwrap();
        for p in [&root, &artifact.join("rootfs")] {
            write(
                p,
                ".fixture-packages",
                "bash\tx86_64\t0:5.3-1.fc45\nfedora-release-common\tnoarch\t0:45-1\n",
            );
            write(p, ".fixture-owners", "");
            write(p, "usr/lib/os-release", "ID=mios\nVERSION_ID=0.3.0\n");
        }
        for (p, v) in [
            ("README.md", "release\n"),
            ("usr/share/mios/payload", "new payload\n"),
            ("etc/mios/operator.toml", "vendor template\n"),
        ] {
            write(&source, p, v);
            write(&artifact.join("rootfs"), p, v);
        }
        command(&[
            "git",
            "init",
            "--initial-branch=main",
            source.to_str().unwrap(),
        ]);
        for (k, v) in [
            ("user.name", "Isolated Test"),
            ("user.email", "fixture@example.invalid"),
        ] {
            command(&["git", "-C", source.to_str().unwrap(), "config", k, v]);
        }
        command(&["git", "-C", source.to_str().unwrap(), "add", "."]);
        command(&[
            "git",
            "-C",
            source.to_str().unwrap(),
            "commit",
            "-m",
            "fixture",
        ]);
        let commit = command(&["git", "-C", source.to_str().unwrap(), "rev-parse", "HEAD"])
            .trim()
            .to_owned();
        command(&[
            "git",
            "-C",
            source.to_str().unwrap(),
            "bundle",
            "create",
            artifact.join("source.bundle").to_str().unwrap(),
            "HEAD",
        ]);
        for (p, v) in [
            ("etc/mios/operator.toml", "secret local value\n"),
            ("home/person/project", "private\n"),
            ("usr/local/sbin/ps5-control", "hardware\n"),
            ("boot/kernel", "custom kernel\n"),
            ("usr/lib/modules/ps5/module", "custom module\n"),
            ("etc/machine-id", "fixture-host\n"),
        ] {
            write(&root, p, v);
        }
        let f = Self {
            _tmp: temp,
            base,
            artifact,
            root,
            source,
            bin,
            commit,
        };
        f.call(
            &[
                "seal",
                "--artifact",
                f.artifact.to_str().unwrap(),
                "--commit",
                &f.commit,
                "--image-digest",
                &format!("sha256:{}", "a".repeat(64)),
            ],
            0,
        );
        f
    }
    fn call(&self, args: &[&str], status: i32) -> Value {
        let out = Command::new(env!("CARGO_BIN_EXE_mios-install"))
            .arg("mutable")
            .args(args)
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            )
            .output()
            .unwrap();
        assert_eq!(
            out.status.code(),
            Some(status),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        if status == 2 {
            return json!({"error":String::from_utf8_lossy(&out.stderr)});
        }
        serde_json::from_slice(&out.stdout).unwrap()
    }
    fn inv(&self) -> Value {
        self.call(
            &[
                "inventory",
                "--root",
                self.root.to_str().unwrap(),
                "--manifest",
                self.artifact.join("release.json").to_str().unwrap(),
            ],
            0,
        )
    }
    fn plan(&self, baseline: Option<&Value>) -> Value {
        let inv = self.inv();
        m::atomic_json(&self.base.join("inventory.json"), &inv).unwrap();
        let invpath = self.base.join("inventory.json");
        let planpath = self.base.join("plan.json");
        let baselinepath = self.base.join("baseline.json");
        let mut args = vec![
            "plan",
            "--artifact",
            self.artifact.to_str().unwrap(),
            "--inventory",
            invpath.to_str().unwrap(),
            "--output",
            planpath.to_str().unwrap(),
        ];
        if let Some(v) = baseline {
            m::atomic_json(&baselinepath, v).unwrap();
            args.extend(["--baseline", baselinepath.to_str().unwrap()]);
        }
        let p = m::plan(
            &m::doc(&self.artifact.join("release.json")).unwrap(),
            &inv,
            baseline.unwrap_or(&json!({})),
            &json!({}),
        )
        .unwrap();
        self.call(&args, if p["ready"] == true { 0 } else { 3 })
    }
    fn apply(&self, status: i32) -> Value {
        self.call(
            &[
                "apply",
                "--artifact",
                self.artifact.to_str().unwrap(),
                "--root",
                self.root.to_str().unwrap(),
                "--plan",
                self.base.join("plan.json").to_str().unwrap(),
                "--transaction",
                self.base.join("tx").to_str().unwrap(),
            ],
            status,
        )
    }
    fn rollback(&self, status: i32) -> Value {
        self.call(
            &[
                "rollback",
                "--root",
                self.root.to_str().unwrap(),
                "--transaction",
                self.base.join("tx").to_str().unwrap(),
            ],
            status,
        )
    }
    fn existing_git(&self) {
        command(&[
            "git",
            "clone",
            self.source.to_str().unwrap(),
            self.base.join("old").to_str().unwrap(),
        ]);
        fs::rename(self.base.join("old/.git"), self.root.join(".git")).unwrap();
    }
}
#[test]
fn full_apply_preserves_state_source_index_and_rollback() {
    let f = Fixture::new();
    assert_eq!(f.plan(None)["ready"], true);
    let receipt = f.apply(0);
    assert_eq!(receipt["activation_complete"], false);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/share/mios/payload")).unwrap(),
        "new payload\n"
    );
    assert_eq!(
        command(&["git", "-C", f.root.to_str().unwrap(), "rev-parse", "HEAD"]).trim(),
        f.commit
    );
    assert_eq!(
        command(&[
            "git",
            "-C",
            f.root.to_str().unwrap(),
            "show",
            ":etc/mios/operator.toml"
        ]),
        "vendor template\n"
    );
    for p in [
        "etc/mios/operator.toml",
        "home/person/project",
        "usr/local/sbin/ps5-control",
        "boot/kernel",
        "usr/lib/modules/ps5/module",
    ] {
        assert!(f.root.join(p).is_file());
    }
    assert_eq!(
        fs::read_to_string(f.root.join("etc/mios/operator.toml")).unwrap(),
        "secret local value\n"
    );
    f.rollback(0);
    assert!(!f.root.join("usr/share/mios/payload").exists());
    assert!(!f.root.join(".git").exists());
    f.rollback(0);
}
#[test]
fn live_conflict_exact_review_and_stale_plan() {
    let f = Fixture::new();
    write(&f.root, "usr/share/mios/payload", "operator fix\n");
    assert_eq!(f.plan(None)["ready"], false);
    let baseline = f.inv();
    assert_eq!(f.plan(Some(&baseline))["ready"], true);
    write(&f.root, "usr/share/mios/payload", "new edit\n");
    f.apply(2);
    assert!(!f.base.join("tx").exists());
}
#[test]
fn backups_restore_preexisting_files_and_reject_postdeploy_edit() {
    let f = Fixture::new();
    write(&f.root, "usr/share/mios/payload", "old\n");
    let baseline = f.inv();
    f.plan(Some(&baseline));
    f.apply(0);
    write(&f.root, "usr/share/mios/payload", "operator after\n");
    f.rollback(2);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/share/mios/payload")).unwrap(),
        "operator after\n"
    );
    write(&f.root, "usr/share/mios/payload", "new payload\n");
    f.rollback(0);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/share/mios/payload")).unwrap(),
        "old\n"
    );
}
#[test]
fn preserves_existing_git_refs_hooks_config() {
    let f = Fixture::new();
    f.existing_git();
    write(&f.root, ".git/hooks/test-private", "private hook\n");
    command(&[
        "git",
        "-C",
        f.root.to_str().unwrap(),
        "config",
        "remote.private.url",
        "ssh://private.invalid/repo",
    ]);
    command(&[
        "git",
        "-C",
        f.root.to_str().unwrap(),
        "branch",
        "operator-history",
    ]);
    assert_eq!(f.plan(None)["ready"], false);
    let before = f.inv();
    f.plan(Some(&before));
    f.apply(0);
    assert_eq!(
        command(&[
            "git",
            "-C",
            f.root.to_str().unwrap(),
            "config",
            "remote.private.url"
        ])
        .trim(),
        "ssh://private.invalid/repo"
    );
    assert_eq!(
        command(&[
            "git",
            "-C",
            f.root.to_str().unwrap(),
            "rev-parse",
            "operator-history"
        ])
        .trim(),
        f.commit
    );
    assert_eq!(
        fs::read_to_string(f.root.join(".git/hooks/test-private")).unwrap(),
        "private hook\n"
    );
    f.rollback(0);
    assert_eq!(f.inv()["git"], before["git"]);
}
#[test]
fn staged_index_and_nonmain_are_blocked_even_reviewed() {
    let f = Fixture::new();
    f.existing_git();
    command(&[
        "git",
        "-C",
        f.root.to_str().unwrap(),
        "add",
        "etc/mios/operator.toml",
    ]);
    let before = f.inv();
    assert_eq!(f.plan(Some(&before))["ready"], false);
    command(&["git", "-C", f.root.to_str().unwrap(), "read-tree", "HEAD"]);
    command(&[
        "git",
        "-C",
        f.root.to_str().unwrap(),
        "symbolic-ref",
        "HEAD",
        "refs/heads/operator",
    ]);
    let before = f.inv();
    assert_eq!(f.plan(Some(&before))["ready"], false);
}
#[test]
fn tamper_bundle_payload_and_missing_tracked_file_are_rejected() {
    let f = Fixture::new();
    write(&f.artifact.join("rootfs"), "README.md", "tampered\n");
    assert!(m::validate_artifact(&f.artifact).is_err());
    fs::remove_file(f.artifact.join("rootfs/README.md")).unwrap();
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        2,
    );
}
#[test]
fn symlink_ancestor_and_protected_path_are_refused() {
    let f = Fixture::new();
    fs::remove_dir_all(f.root.join("usr/share")).unwrap_or(());
    symlink(&f.source, f.root.join("usr/share")).unwrap();
    assert_eq!(f.plan(None)["ready"], false);
    for p in [
        "/etc/passwd",
        "usr/../etc/passwd",
        "usr//bin",
        "usr/./bin",
        "usr/bin/",
    ] {
        assert!(m::relative(p).is_err());
    }
    let mut v = m::doc(&f.artifact.join("release.json")).unwrap();
    v["files"]["etc/passwd"] = v["files"]["README.md"].clone();
    m::atomic_json(&f.artifact.join("release.json"), &v).unwrap();
    assert!(m::validate_artifact(&f.artifact).is_err());
}
#[test]
fn abi_packages_machine_identity_and_bootc_gate() {
    let f = Fixture::new();
    let manifest = m::doc(&f.artifact.join("release.json")).unwrap();
    let mut inv = f.inv();
    assert_eq!(inv["abi"]["release"], "45");
    inv["abi"]["release"] = json!("44");
    assert_eq!(
        m::plan(&manifest, &inv, &json!({}), &json!({})).unwrap()["ready"],
        false
    );
    inv = f.inv();
    inv["packages"]
        .as_array_mut()
        .unwrap()
        .retain(|p| p["name"] != "bash");
    assert!(!m::array(&m::package_plan(&manifest, &inv).unwrap())
        .unwrap()
        .is_empty());
    f.plan(None);
    write(&f.root, "etc/machine-id", "different-host\n");
    f.apply(2);
    write(&f.root, "run/ostree-booted", "");
    assert_eq!(f.plan(None)["ready"], false);
}
#[test]
fn no_deletions_of_obsolete_payload() {
    let f = Fixture::new();
    write(&f.root, "usr/share/mios/old-payload", "keep me\n");
    let plan = f.plan(None);
    assert_eq!(plan["deletions"], json!([]));
    f.apply(0);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/share/mios/old-payload")).unwrap(),
        "keep me\n"
    );
}
#[test]
fn unknown_cli_flag_never_mutates() {
    let f = Fixture::new();
    f.plan(None);
    f.call(
        &[
            "apply",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--root",
            f.root.to_str().unwrap(),
            "--plan",
            f.base.join("plan.json").to_str().unwrap(),
            "--transaction",
            f.base.join("tx").to_str().unwrap(),
            "--force",
            "true",
        ],
        2,
    );
    assert!(!f.base.join("tx").exists());
}
#[test]
fn locked_updater_blocks_apply() {
    let f = Fixture::new();
    f.plan(None);
    fs::create_dir_all(f.root.join("run/lock")).unwrap();
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(f.root.join("run/lock/mios-mutable-deploy.lock"))
        .unwrap();
    file.lock().unwrap();
    f.apply(2);
}
#[test]
fn rpm_overlay_classification() {
    let f = Fixture::new();
    let file = f.artifact.join("rootfs/usr/lib/os-release");
    let row = format!(
        "/usr/lib/os-release\tfedora-release\t{}\t\t33188\t8\t\n",
        m::sha(&file).unwrap()
    );
    write(&f.artifact.join("rootfs"), ".fixture-owners", &row);
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    assert_eq!(
        m::doc(&f.artifact.join("release.json")).unwrap()["files"]["usr/lib/os-release"]["owner"],
        "rpm:fedora-release"
    );
    write(
        &f.artifact.join("rootfs"),
        "usr/lib/os-release",
        "ID=another\nVERSION_ID=0.3\n",
    );
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    assert_eq!(
        m::doc(&f.artifact.join("release.json")).unwrap()["files"]["usr/lib/os-release"]["owner"],
        "mios-overlay:fedora-release"
    );
}
#[test]
fn xattr_and_symlink_preserved() {
    let f = Fixture::new();
    let payload = f.artifact.join("rootfs/usr/share/mios/payload");
    xattr::set(&payload, "user.fixture", b"binary\0value").unwrap();
    symlink("payload", f.artifact.join("rootfs/usr/share/mios/link")).unwrap();
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    f.plan(None);
    f.apply(0);
    assert_eq!(
        xattr::get(f.root.join("usr/share/mios/payload"), "user.fixture").unwrap(),
        Some(b"binary\0value".to_vec())
    );
    assert_eq!(
        fs::read_link(f.root.join("usr/share/mios/link")).unwrap(),
        PathBuf::from("payload")
    );
}
#[test]
fn shallow_exact_bundle_import() {
    let f = Fixture::new();
    write(&f.source, "README.md", "second\n");
    command(&["git", "-C", f.source.to_str().unwrap(), "add", "README.md"]);
    command(&[
        "git",
        "-C",
        f.source.to_str().unwrap(),
        "commit",
        "-m",
        "second",
    ]);
    let shallow = f.base.join("shallow");
    command(&[
        "git",
        "clone",
        "--depth=1",
        &format!("file://{}", f.source.display()),
        shallow.to_str().unwrap(),
    ]);
    let commit = command(&["git", "-C", shallow.to_str().unwrap(), "rev-parse", "HEAD"])
        .trim()
        .to_owned();
    command(&[
        "git",
        "-C",
        shallow.to_str().unwrap(),
        "bundle",
        "create",
        f.artifact.join("source.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    fs::copy(
        shallow.join(".git/shallow"),
        f.artifact.join("source.shallow"),
    )
    .unwrap();
    write(&f.artifact.join("rootfs"), "README.md", "second\n");
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    f.plan(None);
    f.apply(0);
    assert_eq!(
        command(&["git", "-C", f.root.to_str().unwrap(), "rev-parse", "HEAD"]).trim(),
        commit
    );
}
#[test]
fn git_rename_gap_recovers() {
    let f = Fixture::new();
    f.existing_git();
    let before = f.inv();
    f.plan(Some(&before));
    f.apply(0);
    let j = m::doc(&f.base.join("tx/journal.json")).unwrap();
    fs::rename(
        f.root.join(".git"),
        f.root
            .join(format!(".git.mios-stage-{}", j["id"].as_str().unwrap())),
    )
    .unwrap();
    f.rollback(0);
    assert_eq!(f.inv()["git"], before["git"]);
}
#[test]
fn protected_kernel_names_and_transaction_validation() {
    for n in [
        "kernel",
        "kernel-core",
        "linux-ps5",
        "linux-ps5-devel",
        "linux-firmware",
        "amd-gpu-firmware",
    ] {
        assert!(m::protected_package(n));
    }
    let old = json!({"name":"bash","arch":"x86_64","evr":"0:5.2-1.fc44"});
    let new = json!({"name":"bash","arch":"x86_64","evr":"0:5.3-1.fc45"});
    let kernel = json!({"name":"linux-ps5","arch":"x86_64","evr":"0:7.3.3-1"});
    let p = json!({"phase":"exact-image-package-store","required":[new],"installed":[old,kernel],"protected_packages":["linux-ps5"]});
    let t = json!({"version":"1.0","rpms":[{"nevra":"bash-5.2-1.fc44.x86_64","action":"Replaced"},{"nevra":"bash-5.3-1.fc45.x86_64","action":"Upgrade"}]});
    assert_eq!(
        rpm::check_transaction(&t, &p).unwrap()["protected_untouched"],
        true
    );
    for name in ["fapolicyd", "fapolicyd-selinux"] {
        let mut plan = p.clone();
        let mut transaction = t.clone();
        for i in 0..2 {
            plan[["installed", "required"][i]][0]["name"] = json!(name);
            transaction["rpms"][i]["nevra"] = json!(t["rpms"][i]["nevra"]
                .as_str()
                .unwrap()
                .replace("bash", name));
        }
        for action in [
            "Upgrade",
            "Downgrade",
            "Reinstall",
            "Install",
            "Remove",
            "Replaced",
        ] {
            transaction["rpms"][1]["action"] = json!(action);
            let inbound = json!({"version":"1.0", "rpms":[transaction["rpms"][1]]});
            assert!(rpm::check_transaction(&inbound, &plan)
                .unwrap_err()
                .to_string()
                .contains("offline"));
        }
        let image = json!({"scope":"full-image-owned-files-and-rpm","packages":plan["required"],"files":{}});
        let live = json!({"packages":plan["installed"]});
        let dir = Path::new("/unused");
        assert!(rpm::plan(&image, &live, dir, dir, dir)
            .unwrap_err()
            .to_string()
            .contains("offline"));
        let blocked = m::plan(&image, &live, &json!({}), &json!({})).unwrap();
        assert_eq!(blocked["ready"], false);
        assert!(blocked["blockers"].to_string().contains("offline"));
    }
    let mut bad = t.clone();
    bad["rpms"][0]["action"] = json!("Remove");
    assert!(rpm::check_transaction(&bad, &p).is_err());
    bad = t.clone();
    bad["rpms"][1]["nevra"] = json!("bash-9.0-1.fc45.x86_64");
    assert!(rpm::check_transaction(&bad, &p).is_err());
    bad = t.clone();
    bad["rpms"]
        .as_array_mut()
        .unwrap()
        .push(json!({"nevra":"linux-ps5-7.3.3-1.x86_64","action":"Replaced"}));
    assert!(rpm::check_transaction(&bad, &p).is_err());
    assert!(rpm::check_transaction(&json!({"version":"1.0"}), &p).is_err());
}

#[test]
fn automatic_rollback_after_copy_failure() {
    let f = Fixture::new();
    if std::os::unix::fs::MetadataExt::uid(&fs::metadata(&f.base).unwrap()) == 0 {
        // A folder's mode stops everyone but root, who would copy on.
        return eprintln!("skipped: run as root");
    }
    fs::create_dir_all(f.root.join("usr/share/mios")).unwrap();
    fs::set_permissions(
        f.root.join("usr/share/mios"),
        fs::Permissions::from_mode(0o555),
    )
    .unwrap();
    f.plan(None);
    f.apply(2);
    assert!(!f.root.join("README.md").exists());
    assert_eq!(
        m::doc(&f.base.join("tx/journal.json")).unwrap()["state"],
        "rolled-back"
    );
    fs::set_permissions(
        f.root.join("usr/share/mios"),
        fs::Permissions::from_mode(0o755),
    )
    .unwrap();
}
#[test]
fn sanitized_seed_derives_bundle_and_rejects_private_metadata() {
    let f = Fixture::new();
    let packed = f.base.join("packed");
    command(&[
        "git",
        "clone",
        "--bare",
        f.source.to_str().unwrap(),
        packed.to_str().unwrap(),
    ]);
    command(&[
        "git",
        &format!("--git-dir={}", packed.display()),
        "repack",
        "-a",
        "-d",
    ]);
    let seed = f.artifact.join("rootfs/usr/share/mios/source/git-seed");
    write(&seed, "HEAD", "ref: refs/heads/main\n");
    write(&seed, "refs/heads/main", &format!("{}\n", f.commit));
    write(&seed, "shallow", &format!("{}\n", f.commit));
    let mut hashes = serde_json::Map::new();
    for e in fs::read_dir(packed.join("objects/pack")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_some_and(|s| s == "pack" || s == "idx") {
            let name = p.file_name().unwrap().to_str().unwrap();
            let destination = seed.join("objects/pack").join(name);
            fs::create_dir_all(destination.parent().unwrap()).unwrap();
            fs::copy(&p, &destination).unwrap();
            hashes.insert(name.to_owned(), json!(m::sha(&destination).unwrap()));
        }
    }
    let tree = command(&[
        "git",
        "-C",
        f.source.to_str().unwrap(),
        "rev-parse",
        "HEAD^{tree}",
    ]);
    m::atomic_json(
        &seed.parent().unwrap().join("revision.json"),
        &json!({"schema":1,"commit":f.commit,"tree":tree.trim(),"pack_sha256":hashes}),
    )
    .unwrap();
    fs::remove_file(f.artifact.join("source.bundle")).unwrap();
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    f.plan(None);
    f.apply(0);
    fs::remove_file(f.artifact.join("source.bundle")).unwrap();
    write(&seed, "config", "[remote private]\nurl=secret\n");
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        2,
    );
}
fn rpm_fixture(f: &Fixture, major: bool) -> Value {
    let snapshot = f.base.join("snapshot");
    let repos = f.base.join("repos");
    let mut inventory = f.inv();
    if major {
        inventory["abi"]["release"] = json!("44");
        inventory["packages"][1]["evr"] = json!("0:44-1");
    }
    inventory["packages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"linux-ps5","arch":"x86_64","evr":"0:7.3.3-1"}));
    inventory["packages"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"gpg-pubkey","arch":"(none)","evr":"0:fixture-1"}));
    // rpm_inventory is canonically ordered by name, arch, EVR.
    inventory["packages"]
        .as_array_mut()
        .unwrap()
        .sort_by_key(|p| p["name"].to_string());
    let mut rows = String::new();
    for p in inventory["packages"].as_array().unwrap() {
        rows += &format!(
            "{}\t{}\t{}\n",
            p["name"].as_str().unwrap(),
            p["arch"].as_str().unwrap(),
            p["evr"].as_str().unwrap()
        );
    }
    write(&snapshot, "rootfs/.fixture-packages", &rows);
    write(
        &snapshot,
        "rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite",
        "isolated unit-test database stand-in",
    );
    write(
        &repos,
        "fixture.repo",
        "[fixture]\nbaseurl=https://repo.invalid/fedora/$releasever\ngpgcheck=1\n",
    );
    m::atomic_json(&snapshot.join("inventory.json"), &inventory).unwrap();
    m::atomic_json(&f.base.join("inventory.json"), &inventory).unwrap();
    f.call(
        &[
            "rpm-plan",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--inventory",
            f.base.join("inventory.json").to_str().unwrap(),
            "--workspace",
            f.base.join("rpm-work").to_str().unwrap(),
            "--repos",
            repos.to_str().unwrap(),
            "--snapshot",
            snapshot.to_str().unwrap(),
        ],
        0,
    )
}
#[test]
fn rpm_plan_exact_store_major_supported_path_and_hardware_exclusion() {
    let f = Fixture::new();
    let p = rpm_fixture(&f, false);
    let format = p["availability_command"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .find(|v| v.starts_with("--queryformat="))
        .unwrap();
    assert!(format.contains('\t'));
    assert!(!format.contains("\\t"));
    let args = p["solve_command"].to_string();
    assert!(args.contains("install"));
    assert!(args.contains("--store="));
    assert!(args.contains("--exclude=fapolicyd,fapolicyd-selinux,gpg-pubkey,linux-ps5"));
    assert!(!args.contains("--allowerasing"));
    assert!(!args.contains("--skip"));
    let g = Fixture::new();
    let q = rpm_fixture(&g, true);
    let args = q["solve_command"].to_string();
    assert!(args.contains("system-upgrade"));
    assert!(args.contains("download"));
    assert!(!args.contains("reboot"));
    assert_eq!(q["target_writes"], false);
}
#[test]
fn rpm_prepare_refuses_command_tamper_and_missing_repositories() {
    let f = Fixture::new();
    let mut p = rpm_fixture(&f, false);
    p["solve_command"][3] = json!("--installroot=/");
    m::atomic_json(&f.base.join("rpm-plan.json"), &p).unwrap();
    f.call(
        &[
            "rpm-prepare",
            "--plan",
            f.base.join("rpm-plan.json").to_str().unwrap(),
        ],
        2,
    );
    assert!(!f.base.join("rpm-work").exists());
    let p = rpm_fixture(&f, false);
    m::atomic_json(&f.base.join("rpm-plan.json"), &p).unwrap();
    write(
        &f.base.join("repos"),
        "fixture.repo",
        "changed after review",
    );
    f.call(
        &[
            "rpm-prepare",
            "--plan",
            f.base.join("rpm-plan.json").to_str().unwrap(),
        ],
        2,
    );
    assert!(!f.base.join("rpm-work").exists());
}
#[test]
fn incoming_packages_without_downloaded_path_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = temp.path().canonicalize().unwrap();
    write(
        &workspace,
        "transaction/packages/bash-5.3-1.fc45.x86_64.rpm",
        "fixture",
    );
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "other.rpm", "fixture");
    let transaction = workspace.join("transaction/transaction.json");
    let ok = json!({"version":"1.0","rpms":[
        {"nevra":"bash-5.2-1.fc44.x86_64","action":"Replaced"},
        {"nevra":"bash-5.3-1.fc45.x86_64","action":"Upgrade","package_path":"packages/bash-5.3-1.fc45.x86_64.rpm"}]});
    assert_eq!(
        rpm::stored_package_paths(&ok, &transaction, &workspace)
            .unwrap()
            .len(),
        1
    );
    let mut missing = ok.clone();
    missing["rpms"][1]
        .as_object_mut()
        .unwrap()
        .remove("package_path");
    assert!(rpm::stored_package_paths(&missing, &transaction, &workspace).is_err());
    let mut escape = ok;
    escape["rpms"][1]["package_path"] = json!(outside.path().join("other.rpm"));
    assert!(rpm::stored_package_paths(&escape, &transaction, &workspace).is_err());
}
#[test]
fn deployment_fetch_never_runs_repository_maintenance() {
    let f = Fixture::new();
    f.existing_git();
    let root = f.root.to_str().unwrap();
    for (k, v) in [
        ("gc.autoPackLimit", "1"),
        ("gc.autoDetach", "false"),
        ("maintenance.autoDetach", "false"),
    ] {
        command(&["git", "-C", root, "config", k, v]);
    }
    // `git repack` skips unreachable objects, so write one pack per object.
    for i in 0..3 {
        use std::io::Write as _;
        let object = f.base.join(format!("loose-{i}"));
        fs::write(&object, format!("loose object {i}\n")).unwrap();
        let oid = command(&[
            "git",
            "-C",
            root,
            "hash-object",
            "-w",
            object.to_str().unwrap(),
        ]);
        let mut pack = Command::new("git")
            .args(["-C", root, "pack-objects", "-q", ".git/objects/pack/pack"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        pack.stdin
            .take()
            .unwrap()
            .write_all(oid.as_bytes())
            .unwrap();
        assert!(pack.wait().unwrap().success());
    }
    let packs = |root: &str| -> u64 {
        command(&["git", "-C", root, "count-objects", "-v"])
            .lines()
            .find_map(|l| l.strip_prefix("packs: "))
            .unwrap()
            .parse()
            .unwrap()
    };
    let before_packs = packs(root);
    assert!(before_packs >= 3);
    let before = f.inv();
    f.plan(Some(&before));
    f.apply(0);
    // Automatic maintenance would have consolidated the packs (gc.autoPackLimit=1).
    assert!(packs(root) >= before_packs);
}
#[test]
fn shallow_release_on_connected_history_keeps_host_unshallow() {
    let f = Fixture::new();
    f.existing_git();
    write(&f.source, "README.md", "second\n");
    command(&["git", "-C", f.source.to_str().unwrap(), "add", "README.md"]);
    command(&[
        "git",
        "-C",
        f.source.to_str().unwrap(),
        "commit",
        "-m",
        "second",
    ]);
    let shallow = f.base.join("shallow");
    command(&[
        "git",
        "clone",
        "--depth=1",
        &format!("file://{}", f.source.display()),
        shallow.to_str().unwrap(),
    ]);
    let commit = command(&["git", "-C", shallow.to_str().unwrap(), "rev-parse", "HEAD"])
        .trim()
        .to_owned();
    command(&[
        "git",
        "-C",
        shallow.to_str().unwrap(),
        "bundle",
        "create",
        f.artifact.join("source.bundle").to_str().unwrap(),
        "HEAD",
    ]);
    fs::copy(
        shallow.join(".git/shallow"),
        f.artifact.join("source.shallow"),
    )
    .unwrap();
    write(&f.artifact.join("rootfs"), "README.md", "second\n");
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    let before = f.inv();
    f.plan(Some(&before));
    f.apply(0);
    let root = f.root.to_str().unwrap();
    assert_eq!(
        command(&["git", "-C", root, "rev-parse", "HEAD"]).trim(),
        commit
    );
    assert_eq!(
        command(&["git", "-C", root, "rev-parse", "--is-shallow-repository"]).trim(),
        "false"
    );
    assert_eq!(
        command(&["git", "-C", root, "rev-parse", "HEAD^"]).trim(),
        f.commit
    );
    f.rollback(0);
    assert_eq!(f.inv()["git"], before["git"]);
}
#[test]
fn tilde_caret_versions_and_checkpointed_wal_are_accepted() {
    for evr in ["0:0.9~rc2-9.fc45", "0:9.18.51^git20261102.973d8646-1.fc45"] {
        assert!(rpm::nevra(&json!({"name":"avahi","evr":evr,"arch":"x86_64"})).is_ok());
    }
    for bad in ["*", "a b", "a;b", "a/b", "-x", "$(x)", "a?"] {
        assert!(rpm::nevra(&json!({"name":bad,"evr":"0:1-1","arch":"x86_64"})).is_err());
    }
    let f = Fixture::new();
    write(
        &f.base.join("snapshot"),
        "rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite-wal",
        "",
    );
    assert_eq!(rpm_fixture(&f, false)["ready"], true);
    write(
        &f.base.join("snapshot"),
        "rootfs/usr/lib/sysimage/rpm/rpmdb.sqlite-wal",
        "uncheckpointed frames",
    );
    f.call(
        &[
            "rpm-plan",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--inventory",
            f.base.join("inventory.json").to_str().unwrap(),
            "--workspace",
            f.base.join("rpm-work").to_str().unwrap(),
            "--repos",
            f.base.join("repos").to_str().unwrap(),
            "--snapshot",
            f.base.join("snapshot").to_str().unwrap(),
        ],
        2,
    );
}
#[test]
fn hardware_owner_packages_and_payload_stay_host_owned() {
    let f = Fixture::new();
    let rootfs = f.artifact.join("rootfs");
    write(&rootfs, "usr/share/grub/unicode.pf2", "image font\n");
    let font = m::sha(&rootfs.join("usr/share/grub/unicode.pf2")).unwrap();
    write(
        &rootfs,
        ".fixture-owners",
        &format!("/usr/share/grub/unicode.pf2\tgrub2-common\t{font}\t\t33188\t8\t\n"),
    );
    let packages = "bash\tx86_64\t0:5.3-1.fc45\nfedora-release-common\tnoarch\t0:45-1\n";
    write(
        &rootfs,
        ".fixture-packages",
        &format!("{packages}grub2-common\tnoarch\t1:2.12-90.fc45\n"),
    );
    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    let manifest = m::doc(&f.artifact.join("release.json")).unwrap();
    assert_eq!(
        manifest["files"]["usr/share/grub/unicode.pf2"]["owner"],
        "rpm:grub2-common"
    );
    write(&f.root, "usr/share/grub/unicode.pf2", "host font\n");
    write(
        &f.root,
        ".fixture-owners",
        concat!(
            "/boot\tfilesystem\t\t\t16877\t0\t\n",
            "/usr/local/sbin\tfilesystem\t\tbin\t41471\t0\t\n",
            "/boot/grub2/grubenv\tgrub2-common\t\t\t33188\t8\t\n",
            "/lib/modules/7.3.3/extra/ps5.ko\tkmod-ps5\t\t\t33188\t8\t\n",
        ),
    );
    write(
        &f.root,
        ".fixture-packages",
        &format!("{packages}grub2-common\tnoarch\t1:2.12-83.fc45\n"),
    );
    assert_eq!(
        f.inv()["hardware_package_owners"],
        json!(["grub2-common", "kmod-ps5"])
    );
    let plan = f.plan(None);
    assert_eq!(plan["ready"], true);
    assert_eq!(
        plan["hardware_preserved"],
        json!(["usr/share/grub/unicode.pf2"])
    );
    f.apply(0);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/share/grub/unicode.pf2")).unwrap(),
        "host font\n"
    );
}
#[test]
fn artifact_inside_managed_root_is_refused() {
    let f = Fixture::new();
    f.plan(None);
    fs::create_dir_all(f.root.join("usr/share")).unwrap();
    let inside = f.root.join("usr/share/mios-artifact");
    command(&[
        "cp",
        "-a",
        f.artifact.to_str().unwrap(),
        inside.to_str().unwrap(),
    ]);
    f.call(
        &[
            "apply",
            "--artifact",
            inside.to_str().unwrap(),
            "--root",
            f.root.to_str().unwrap(),
            "--plan",
            f.base.join("plan.json").to_str().unwrap(),
            "--transaction",
            f.base.join("tx").to_str().unwrap(),
        ],
        2,
    );
    assert!(!f.base.join("tx").exists());
}

#[test]
fn seal_skips_container_storage_and_special_files() {
    let f = Fixture::new();
    let whiteout_dir = f
        .artifact
        .join("rootfs/usr/lib/containers/storage/overlay/layer1/diff");
    fs::create_dir_all(&whiteout_dir).unwrap();
    command(&["mkfifo", whiteout_dir.join(".wh.special").to_str().unwrap()]);
    write(
        &f.artifact.join("rootfs"),
        "usr/lib/containers/storage/overlay-images/images.json",
        "[]
",
    );
    write(
        &f.artifact.join("rootfs"),
        "usr/lib/bootc/storage/overlay/blob",
        "blob\n",
    );
    write(&f.root, "usr/lib/containers/storage/host-image", "keep\n");

    f.call(
        &[
            "seal",
            "--artifact",
            f.artifact.to_str().unwrap(),
            "--commit",
            &f.commit,
            "--image-digest",
            &format!("sha256:{}", "a".repeat(64)),
        ],
        0,
    );
    let manifest = m::doc(&f.artifact.join("release.json")).unwrap();
    let files = manifest["files"].as_object().unwrap();
    assert!(!files
        .keys()
        .any(|k| k.starts_with("usr/lib/containers/storage")
            || k.starts_with("usr/lib/bootc/storage")));
    let preserved = manifest["preserved_image_paths"].as_array().unwrap();
    assert!(preserved.iter().any(|v| v == "usr/lib/containers/storage"));
    assert!(preserved.iter().any(|v| v == "usr/lib/bootc/storage"));

    f.plan(None);
    f.apply(0);
    assert_eq!(
        fs::read_to_string(f.root.join("usr/lib/containers/storage/host-image")).unwrap(),
        "keep\n"
    );
}
