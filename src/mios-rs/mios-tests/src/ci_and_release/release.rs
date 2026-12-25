// AI-hint: Tests what guards a release: the admission before a build, the rollout receipt for a machine, and the machine OS mirror.
// AI-related: src/mios-rs/mios-gate/src/port/release_checks.rs, src/mios-rs/mios-gate/src/port/rollout_preflight.rs, tools/mirror-machine-os.sh, .github/workflows/machine-os-mirror.yml
use crate::support::*;
use serde_json::{json, Value};
use std::{
    fs,
    net::TcpListener,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

fn lines(path: &Path) -> Vec<String> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines().map(str::to_owned).collect()
}

/// `base` with these fields replaced.
fn with(base: &Value, changes: Value) -> Value {
    let mut new = base.clone();
    for (key, value) in changes.as_object().unwrap() {
        new[key] = value.clone();
    }
    new
}

/// A real clone of a small repo. Stand-ins answer for the upstream, Podman, the mounts and the free space.
struct Admission {
    tmp: tempfile::TempDir,
    root: PathBuf,
    revision: String,
}
const HOSTS: [&str; 2] = ["b550", "ps5"];
const DISKS: [(&str, &str); 5] = [
    ("checkout", "clone"),
    ("Podman graph root", "vault/graph"),
    ("Podman temporary files", "tmp"),
    ("Podman imagestore", "vault/images"),
    ("backing host volume", "host"),
];

impl Admission {
    fn new() -> Result<Admission, Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path().canonicalize()?;
        for (_, dir) in DISKS {
            fs::create_dir_all(base.join(dir))?;
        }
        let bin = base.join("bin");
        for (name, script) in [
            (
                "git",
                "echo \"$*\" >> \"$BASE/git.log\"\n[ \"$1\" != ls-remote ] || exec cat \"$BASE/upstream\"\nPATH=\"${PATH#*:}\" exec git \"$@\"",
            ),
            ("podman", "cat \"$BASE/store\""),
            ("findmnt", "exec cat \"$BASE/mount$2\""),
            (
                "stat",
                // Under WSL the release check also asks for the devices of the host volume and of /: two different ones.
                "[ \"$1\" = -f ] || exec printf '1\\n2\\n'\n[ \"$5\" = \"$TIGHT\" ] && echo 19 1073741824 || echo 20 1073741824",
            ),
        ] {
            stand_in(&bin, name, &format!("#!/bin/sh\n{script}\n"));
        }
        let root = base.join("clone");
        write(
            &root.join("usr/share/mios/mios.toml"),
            "[preflight.build]\nmin_disk_free_gb=20\n",
        );
        let setup = "git init -q -b main && git remote add origin https://github.com/MiOS-Developer/MiOS.git && git add . \
            && git -c user.name=x -c user.email=x@example.invalid commit -qm x && git rev-parse HEAD";
        let revision = run("sh")
            .args(["-c", setup])
            .dir(&root)
            .ok()?
            .trim()
            .to_owned();
        write(
            &base.join("upstream"),
            &format!("{revision}\trefs/heads/main\n"),
        );
        let store = json!({"graphRoot": base.join("vault/graph"), "imageCopyTmpDir": base.join("tmp"),
            "imageStore": {"number": 5}, "graphOptions": {"imagestore": base.join("vault/images")}});
        write(&base.join("store"), &store.to_string());
        Ok(Admission {
            tmp,
            root,
            revision,
        })
    }
    fn at(&self, name: &str) -> PathBuf {
        self.root.parent().unwrap().join(name)
    }
    fn prep(&self) -> Run {
        let row = json!({"status": "verified", "running_revision": self.revision,
            "checked_at": "2020-01-01T17:45:00Z", "evidence_ref": "fixture"});
        let evidence = json!({"source_commit": self.revision, "required_work_committed": true, "reviewed_by": "fixture reviewer",
            "reviewed_at": "2020-01-01T17:55:00Z", "expires_at": "2999-01-01T18:30:00Z", "live": {HOSTS[0]: row, HOSTS[1]: row}});
        let path = self.tmp.path().join("evidence.json");
        write(&path, &evidence.to_string());
        run("bash")
            .args([repo().join("tools/lib/native.sh")])
            .args(["mios-gate", "check-release-readiness.py"])
            .args([path])
            .args(HOSTS)
            .dir(&self.root)
            .path_first(&self.at("bin"))
            .env("BASE", self.at(""))
            .env("MIOS_RELEASE_BACKING_STORE", self.at("host"))
    }
}

const REVISION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
fn revision(digit: &str) -> String {
    digit.repeat(40)
}
fn digest(digit: &str) -> String {
    format!("sha256:{}", digit.repeat(64))
}
fn slot(digit: &str) -> Value {
    json!({"image": {"imageDigest": digest(digit)}})
}

/// A machine that may take the release, and the release's own manifest.
fn facts() -> Value {
    json!({"hostname": "mios-ps5", "architecture": "x86_64", "kernel": "Linux ps5", "ps5": true,
        "install_type": "bootc-ps5", "now": "2026-12-23T18:00:00Z", "running_revision": REVISION,
        "live_image_digest": digest("b"), "rollback": {"available": true}, "active_game": false,
        "voters": {"ready": 2, "count": 2, "names": ["mios-b550", "mios-ps5"]},
        "health": {"ready": true, "checked_at": "2026-12-23T17:58:00Z"},
        "component_hashes": {"cosign": "c".repeat(64)}})
}
fn manifest() -> Value {
    json!({"kind": "mios.build-manifest.v1", "source_revision": REVISION, "architecture": "x86_64",
        "image_ref": format!("localhost/mios-ps5@{}", digest("b")), "image_digest": digest("b"),
        "signed": true, "signature": {"present": true, "key": "mios-cosign.pub"},
        "compatible_install_types": ["bootc-ps5"],
        "components": {"kernel": {"sha256": "d".repeat(64), "source_revision": REVISION},
            "cosign": {"sha256": "c".repeat(64), "source_revision": REVISION}},
        "component_hashes": {"cosign": "c".repeat(64)}})
}

fn rollout(expected: &str) -> Run {
    native("mios-gate").args(["rollout-preflight", "--expect-revision", expected])
}
fn receipt(
    facts: &Value,
    manifest: &Value,
    expected: &str,
) -> Result<Value, Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let (host, artifact) = (tmp.path().join("facts"), tmp.path().join("manifest"));
    write(&host, &facts.to_string());
    write(&artifact, &manifest.to_string());
    let done = rollout(expected)
        .args([
            "--facts".as_ref(),
            host.as_os_str(),
            "--manifest".as_ref(),
            artifact.as_os_str(),
        ])
        .done()?;
    let receipt: Value = serde_json::from_str(&done.out).map_err(|e| format!("{e}: {done:?}"))?;
    assert_eq!(receipt["apply"], false);
    assert_eq!(receipt["dry_run"], true);
    assert_eq!(receipt["eligible"], done.code == 0, "{receipt}");
    Ok(receipt)
}
fn eligible(
    changed_facts: Value,
    changed_manifest: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let receipt = receipt(
        &with(&facts(), changed_facts),
        &with(&manifest(), changed_manifest),
        REVISION,
    )?;
    assert_eq!(receipt["refusals"], json!([]));
    assert_eq!(receipt["eligible"], true);
    Ok(receipt)
}
fn refusal(receipt: &Value, why: &str) -> Check {
    let reasons = receipt["refusals"].as_array().unwrap();
    assert_eq!(receipt["eligible"], false);
    match reasons.iter().any(|r| r.as_str().unwrap().contains(why)) {
        true => Ok(()),
        false => Err(format!("refused, but not for {why}: {reasons:?}").into()),
    }
}

/// What the read-only probes make of this machine: `bootc` prints `bootc`, the checkout is at `head` after `before`,
/// and `server` is the address in the cluster settings. Returns the receipt and every command run through sudo.
fn collect(
    bootc: &str,
    [head, before]: [&str; 2],
    server: &str,
    kubectl: &str,
) -> Result<(Value, Vec<String>), Box<dyn std::error::Error>> {
    let node = |name: &str, label: &str, ready: &str| {
        json!({"metadata": {"name": name, "labels": {label: "true"}},
            "status": {"conditions": [{"type": "Ready", "status": ready}]}})
    };
    let voter = "node-role.kubernetes.io/etcd";
    let nodes = json!({"items": [node("mios-b550", voter, "True"), node("mios-ps5", voter, "True"),
        node("mios-x570", "mios.dev/voter", "True"), node("mios-spare", voter, "False")]});
    let agent = TcpListener::bind("127.0.0.1:0")?;
    let agent = (format!("http://{}", agent.local_addr()?), agent);
    let tmp = tempfile::tempdir()?;
    let log = tmp.path().join("sudo.log");
    for (name, script) in [
        ("bootc", "printf %s \"$BOOTC\""),
        ("git", "case \"$*\" in *HEAD~1) echo \"$BEFORE\";; *) echo \"$HEAD\";; esac"),
        ("ps", ""),
        (
            "sudo",
            "echo \"$*\" >> \"$LOG\"\ncase \"$*\" in\n*server:*k3s.yaml) echo \"    server: $SERVER\";;\n\
             *server:*config.yaml) echo \"server: \\\"$AGENT\\\"\";;\n\"-n kubectl \"*) [ \"$KUBECTL\" = works ] || exit 1;;\nesac\n\
             case \"$*\" in *\"get nodes\"*) echo \"$NODES\";; *readyz) echo ok;; esac",
        ),
    ] {
        stand_in(tmp.path(), name, &format!("#!/bin/sh\n{script}\n"));
    }
    let server = if server == "live" { &agent.0 } else { server };
    let done = rollout(REVISION)
        .args(["--collect"])
        .path_first(tmp.path())
        .env("BOOTC", bootc)
        .env("HEAD", head)
        .env("BEFORE", before)
        .env("SERVER", server)
        .env("AGENT", &agent.0)
        .env("KUBECTL", kubectl)
        .env("NODES", nodes.to_string())
        .env("LOG", &log)
        .done()?;
    let receipt = serde_json::from_str(&done.out).map_err(|e| format!("{e}: {done:?}"))?;
    let said = lines(&log)
        .iter()
        .map(|l| l.replace(&agent.0, "AGENT"))
        .collect();
    Ok((receipt, said))
}

const MIRROR: &str = "ghcr.io/mios-developer/machine-os";
/// The mirror publisher in a checkout of its own, with a registry and a Podman that are files.
struct Publish {
    owner: &'static str,
    ci_image: String,
    to: Option<&'static str>,
    source: Value,
    target: Value,
    /// Exit codes of the stand-ins: SOURCE, TARGET, EXISTS, PUSH.
    exits: Vec<(&'static str, &'static str)>,
}
struct Published {
    done: Done,
    commands: Vec<String>,
    output: Option<String>,
}

fn image(digit: &str, architecture: &str) -> Value {
    json!({"digest": digest(digit), "platform": {"os": "linux", "architecture": architecture}})
}
fn disk() -> Value {
    json!({"digest": digest("c"), "annotations": {"disktype": "qcow2"}})
}
fn publish() -> Publish {
    let (amd, arm) = (image("a", "amd64"), image("b", "arm64"));
    Publish {
        owner: "MiOS-Developer",
        ci_image: format!("{MIRROR}:6.1"),
        to: None,
        source: json!([amd, arm, disk()]),
        // The registry may list them in another order.
        target: json!([arm, amd]),
        exits: Vec::new(),
    }
}
impl Publish {
    fn run(self) -> Result<Published, Box<dyn std::error::Error>> {
        let tmp = tree(&[
            "usr/libexec/mios/mios-toml-get",
            "usr/libexec/mios/mios_cli.py",
        ]);
        let at = |name: &str| tmp.path().join(name);
        // A folder with a space must work.
        let root = at("chosen checkout");
        fs::create_dir(&root)?;
        fs::rename(at("usr"), root.join("usr"))?;
        fs::create_dir(root.join("usr/lib"))?;
        symlink(repo().join("usr/lib/mios"), root.join("usr/lib/mios"))?;
        write(
            &root.join("usr/share/mios/mios.toml"),
            &format!(
                "[image]\nmachine_os_repo = \"quay.io/podman/machine-os\"\nmachine_os_tag = \"6.1\"\nmachine_os_mirror = \"{MIRROR}\"\n[ci.fedora]\nimage = \"{}\"\n",
                self.ci_image
            ),
        );
        for (name, manifests) in [("source", self.source), ("target", self.target)] {
            let index = json!({"schemaVersion": 2, "manifests": manifests});
            write(&at(name), &index.to_string());
        }
        let log = "#!/bin/sh\necho \"${0##*/} $*\" >> \"$BASE/log\"\n";
        let skopeo = "[ \"$1 $2\" = 'inspect --raw' ] || exit 99\n\
            if [ \"$3\" = docker://quay.io/podman/machine-os:6.1 ]; then cat \"$BASE/source\"; exit \"${SOURCE:-0}\"; fi\n\
            cat \"$BASE/target\"; exit \"${TARGET:-0}\"\n";
        let podman = "case \"$2\" in exists) exit \"${EXISTS:-1}\";; push) exit \"${PUSH:-0}\";; esac\necho ok\n";
        stand_in(&at("bin"), "skopeo", &format!("{log}{skopeo}"));
        stand_in(&at("bin"), "podman", &format!("{log}{podman}"));
        let mut command = run("bash")
            .args([repo().join("tools/mirror-machine-os.sh"), root])
            .args(self.to)
            .path_first(&at("bin"))
            .env("BASE", tmp.path())
            .env("GITHUB_ACTIONS", "true")
            .env("GITHUB_REPOSITORY_OWNER", self.owner)
            .env("GITHUB_OUTPUT", at("output"))
            .env("PYTHONDONTWRITEBYTECODE", "1")
            // The named checkout must win over these.
            .env("MIOS_TOML_ROOT", "/mios-unrelated-source")
            .env("MIOS_VENDOR_TOML", "/mios-unrelated-source/mios.toml");
        for (name, code) in self.exits {
            command = command.env(name, code);
        }
        Ok(Published {
            done: command.done()?,
            commands: lines(&at("log")),
            output: fs::read_to_string(at("output")).ok(),
        })
    }
}
impl Published {
    fn count(&self, action: &str) -> usize {
        let action = format!("podman manifest {action} ");
        self.commands
            .iter()
            .filter(|c| c.starts_with(&action))
            .count()
    }
    /// It failed with this code (0: any) and reason, and no later job may use the image.
    fn failed(&self, code: i32, why: &str) -> Check {
        assert!(
            self.done.code != 0 && (code == 0 || self.done.code == code),
            "{:?}",
            self.done
        );
        assert_eq!(self.output, None);
        has(&self.done.err, &[why])
    }
}

const RELEASE: &[Case] = &[
    ("a clean clone of the current main is admitted and every disk is measured", || {
        let clone = Admission::new()?;
        let said = clone.prep().ok()?;
        let mut wanted: Vec<_> = DISKS
            .iter()
            .map(|(label, _)| format!("[release-prep] {label}: 20.0 GiB free (floor 20 GiB)"))
            .collect();
        wanted.push(format!(
            "[release-prep] {}: inputs checked against operator-reviewed evidence; no build started",
            clone.revision
        ));
        assert_eq!(said.lines().collect::<Vec<_>>(), wanted);
        Ok(())
    }),
    ("a clone that differs from upstream main or hides a change is refused", || {
        for (change, why) in [
            ("git remote set-url origin https://example.invalid/mios.git", "not the canonical MiOS repository"),
            ("printf '%040d\\trefs/heads/main\\n' 0 > ../upstream", "does not match the current upstream main"),
            ("git config status.showUntrackedFiles no; touch pending-feature", "worktree is dirty"),
            ("echo >> usr/share/mios/mios.toml", "worktree is dirty"),
            ("git update-index --skip-worktree usr/share/mios/mios.toml", "skip-worktree or assume-unchanged"),
            ("git update-index --assume-unchanged usr/share/mios/mios.toml", "skip-worktree or assume-unchanged"),
            ("mkdir .staged-portal", ".staged-portal blocks the build"),
            ("mv .git ../elsewhere; echo 'gitdir: ../elsewhere' > .git", "full MiOS clone, not a linked worktree"),
        ] {
            let clone = Admission::new()?;
            run("sh").args(["-c", change]).dir(&clone.root).ok()?;
            clone.prep().refused(why).map_err(|e| format!("{change}: {e}"))?;
            let asked = !lines(&clone.at("git.log")).is_empty();
            assert_eq!(asked, !change.starts_with("mv"), "{change}: git was asked");
        }
        Ok(())
    }),
    ("each disk below the floor is refused by its own name", || {
        let clone = Admission::new()?;
        for (label, dir) in DISKS {
            let why = format!("{label}: 19.0 GiB free, below the 20 GiB working floor");
            clone.prep().env("TIGHT", clone.at(dir)).refused(&why)?;
        }
        Ok(())
    }),
    ("a remote build disk is verified before its space counts", || {
        let clone = Admission::new()?;
        let id = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
        let answer = |target: &str| {
            let row = json!({"target": clone.at(target), "fstype": "ext4", "uuid": id, "options": "rw,relatime"});
            json!({"filesystems": [row]}).to_string()
        };
        let mount = |run: Run| run.env("MIOS_RELEASE_REMOTE_BUILD_MOUNT", clone.at("vault"));
        let uuid = |run: Run| run.env("MIOS_RELEASE_REMOTE_BUILD_FS_UUID", id);
        for only in [mount(clone.prep()), uuid(clone.prep())] {
            only.refused("requires both mount path and filesystem UUID")?;
        }
        mount(uuid(clone.prep())).refused("mount is not verifiable")?;
        write(&clone.at("mount--mountpoint"), &answer("vault"));
        write(&clone.at("mount--target"), &answer("vault"));
        mount(uuid(clone.prep())).ok()?;
        let vault = clone.at("vault");
        let options = ["--remote-build-mount", vault.to_str().unwrap(), "--remote-build-fs-uuid", id];
        clone.prep().args(options).ok()?;
        // Another disk mounted over a store inside the mount.
        write(&clone.at("mount--target"), &answer("vault/graph"));
        mount(uuid(clone.prep())).refused("wrong mount, filesystem UUID or access")?;
        clone.prep().args(options).refused("wrong mount, filesystem UUID or access")?;
        Ok(())
    }),
    ("each install type maps to its own image", || {
        let image = |path: &[&str]| json!(setting(path).as_str().unwrap());
        for (facts, install_type, wanted) in [
            (json!({"hostname": "mios-ps5", "ps5": true}), "bootc-ps5", image(&["ps5", "image"])),
            (json!({"hostname": "mios-4ae60", "mutable": true, "overlay_git": true, "kernel": "fc45"}), "mutable-overlay", json!("")),
            (json!({"hostname": "mios-08249", "kernel": "microsoft-standard-WSL2"}), "wsl-devcontainer", image(&["image", "dev_local_tag"])),
            (json!({"hostname": "another"}), "optional-node", image(&["image", "core_ref"])),
        ] {
            let receipt = receipt(&facts, &manifest(), REVISION)?;
            let map = &receipt["manifest_map"];
            assert_eq!(receipt["install_type"], install_type);
            assert_eq!(map["image_ref"], wanted, "{install_type}");
            assert_eq!(map["source"] == "overlay", install_type == "mutable-overlay");
        }
        Ok(())
    }),
    ("a machine that may take the release gets a receipt and nothing is applied", || {
        let receipt = eligible(json!({"architecture": "amd64"}), json!({}))?;
        assert_eq!(receipt["activation"], "deferred-to-coordination");
        assert_eq!(receipt["voters"]["ready"], 2);

        let booted = json!({"bootc": {"booted": slot("b"), "staged": null}});
        let receipt = eligible(booted, json!({}))?;
        assert_eq!(receipt["image_receipt_phase"], "postboot-live");
        assert_eq!(receipt["staged_image_digest"], "");

        // A staged image is compared with the release; the old one still running is not.
        let staged = json!({"bootc": {"booted": slot("d"), "staged": slot("b")},
            "live_image_digest": digest("d"), "component_hashes": {"cosign": "f".repeat(64)}});
        let receipt = eligible(staged, json!({}))?;
        assert_eq!(receipt["image_receipt_phase"], "staged-candidate");
        assert_eq!(receipt["live_image_digest"], json!(digest("d")));
        assert_eq!(receipt["staged_image_digest"], json!(digest("b")));
        assert_eq!(receipt["signature_declared"], true);
        assert_eq!(receipt["release_authority_verified"], false);
        assert_eq!(receipt["activation_authorized"], false);

        let overlay = json!({"install_type": "mutable-overlay", "live_image_digest": "",
            "rollback": {"available": true, "previous_revision": revision("c"), "previous_revision_confirmed": true}});
        let artifact = json!({"image_ref": "", "image_digest": "", "compatible_install_types": ["mutable-overlay"]});
        eligible(overlay, artifact)?;

        let done = rollout(REVISION).args(["--apply"]).done()?;
        assert_eq!(done.code, 2);
        has(&done.out, &["rollout preflight is dry-run only"])
    }),
    ("a rollout is refused for each unsafe fact about the machine", || {
        let health = |ready: bool, at: &str| json!({"health": {"ready": ready, "checked_at": format!("2026-12-23T{at}:00Z")}});
        let staged = |more: Value| {
            let staged = json!({"bootc": {"booted": slot("d"), "staged": slot("b")}, "live_image_digest": digest("d")});
            with(&staged, more)
        };
        let bootc = |bootc: Value| json!({"bootc": bootc});
        for (why, changes) in [
            ("mixed source hashes", json!({"component_hashes": {"cosign": "e".repeat(64)}})),
            ("wrong host architecture", json!({"architecture": "aarch64"})),
            ("stale health", health(true, "16:00")),
            ("stale health: runtime probe failed", health(false, "17:59")),
            ("active game", json!({"active_game": true})),
            ("active game: probe unavailable", json!({"active_game": null})),
            ("two-voter quorum: 1 ready", json!({"voters": {"ready": 1, "count": 2, "names": ["mios-b550"]}})),
            ("membership must not change", json!({"voters": {"ready": 2, "count": 2, "membership_change": true}})),
            ("voter restart is not eligible", json!({"would_restart_voter": true})),
            ("deployment rollback is unavailable", json!({"rollback": {"available": false, "bootc": null, "source": "bootc"}})),
            ("live digest differs", json!({"live_image_digest": digest("f")})),
            ("missing booted digest", json!({"live_image_digest": ""})),
            ("mixed source hashes", staged(json!({"staged_component_hashes": {"cosign": "f".repeat(64)}}))),
            ("voter restart is not eligible", staged(json!({"would_restart_voter": true}))),
            ("rollback is unavailable", staged(json!({"rollback": {"available": false}}))),
            ("staged digest differs", bootc(json!({"booted": slot("b"), "staged": slot("f")}))),
            ("malformed staged digest", bootc(json!({"booted": slot("b"), "staged": {"image": {"imageDigest": "latest"}}}))),
            ("inconsistent", with(&bootc(json!({"booted": slot("b")})), json!({"live_image_digest": digest("f")}))),
        ] {
            refusal(&receipt(&with(&facts(), changes), &manifest(), REVISION)?, why)?;
        }
        Ok(())
    }),
    ("a rollout is refused for each fault of the release", || {
        let mut mixed = manifest()["components"].clone();
        mixed["kernel"]["source_revision"] = json!(revision("b"));
        for (why, changes) in [
            ("stale or incompatible artifact", json!({"source_revision": revision("b")})),
            ("stale or incompatible artifact for bootc-ps5", json!({"compatible_install_types": ["wsl-devcontainer"]})),
            ("mixed source hashes", json!({"components": mixed})),
            ("does not match host", json!({"architecture": "aarch64"})),
            ("missing signatures", json!({"signed": false, "signature": null})),
            ("missing signed digest", json!({"image_digest": ""})),
        ] {
            refusal(&receipt(&facts(), &with(&manifest(), changes), REVISION)?, why)?;
        }
        let known = setting(&["preflight", "rollout", "unverified_full_revisions"]);
        let known = known[0].as_str().unwrap();
        let candidate = with(&manifest(), json!({"source_revision": known}));
        refusal(&receipt(&facts(), &candidate, known)?, "unverified Full candidate")
    }),
    ("an overlay machine is known by its own revision and needs an earlier one", || {
        let running = "b018d1dce15d187f67d182f0665f2cfdda927fcb";
        let host = with(&facts(), json!({"hostname": "mios-4ae60", "ps5": false, "install_type": "mutable-overlay",
            "overlay_git": true, "mutable": true, "running_revision": running, "previous_revision": revision("c")}));
        let none = json!({"kind": "mios.build-manifest.v1", "source_revision": "", "architecture": "", "image_digest": "",
            "signed": false, "signature": null, "components": {}, "component_hashes": {}});
        let bound = receipt(&host, &none, REVISION)?;
        assert_eq!(bound["source_revision"], running);
        assert_eq!(bound["running_revision"], running);
        refusal(&bound, "source revision mismatch")?;

        let host = with(&facts(), json!({"install_type": "mutable-overlay", "live_image_digest": ""}));
        let artifact = json!({"image_ref": "", "image_digest": "", "compatible_install_types": ["mutable-overlay"]});
        let receipt = receipt(&host, &with(&manifest(), artifact), REVISION)?;
        refusal(&receipt, "distinct previous revision not confirmed")
    }),
    ("the probes take a rollback only from a real earlier deployment", || {
        let (head, before) = (revision("b"), revision("c"));
        let both = [head.as_str(), before.as_str()];
        let status = |rollback: Value| json!({"status": {"booted": slot("b"), "rollback": rollback}}).to_string();
        for (bootc, revisions, live, available, source) in [
            (status(slot("d")), both, digest("b"), true, "bootc"),
            (status(json!(null)), both, digest("b"), false, "bootc"),
            ("error: must be root".into(), both, String::new(), true, "overlay-git"),
            ("[\"not\", \"an\", \"object\"]".into(), both, String::new(), true, "overlay-git"),
            ("{\"status\":\"booted\"}".into(), both, String::new(), true, "overlay-git"),
            (String::new(), [&head, ""], String::new(), false, "none"),
            (String::new(), [&head, &head], String::new(), false, "none"),
            (String::new(), ["", &before], String::new(), false, "none"),
            (String::new(), ["", ""], String::new(), false, "none"),
        ] {
            let (receipt, _) = collect(&bootc, revisions, "live", "works")?;
            let found = &receipt["rollback"];
            assert_eq!(receipt["live_image_digest"], json!(live), "{bootc}");
            assert_eq!((&found["available"], &found["source"]), (&json!(available), &json!(source)), "{bootc} {revisions:?}");
            if source == "overlay-git" {
                assert_eq!(found["previous_revision"], json!(before));
                let artifact = json!({"image_ref": "", "image_digest": "", "compatible_install_types": ["mutable-overlay"]});
                eligible(json!({"install_type": "mutable-overlay", "live_image_digest": "", "rollback": found}), artifact)?;
            }
        }
        Ok(())
    }),
    ("the probes ask the cluster that answers and count only etcd members as voters", || {
        let settings = "/etc/rancher/k3s/k3s.yaml";
        let nodes = "get nodes -o json";
        for (server, kubectl, wanted) in [
            ("live", "works", format!("-n kubectl --kubeconfig {settings} {nodes}")),
            ("live", "broken", format!("-n k3s kubectl {nodes}")),
            ("https://127.0.0.1:1", "works", format!("-n kubectl --kubeconfig {settings} --server AGENT {nodes}")),
        ] {
            let (receipt, commands) = collect("", ["", ""], server, kubectl)?;
            assert_eq!(receipt["voters"], json!({"ready": 2, "count": 3, "names": ["mios-b550", "mios-ps5"]}));
            assert_eq!(receipt["health"]["readyz"], "ok");
            assert_eq!(receipt["health"]["kubeconfig"], settings);
            let last = commands.iter().rfind(|c| c.contains(nodes));
            assert_eq!(last, Some(&wanted), "{commands:?}");
        }
        Ok(())
    }),
    ("the mirror gets both architectures by digest and no disk image", || {
        let seen = publish().run()?;
        assert_eq!(seen.done.code, 0, "{:?}", seen.done);
        has(&seen.done.out, &["2 container image(s), digest-identical"])?;
        assert_eq!(seen.output, Some(format!("image={MIRROR}:6.1\n")));
        let step = |index: usize| seen.commands[index].as_str();
        let list = step(1).strip_prefix("podman manifest exists ").unwrap();
        assert_eq!(seen.commands, [
            "skopeo inspect --raw docker://quay.io/podman/machine-os:6.1".to_owned(),
            format!("podman manifest exists {list}"),
            format!("podman manifest create {list}"),
            format!("podman manifest add {list} docker://quay.io/podman/machine-os@{}", digest("a")),
            format!("podman manifest add {list} docker://quay.io/podman/machine-os@{}", digest("b")),
            format!("podman manifest push --all {list} docker://{MIRROR}:6.1"),
            format!("skopeo inspect --raw docker://{MIRROR}:6.1"),
            format!("podman manifest rm {list}"),
        ]);

        let to = Some("ghcr.io/mios-developer/machine-os-test");
        let seen = Publish { to, ..publish() }.run()?;
        assert_eq!(seen.done.code, 0, "{:?}", seen.done);
        assert_eq!(seen.output.as_deref(), Some("image=ghcr.io/mios-developer/machine-os-test:6.1\n"));
        Ok(())
    }),
    ("the mirror publishes nothing it may not or cannot read", || {
        let exits = |name, code| Publish { exits: vec![(name, code)], ..publish() };
        let no_digest = json!({"platform": {"os": "linux", "architecture": "riscv64"}});
        let source = |list: Value| Publish { source: list, ..publish() };
        // The exit code (0: any), how many commands ran before it stopped, and why.
        for (attempt, code, commands, why) in [
            (Publish { owner: "another-owner", ..publish() }, 0, 0, "outside repository owner another-owner"),
            (Publish { ci_image: "ghcr.io/old-owner/machine-os:6.1".into(), ..publish() }, 0, 0, "ci.fedora.image must equal"),
            (exits("SOURCE", "42"), 42, 1, ""),
            (source(json!([disk()])), 0, 1, "lists no usable container image digests"),
            (source(json!([image("a", "amd64"), no_digest])), 0, 1, "lists no usable container image digests"),
            (exits("EXISTS", "0"), 0, 2, "refusing existing local manifest"),
            (exits("EXISTS", "125"), 125, 2, ""),
        ] {
            let seen = attempt.run()?;
            seen.failed(code, why)?;
            assert_eq!(seen.commands.len(), commands, "{:?}", seen.commands);
            assert_eq!((seen.count("push"), seen.count("rm")), (0, 0), "{:?}", seen.commands);
        }
        Ok(())
    }),
    ("a mirror that failed or differs is not offered, and its local list is removed", || {
        let exits = |name, code| Publish { exits: vec![(name, code)], ..publish() };
        let target = |list: Value| Publish { target: list, ..publish() };
        let (amd, arm) = (image("a", "amd64"), image("b", "arm64"));
        for (attempt, code, why) in [
            (exits("PUSH", "44"), 44, ""),
            (exits("TARGET", "43"), 43, ""),
            (target(json!([image("d", "arm64"), amd])), 0, "differs from"),
            (target(json!([arm])), 0, "differs from"),
            (target(json!([arm, amd, disk()])), 0, "differs from"),
        ] {
            let seen = attempt.run()?;
            seen.failed(code, why)?;
            let created = seen.commands.iter().find_map(|c| c.strip_prefix("podman manifest create "));
            let last = format!("podman manifest rm {}", created.unwrap());
            assert_eq!(seen.commands.last(), Some(&last));
        }
        Ok(())
    }),
    ("the mirror workflow offers the image to its callers and never publishes for a pull request", || {
        let workflow = text(".github/workflows/machine-os-mirror.yml");
        let (triggers, job) = workflow.split_once("\njobs:\n  mirror:\n").unwrap();
        has(triggers, &["\n  workflow_call:\n    outputs:\n      image:\n", "\n        value: ${{ jobs.mirror.outputs.image }}\n"])?;
        has(job, &[
            "\n    if: github.event_name != 'pull_request' && github.event_name != 'pull_request_target'\n",
            "\n      packages: write\n",
            "\n      cancel-in-progress: false\n",
            "\n      image: ${{ steps.mirror.outputs.image }}\n",
        ])?;
        let (_, step) = job.split_once("\n        id: mirror\n").unwrap();
        has(step.split("\n      - ").next().unwrap(), &["\n        run: bash ./tools/mirror-machine-os.sh .\n"])
    }),
    ("the shipped image names belong to the current owner and stay signed", || {
        let image = |key| setting(&["image", key]).as_str().unwrap();
        let mirror = image("machine_os_mirror");
        assert_eq!(mirror.split('/').nth(1), Some("mios-developer"));
        let ci = format!("{mirror}:{}", image("machine_os_tag"));
        assert_eq!(setting(&["ci", "fedora", "image"]).as_str(), Some(&*ci));

        let scopes = setting(&["security", "sigstore", "scopes"]).as_array().unwrap();
        let scope = |name: &str| scopes.iter().find(|s| s["scope"].as_str() == Some(name)).unwrap();
        let owner = image("name").rsplit_once('/').unwrap().0;
        assert_eq!(owner, "ghcr.io/mios-developer");
        let (old, current) = (scope("ghcr.io/mios-dev"), scope(owner));
        assert_eq!(current["type"].as_str(), Some("sigstoreSigned"));
        for key in ["key_paths", "signed_identity"] {
            assert_eq!(current[key], old[key], "{key}");
        }
        let held = image("ref").split('@').next().unwrap();
        assert!(scopes.iter().any(|s| {
            let name = s["scope"].as_str().unwrap();
            let inside = held.strip_prefix(name).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', ':']));
            inside && s["transport"].as_str() == Some("docker") && s["type"].as_str() == Some("sigstoreSigned")
        }), "{held} is pulled unsigned");
        Ok(())
    }),
];
#[test]
fn release() {
    table(RELEASE);
}
