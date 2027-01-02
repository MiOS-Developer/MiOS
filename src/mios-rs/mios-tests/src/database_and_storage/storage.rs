// AI-hint: Tests of Ceph, CephFS and disk layout: the setup script, service data on CephFS, Forge bundles, remote backups and the storage units.
// AI-related: src/mios-rs/mios-tests/src/database_and_storage.rs, usr/libexec/mios/ceph-bootstrap.sh, usr/libexec/mios/mios-shared-data
use crate::support::*;
use serde_json::{json, Value};
use std::{
    error::Error,
    fs::{self, File},
    os::unix::{
        fs::{symlink, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant, SystemTime},
};

type Res<T> = Result<T, Box<dyn Error>>;

const BOOTSTRAP: &str = "usr/libexec/mios/ceph-bootstrap.sh";
const SHARED_DATA: &str = "usr/libexec/mios/mios-shared-data";

/// Stands in for a system command: notes its arguments, then does what the files beside it say.
const STUB: &str = r#"#!/usr/bin/env bash
name="${0##*/}"
[[ "$name" == lvs || "$name" == vgs || "$name" == ip ]] || printf '%s\n' "$name $*" >> "$STUB/calls"
[[ -x "$STUB/$name.sh" ]] && exec "$STUB/$name.sh" "$@"
[[ ! -f "$STUB/$name.out" ]] || cat "$STUB/$name.out"
exit "$(cat "$STUB/$name.rc" 2>/dev/null || echo 0)"
"#;
const TOML_GET: &str = r#"#!/usr/bin/env bash
if [[ "$1" == --section ]]; then
    jq -c --arg t "$2" 'getpath($t | split(".")) // {}' "$STUB/mios.json"
else
    jq -r --arg t "$1" --arg k "$2" --arg d "${3:-}" 'getpath($t | split(".")) // {} | if has($k) then .[$k] else $d end' "$STUB/mios.json"
fi
"#;
const COMMANDS: &str = "ip lvs vgs lvcreate lvchange wipefs cephadm ceph podman systemctl firewall-cmd mount umount findmnt systemd-notify hostname";
const CEPH: &str = r#"case "$*" in
    fsid) echo f5 ;;
    "auth get "*) printf '[%s]\n\tkey = SECRET\n' "$3" ;;
    "osd dump"*) echo '{"osds": [{"osd": 0, "uuid": "u-1", "up": 1}]}' ;;
    "config-key get dm-crypt/osd/u-1/luks") echo SECRET ;;
    "osd pool ls") ;;
    "fs ls"*) echo '[]' ;;
    "fs status"*) echo '{"mdsmap": [{"state": "active"}]}' ;;
    "fs authorize"*) printf '[client.mios-shared]\n\tkey = SECRET\n' ;;
esac"#;

fn sha256(path: &Path) -> Res<String> {
    let line = run("sha256sum").args([path]).ok()?;
    Ok(line[..64].into())
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// A pretend machine: the shipped settings, and a stand-in for every command that could change a real one.
struct Machine {
    dir: tempfile::TempDir,
    conf: toml::Table,
    env: Vec<(String, String)>,
    /// The folder of the service, see [`service`].
    folder: PathBuf,
}

impl Machine {
    fn new(changes: &[(&str, toml::Value)]) -> Machine {
        let dir = tempfile::tempdir().unwrap();
        for name in COMMANDS.split(' ') {
            stand_in(&dir.path().join("bin"), name, STUB);
        }
        stand_in(&dir.path().join("bin"), "toml-get", TOML_GET);
        fs::create_dir(dir.path().join("etc")).unwrap();
        let mut conf = settings().clone();
        conf.retain(|table, _| ["storage", "versions", "image", "blade", "ports"].contains(&table));
        let at = |name: &str| format!("{}/{name}", dir.path().display());
        let path = std::env::var("PATH").unwrap();
        let mut env = vec![("PATH".into(), format!("{}:{path}", at("bin")))];
        env.push(("STUB".into(), at("")));
        for name in "TOML_GET=bin/toml-get MEMINFO=meminfo CEPH_ETC=etc CEPH_VAR=var UNIT_DIR=units SHARED_STAGING=staging SHARED_NEWEST=newest CEPH_PAM_GATE=pam/cephfs-skip-users".split(' ') {
            let (name, file) = name.split_once('=').unwrap();
            env.push((format!("MIOS_{name}"), at(file)));
        }
        // A folder is read by the real resolver: the shipped settings and this machine's host layer, nothing else.
        let here = repo().display();
        for (name, value) in [
            ("MIOS_LIB", format!("{here}/usr/lib/mios")),
            ("MIOS_TOML_ROOT", here.to_string()),
            ("MIOS_HOST_TOML", at("host.toml")),
            ("MIOS_USER_TOML", at("no-user.toml")),
            ("MIOS_DB_AUTHORITATIVE", "0".into()),
            ("MIOS_RESOLVER_NATIVE", "0".into()),
            ("MIOS_SHARED_WAIT_S", "0".into()),
            ("MIOS_CEPH_WAIT_S", "0".into()),
        ] {
            env.push((name.into(), value));
        }
        let folder = PathBuf::new();
        let mut machine = Machine {
            dir,
            conf,
            env,
            folder,
        };
        machine.set(changes);
        for (name, text) in [
            ("hostname.out", "b550\n"),
            ("vgs.out", "  751619276800\n"),
            ("lvs.rc", "5"),
            ("meminfo", "MemAvailable: 8388608 kB\n"),
        ] {
            machine.write(name, text);
        }
        let cards = [
            ("lo", "127.0.0.1", 8, "host"),
            ("usb0", "10.9.9.2", 24, "global"),
            ("lan0", "192.0.2.10", 24, "global"),
        ]
        .map(|(name, address, prefix, scope)| {
            let address = json!({"local": address, "prefixlen": prefix, "scope": scope});
            json!({"ifname": name, "addr_info": [address]})
        });
        machine.write("ip.out", &json!(cards).to_string());
        machine
    }

    /// Changes settings, for the settings reader and for the resolver.
    fn set(&mut self, changes: &[(&str, toml::Value)]) {
        for (path, value) in changes {
            let (tables, key) = path.rsplit_once('.').unwrap();
            let mut table = &mut self.conf;
            for name in tables.split('.') {
                table = table[name].as_table_mut().unwrap();
            }
            table.insert(key.into(), value.clone());
        }
        self.write("mios.json", &serde_json::to_string(&self.conf).unwrap());
        let folders = self.conf["storage"]["shared"]["folders"]
            .as_table()
            .unwrap();
        let layer = format!("[storage.shared.folders]\n{folders}");
        self.write("host.toml", &layer);
    }

    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn write(&self, name: &str, text: &str) {
        write(&self.at(name), text);
    }
    /// What the stand-in for a command does instead of the usual.
    fn script(&self, command: &str, body: &str) {
        let text = format!("#!/usr/bin/env bash\n{body}\n");
        stand_in(self.dir.path(), &format!("{command}.sh"), &text);
    }
    fn remove(&self, name: &str) {
        fs::remove_file(self.at(name)).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.at(name)).unwrap_or_default()
    }
    fn calls(&self) -> String {
        self.read("calls")
    }

    fn bash(&self, args: &[&str]) -> Run {
        let start = run("bash").args(args);
        let env = self.env.iter();
        env.fold(start, |run, (name, value)| run.env(name, value))
    }
    /// One function of a script, without running anything else in it.
    fn call(&self, script: &str, call: &[&str]) -> Run {
        let source = ["-c", r#"source "$1"; shift; "$@""#, "bash", script];
        self.bash(&[&source, call].concat())
    }
    /// The answer of one decision of the setup, or why it is refused. The call is split at spaces.
    fn decides(&self, call: &str, want: Result<&str, &str>) -> Check {
        self.answers(call, "", want)
    }
    fn answers(&self, call: &str, input: &str, want: Result<&str, &str>) -> Check {
        let call: Vec<_> = call.split(' ').collect();
        let ask = self.call(BOOTSTRAP, &call).input(input);
        match want {
            Ok(answer) => assert_eq!(ask.ok()?, answer, "{call:?}"),
            Err(why) => drop(ask.refused(why)?),
        }
        Ok(())
    }

    /// Starts the lock holder as systemd would, and waits until it is ready or gives up.
    fn hold(&self) -> Hold {
        let ready = || self.calls().matches("systemd-notify --ready").count();
        let (before, err) = (ready(), tempfile::NamedTempFile::new().unwrap());
        let child = Command::new("bash")
            .args([SHARED_DATA, "hold", "forge"])
            .current_dir(repo())
            .env_clear()
            .envs(self.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(err.reopen().unwrap())
            .process_group(0)
            .spawn()
            .unwrap();
        let mut hold = Hold {
            child,
            err,
            orphans: false,
        };
        let end = Instant::now() + Duration::from_secs(50);
        while hold.runs() && ready() == before && Instant::now() < end {
            thread::sleep(Duration::from_millis(30));
        }
        assert!(ready() > before || !hold.runs(), "neither ready nor ended");
        hold
    }
}

struct Hold {
    child: Child,
    err: tempfile::NamedTempFile,
    /// It was killed alone, so what it started may still run.
    orphans: bool,
}
impl Hold {
    /// Kills the holder alone: a child of it must not keep the lock.
    fn dies(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.orphans = true;
    }
    fn runs(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }
    /// Its exit code must be `code`; the answer is what it said.
    fn ends(mut self, code: i32) -> Res<String> {
        let end = Instant::now() + Duration::from_secs(30);
        while self.runs() && Instant::now() < end {
            thread::sleep(Duration::from_millis(30));
        }
        let said = fs::read_to_string(self.err.path())?;
        match self.child.try_wait()?.and_then(|status| status.code()) {
            Some(got) if got == code => Ok(said),
            got => Err(format!("the holder ended with {got:?}, not {code}: {said}").into()),
        }
    }
}
impl Drop for Hold {
    fn drop(&mut self) {
        if self.runs() || self.orphans {
            let group = format!("-{}", self.child.id());
            let kill = ["-KILL", "--", &group];
            Command::new("kill")
                .args(kill)
                .stderr(Stdio::null())
                .status()
                .ok();
            self.child.wait().ok();
        }
    }
}

/// The build receipt, patch and image a Forge start is checked against, as environment.
fn forge_image(root: &Path, patch: &Path) -> Res<Vec<(String, String)>> {
    let (receipt, patch_sha) = (root.join("forge-build.json"), sha256(patch)?);
    let digest = |digit: &str| format!("sha256:{}", digit.repeat(64));
    let commit = "a".repeat(40);
    // The image builder's own writer.
    run("bash")
        .args([
            "usr/libexec/mios/57-mios-sys-build.sh",
            "--write-forge-receipt",
        ])
        .args([&receipt])
        .args(["v17.0.1", &commit, "forgejo/base", &digest("c")])
        .args(["forgejo/builder", &digest("d"), &patch_sha, &digest("b")])
        .ok()?;
    let image = json!([{"Digest": digest("b"), "Labels": {
        "org.mios.forge.source-ref": "v17.0.1",
        "org.mios.forge.source-commit": commit,
        "org.mios.forge.patch-sha256": patch_sha,
        "org.mios.forge.stdin-password": "1",
    }}]);
    let script =
        format!("#!/bin/sh\n[ \"$1 $2\" = 'image exists' ] && exit 0\ncat <<'EOF'\n{image}\nEOF\n");
    let podman = stand_in(root, "forge-podman", &script);
    Ok([
        ("MIOS_FORGE_BUILD_RECEIPT", receipt.as_path()),
        ("MIOS_FORGE_PATCH", patch),
        ("MIOS_PODMAN_BIN", &podman),
    ]
    .map(|(name, path)| (name.into(), path.display().to_string()))
    .into())
}

/// Whether Forge may start on `data`: the reason it is refused, if any.
fn admit(env: &[(String, String)], data: &Path, shared: &str, refusal: Option<&str>) -> Check {
    let call = r#"source "$1"; DIR="$2"; SHARED="$3"; admit_forge"#;
    let start = run("bash").args(["-c", call, "bash", SHARED_DATA]);
    let start = start.args([data]).args([shared]);
    let done = env
        .iter()
        .fold(start, |run, (name, value)| run.env(name, value))
        .done()?;
    match refusal {
        None if done.code == 0 => Ok(()),
        Some(why) if done.code == 75 => has(&done.err, &[why]),
        _ => Err(format!("wanted {refusal:?}: {done:?}").into()),
    }
}

/// A machine whose Forge folder is a scratch folder, on pretend CephFS when `mounts` names it.
fn service(on_cephfs: bool) -> Res<Machine> {
    let mut m = Machine::new(&[]);
    m.folder = m.at("data");
    m.write("data/forgejo.db", "first");
    let services = if on_cephfs { vec!["forge"] } else { vec![] };
    let folder = m.folder.display().to_string();
    m.set(&[
        ("storage.shared.services", services.into()),
        ("storage.shared.folders.forge", folder.into()),
    ]);
    let patch = repo().join("usr/share/mios/forge/password-stdin.patch");
    m.env.extend(forge_image(m.dir.path(), &patch)?);
    m.script(
        "mount",
        r#"[[ ! -e "$STUB/no-ceph" ]] && echo "$4" >> "$STUB/mounts""#,
    );
    m.script("umount", r#"sed -i "\|^$1\$|d" "$STUB/mounts""#);
    m.script(
        "findmnt",
        r#"grep -qxF "${@: -1}" "$STUB/mounts" 2>/dev/null && echo ceph"#,
    );
    // The service is stopped, and has the one-machine check.
    m.script(
        "systemctl",
        r#"[[ "$1" == is-active ]] && { cat "$STUB/active" 2>/dev/null || echo inactive; exit 3; }
cat "$STUB/requires" 2>/dev/null || echo "mios-shared-data@forge.service""#,
    );
    Ok(m)
}

/// Two machines, b550 and x870e, with one Forge folder on CephFS that was copied there.
fn two_machines() -> Res<(Machine, Machine)> {
    let (first, mut second) = (service(true)?, service(true)?);
    write(&first.folder.join(".mios-copied"), "copied\n");
    let folder = first.folder.display().to_string();
    second.set(&[("storage.shared.folders.forge", folder.into())]);
    second.write("hostname.out", "x870e\n");
    Ok((first, second))
}

/// Remote backups of `src` to `dst`, with a record of each in `records`.
struct Backups {
    dir: tempfile::TempDir,
    path: Option<PathBuf>,
}
/// Stands in for the encoder where compression is not what is tested.
const STORED: &str =
    r#"case " $* " in *" -d "*) tail -c +5;; *) printf '\050\265\057\375'; cat;; esac"#;

impl Backups {
    fn new() -> Backups {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("src")).unwrap();
        Backups { dir, path: None }
    }
    /// A PATH with what the launcher needs, no transport, and `zstd` as the encoder.
    fn only(mut self, zstd: Option<&str>) -> Backups {
        let bin = self.dir.path().join("bin");
        fs::remove_dir_all(&bin).ok();
        fs::create_dir(&bin).unwrap();
        let path = std::env::var_os("PATH").unwrap();
        for name in "bash sh dirname find grep cat tail".split(' ') {
            let from = std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|file| file.is_file());
            symlink(from.unwrap(), bin.join(name)).unwrap();
        }
        if let Some(script) = zstd {
            stand_in(&bin, "zstd", &format!("#!/bin/sh\n{script}\n"));
        }
        self.path = Some(bin);
        self
    }
    fn at(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }
    fn run_to(&self, target: &str, more: &[&str]) -> Res<Done> {
        let dir = self.dir.path().display();
        let mut run = miosd("mios-backup-remote")
            .args(["--json", "--source", &format!("{dir}/src")])
            .args(["--dest", &format!("{dir}/{target}")])
            .args(["--manifest-dir", &format!("{dir}/records")])
            .args(more);
        if let Some(path) = &self.path {
            run = run.env("PATH", path);
        }
        run.done()
    }
    fn delivered(&self, more: &[&str]) -> Res<Value> {
        let done = self.run_to("dst", more)?;
        assert_eq!(done.code, 0, "{more:?} {done:?}");
        let report: Value = serde_json::from_str(&done.out)?;
        assert_eq!(report["status"], "success");
        Ok(report)
    }
    fn chunks(&self) -> Vec<PathBuf> {
        let mut names = names(&self.at("dst"));
        names.retain(|name| name.ends_with(".chunk.zst"));
        names.iter().map(|name| self.at("dst").join(name)).collect()
    }
    fn wrote_nothing(&self) -> bool {
        !self.at("dst").exists() && names(&self.at("records")).is_empty()
    }
}

pub(super) const CASES: &[Case] = &[
    ("storage units start their tools in miosd", || {
        for (tool, unit, action, hourly) in [
            (
                "usr/libexec/mios/mios-ceph-snap",
                "mios-ceph-snap",
                "create /",
                true,
            ),
            (
                "usr/libexec/mios/mios-user-cephfs",
                "mios-user-snapshot@",
                "snapshot %i",
                true,
            ),
            (
                "usr/libexec/mios/storage/mios-cephfs-quota",
                "mios-cephfs-quota",
                "reconcile",
                true,
            ),
            (
                "usr/libexec/mios/storage/mios-ledger-sync",
                "mios-ledger-sync",
                "sync",
                false,
            ),
        ] {
            let up = "../".repeat(tool.matches('/').count() - 1);
            let link = fs::read_link(repo().join(tool))?;
            assert_eq!(link, Path::new(&format!("{up}bin/miosd")), "{tool}");
            let service = text(format!("usr/lib/systemd/system/{unit}.service").leak());
            let start = unit_values(service, "Service", "ExecStart");
            assert!(
                start[0].starts_with(&format!("/{tool} {action}")),
                "{start:?}"
            );
            assert_eq!(
                unit_values(service, "Service", "Type"),
                ["oneshot"],
                "{unit}"
            );
            if hourly {
                let timer = text(format!("usr/lib/systemd/system/{unit}.timer").leak());
                assert_eq!(
                    unit_values(timer, "Timer", "OnCalendar"),
                    ["hourly"],
                    "{unit}"
                );
            }
        }
        Ok(())
    }),
    ("the S3 gateway listens on this machine only", || {
        let unit = setting(&["containers", "mios-radosgw"]);
        let container = &unit["Container"];
        let port = setting(&["ports", "radosgw"]).to_string();
        for section in ["Unit", "Service", "Install"] {
            assert!(unit[section].is_table(), "{section}");
        }
        assert_eq!(container["ContainerName"].as_str(), Some("mios-radosgw"));
        assert_eq!(unit["Service"]["Restart"].as_str(), Some("always"));
        has(
            container["Image"].as_str().unwrap(),
            &["quay.io/ceph/ceph:"],
        )?;
        has(container["HealthCmd"].as_str().unwrap(), &["curl", &port])?;
        let published = container["PublishPort"].as_str().unwrap();
        assert!(published.starts_with("127.0.0.1:"), "{published}");
        has(published, &[&port])?;
        has(
            &container["Volume"].to_string(),
            &["\"/etc/ceph:", "/radosgw:"],
        )
    }),
    ("the weekly cleanup keeps tagged and Ceph images", || {
        let command = setting(&["units", "mios-podman-gc.service", "Service", "ExecStart"]);
        let command = command.as_str().unwrap();
        let words: Vec<_> = command.split(' ').collect();
        assert_eq!(words[1..4], ["image", "prune", "-f"]);
        for bad in ["-a", "--all", "system"] {
            assert!(!words.contains(&bad), "{command}");
        }
        // The Ceph image carries this label.
        has(
            command,
            &["--filter until=168h", "--filter label!=ceph=True"],
        )
    }),
    ("a backup sends only new chunks", || {
        let backups = Backups::new().only(Some(STORED));
        let files = |name: &str, count: usize, words: usize| {
            for i in 0..count {
                let text = format!("{name}_{i:04}_").repeat(words);
                write(&backups.at("src").join(format!("{name}{i}")), &text);
            }
            count * words * (name.len() + 6)
        };
        let old = files("static", 5, 80_000);
        let first = backups.delivered(&["--chunk-size", "1048576", "--verify"])?;
        assert_eq!(
            [&first["new_chunks_count"], &first["reused_chunks_count"]],
            [5, 0]
        );
        assert_eq!(first["verified"], true, "{first}");
        let new = files("diff", 10, 60_000);
        fs::remove_dir_all(backups.at("dst"))?;
        let second = backups.delivered(&["--chunk-size", "1048576"])?;
        assert_eq!(
            [&second["new_chunks_count"], &second["reused_chunks_count"]],
            [10, 5]
        );
        assert_eq!(second["total_raw_bytes"], old + new);
        let saved = (old as f64 / (old + new) as f64 * 1e4).round() / 1e2;
        assert_eq!(second["dedup_ratio_pct"], saved);
        // The target was emptied, so what is there now is exactly what was sent.
        let sent = backups.chunks();
        let bytes: u64 = sent
            .iter()
            .map(|chunk| chunk.metadata().unwrap().len() - 4)
            .sum();
        assert_eq!((sent.len(), bytes), (10, new as u64));
        Ok(())
    }),
    ("a backup that fails leaves nothing", || {
        // An empty source needs no encoder, so only the transport is missing.
        let mut backups = Backups::new().only(None);
        let done = backups.run_to("missing:remote", &[])?;
        let report: Value = serde_json::from_str(&done.out)?;
        assert_eq!((done.code, &report["status"]), (1, &json!("failed")));
        assert_eq!(report["backend"], "rclone");
        has(&done.err, &["sync failed: rclone"])?;
        assert!(!backups.at("missing:remote").exists() && backups.wrote_nothing());

        write(&backups.at("src/data.bin"), &"PAYLOAD".repeat(1000));
        // Works for the first probe only, so the failure comes while chunks are staged.
        let once = format!(r#"[ -e "$0.used" ] && exit 4; : > "$0.used"; {STORED}"#);
        for (encoder, code, why) in [
            (None, 2, "zstd CLI could not be executed"),
            (
                Some("cat >/dev/null; echo broken >&2; exit 3"),
                2,
                "exit status: 3): broken",
            ),
            (Some("cat"), 2, "without a Zstandard frame header"),
            (Some(once.as_str()), 1, "exit status: 4"),
        ] {
            backups = backups.only(encoder);
            let done = backups.run_to("dst", &[])?;
            assert_eq!(done.code, code, "{why}: {done:?}");
            has(&done.err, &[why])?;
            assert!(backups.wrote_nothing(), "{why}");
        }
        backups = backups.only(Some(STORED));
        for level in "0 -1 -100 23 99 1000 2.5 x".split(' ').chain([""]) {
            let done = backups.run_to("dst", &[&format!("--zstd-level={level}")])?;
            let (code, why) = match level.parse::<i64>() {
                Ok(_) => (1, "Invalid zstd compression level"),
                Err(_) => (2, "invalid int value"),
            };
            assert_eq!(done.code, code, "{level}: {done:?}");
            has(&done.err, &[why])?;
            assert!(backups.wrote_nothing(), "{level}");
        }
        Ok(())
    }),
    ("a backup keeps the newest records", || {
        let backups = Backups::new().only(None);
        for age in 1..6 {
            let path = backups.at(&format!("records/manifest_{age}.json"));
            write(&path, "{}");
            let then = SystemTime::now() - Duration::from_secs(age * 100);
            File::options().write(true).open(path)?.set_modified(then)?;
        }
        let report = backups.delivered(&["--retention-count", "3"])?;
        assert_eq!(report["pruned_manifests"], 3);
        let newest = format!("manifest_{}.json", report["snapshot_id"].as_str().unwrap());
        let mut kept = vec!["manifest_1.json".into(), "manifest_2.json".into(), newest];
        kept.sort();
        assert_eq!(names(&backups.at("records")), kept);
        Ok(())
    }),
    ("stored chunks restore the source", || {
        if !installed("zstd") {
            return skip("needs zstd");
        }
        let backups = Backups::new();
        let unpack = |frame: &Path| {
            let plain = backups.at("plain");
            let args = ["-d", "-q", "-f", "-o"].map(Path::new);
            let done = run("zstd").args(args).args([&plain, frame]).done()?;
            Ok::<_, Box<dyn Error>>((done.code == 0).then_some(plain))
        };
        let magic = b"\x28\xb5\x2f\xfd";
        let fake = [magic, "\u{78}\u{1}not a frame".repeat(50).as_bytes()].concat();
        fs::write(backups.at("fake.zst"), &fake)?;
        assert!(
            unpack(&backups.at("fake.zst"))?.is_none(),
            "the decoder takes anything"
        );

        let mut noise = 0x2545_f491_4f6c_dd1d_u64;
        let mixed = (0..9472).map(|i| i as u8).chain((0..8192).map(|_| {
            noise ^= noise << 13;
            noise ^= noise >> 7;
            noise ^= noise << 17;
            noise as u8
        }));
        let payloads = [
            ("mixed.bin", mixed.chain([0; 512]).collect()),
            ("one", b"x".to_vec()),
            ("empty", vec![]),
            ("run", vec![255; 1024]),
            ("text", b"STAGED_ROUNDTRIP_BLOCK_".repeat(4096)),
        ];
        for (name, payload) in &payloads {
            fs::write(backups.at("src").join(name), payload)?;
        }
        for level in ["1", "3", "19", "22"] {
            let report =
                backups.delivered(&["--verify", "--chunk-size", "4096", "--zstd-level", level])?;
            assert_eq!(report["verified"], true, "{report}");
            let size = |key: &str| report[key].as_u64().unwrap();
            assert!(
                size("compressed_payload_bytes") < size("total_raw_bytes"),
                "{level}"
            );
            let id = report["snapshot_id"].as_str().unwrap();
            let manifest = fs::read(backups.at("dst").join(format!("manifest_{id}.json")))?;
            let manifest: Value = serde_json::from_slice(&manifest)?;
            assert_eq!(manifest["total_files"], payloads.len());
            for (name, payload) in &payloads {
                let mut restored = Vec::new();
                for chunk in manifest["files"][name]["chunks"].as_array().unwrap() {
                    let digest = chunk["sha256"].as_str().unwrap();
                    let frame = backups.at("dst").join(format!("{digest}.chunk.zst"));
                    assert!(fs::read(&frame)?.starts_with(magic));
                    let plain = unpack(&frame)?.ok_or("another decoder refuses the chunk")?;
                    assert_eq!(sha256(&plain)?, digest);
                    let bytes = fs::read(&plain)?;
                    assert_eq!(manifest["chunk_index"][digest]["length"], bytes.len());
                    restored.extend(bytes);
                }
                assert!(restored == *payload, "{name} at level {level}");
            }
            fs::remove_dir_all(backups.at("dst"))?;
            fs::remove_dir_all(backups.at("records"))?;
        }

        let backups = Backups::new();
        write(
            &backups.at("src/data.bin"),
            &"CORRUPTION_DETECTION_".repeat(512),
        );
        backups.delivered(&[])?;
        let chunk = &backups.chunks()[0];
        let frame = fs::read(chunk)?;
        let flipped = |at: usize| {
            let mut frame = frame.clone();
            frame[at] ^= 0xff;
            frame
        };
        for (damage, broken) in [
            ("body start", flipped(10)),
            ("body", flipped(frame.len() / 2)),
            ("checksum", flipped(frame.len() - 2)),
            ("cut short", frame[..frame.len() / 2].to_vec()),
            ("last byte gone", frame[..frame.len() - 1].to_vec()),
            ("trailing bytes", [&frame[..], b"GARBAGE_TAIL"].concat()),
            ("no magic", vec![0; 128]),
            ("not a frame", fake),
        ] {
            fs::write(chunk, broken)?;
            // The record says this chunk is already there, so it is checked, not sent again.
            let done = backups.run_to("dst", &["--verify"])?;
            let report: Value = serde_json::from_str(&done.out)?;
            assert_eq!(
                (done.code, &report["new_chunks_count"]),
                (1, &json!(0)),
                "{damage}"
            );
            assert_eq!(report["verified"], false, "{damage}");
            has(
                report["verification_msg"].as_str().unwrap(),
                &["failed restore validation"],
            )?;
        }
        Ok(())
    }),
    ("CephFS takes only a volume made for it", || {
        let ours = "volume_state fedora/mios-osd 100";
        let m = Machine::new(&[]);
        m.decides(ours, Ok("create\n"))?;
        for name in "/dev/sdb /dev/sdb1 sdb /dev/fedora/root a/b/c --all/x"
            .split(' ')
            .chain([""])
        {
            let call = format!("volume_state {name} 100");
            m.decides(&call, Err("never a disk or partition"))?;
        }
        m.write("vgs.out", &format!("  {}\n", 99_u64 << 30));
        m.decides(ours, Err("does not have 100 GiB unassigned"))?;
        m.remove("lvs.rc");
        let foreign = Err("may hold data");
        for (file, content, want) in [
            ("lvs.out", "  \n", foreign),
            ("lvs.out", "  someone-elses\n", foreign),
            ("lvs.out", "  ceph.osd_id=0,ceph.osd_fsid=1\n", foreign),
            ("lvs.out", "  mios-osd\n", Ok("prepare\n")),
            (
                "wipefs.out",
                "mios-osd 0x0 xfs\n",
                Err("data Ceph did not write"),
            ),
            // No answer is not "empty".
            ("wipefs.out", "", Ok("prepare\n")),
            ("wipefs.rc", "1", Err("cannot be read")),
            (
                "lvs.out",
                "  ceph.osd_id=0,mios-osd,mios-osd-ready\n",
                Ok("ready\n"),
            ),
            // The power went while Ceph prepared it.
            (
                "lvs.out",
                "  ceph.osd_id=0,mios-osd\n",
                Err("never held data"),
            ),
        ] {
            m.write(file, content);
            m.decides(ours, want)?;
        }
        Ok(())
    }),
    ("no second CephFS cluster beside an older one", || {
        let m = Machine::new(&[("storage.cephfs.osd_volume", "fedora/mios-osd".into())]);
        m.decides("first_cluster create", Ok(""))?;
        m.decides("first_cluster ready", Err("Do not remove the volume"))?;
        fs::create_dir_all(m.at("var/bootstrap-osd"))?;
        m.decides("first_cluster create", Ok(""))?;
        let old = "0f3c1d2e-aaaa-bbbb-cccc-0123456789ab";
        fs::create_dir(m.at("var").join(old))?;
        let why = format!("a cluster without keys: {old}");
        m.decides("first_cluster create", Err(&why))
    }),
    ("limits of the CephFS setup", || {
        let mut m = Machine::new(&[]);
        for (call, want) in [
            ("memory_fits", Ok("")),
            ("copies_fit 1 1", Ok("")),
            ("copies_fit 3 3", Ok("")),
            ("copies_fit 2 1", Err("there are 1")),
            ("copies_fit 3 2", Err("there are 2")),
            ("copies_fit 0 3", Err("copies = 0")),
            ("copies_fit x 3", Err("copies = x")),
            ("ceph_image", Ok("quay.io/ceph/ceph:v21\n")),
            // The address is never guessed.
            ("mon_address", Err("set [storage.cephfs].monitors")),
        ] {
            m.decides(call, want)?;
        }
        // The firewall names machines, not networks.
        let rule = r#"rule family="ipv4" source address="192.0.2.11" service name="ceph" accept"#;
        let rules = format!("{rule}\n{}\n", rule.replace("ceph", "ceph-mon"));
        m.answers("peer_rules", "192.0.2.11\n", Ok(&rules))?;
        for wide in ["0.0.0.0\n", "0.0.0.0/0\n", "192.0.2.0/24\n", "any\n"] {
            m.answers("peer_rules", wide, Err("single IPv4 addresses"))?;
        }
        let monitors = vec!["203.0.113.5", "192.0.2.10:6789"];
        m.set(&[
            ("versions.ceph", "latest".into()),
            ("storage.cephfs.monitors", monitors.into()),
        ]);
        m.decides("ceph_image", Err("must name a release"))?;
        m.decides("mon_address", Ok("192.0.2.10/24\n"))?;
        m.write("meminfo", "MemAvailable: 4403200 kB\n");
        m.decides("memory_fits", Err("free 820 MiB of memory first"))?;
        m.write("meminfo", "MemAvailable: 8388608 kB\n");
        for (mib, why) in [(512, "896 or more"), (4096, "more than memory_limit_gib")] {
            m.set(&[("storage.cephfs.osd_memory_target_mib", mib.into())]);
            m.decides("memory_fits", Err(why))?;
        }
        Ok(())
    }),
    ("an unready CephFS setup changes nothing", || {
        let mut m = Machine::new(&[]);
        m.bash(&[BOOTSTRAP]).ok()?;
        assert!(!m.at("var/.bootstrapped").exists(), "it is off as shipped");
        assert!(
            !m.at("pam").exists(),
            "the login check is on without CephFS"
        );
        m.set(&[
            ("storage.cephfs.enable", true.into()),
            ("storage.cephfs.osd_device", "".into()),
            ("storage.cephfs.osd_volume", "".into()),
        ]);
        m.bash(&[BOOTSTRAP]).refused("osd_volume is empty")?;
        assert_eq!(m.calls(), "");
        m.set(&[
            ("storage.cephfs.osd_volume", "fedora/mios-osd".into()),
            ("storage.cephfs.monitors", vec!["192.0.2.10"].into()),
        ]);
        m.write("meminfo", "MemAvailable: 1048576 kB\n");
        m.bash(&[BOOTSTRAP]).refused("nothing was changed")?;
        assert_eq!(m.calls(), "");
        m.decides(
            "osd_device_state /dev/null mios-osd/osd0 100",
            Err("not a block device"),
        )?;

        // A volume of another cluster is never called empty.
        m.remove("lvs.rc");
        let tags = "  ceph.osd_fsid=u-9,ceph.osd_id=0,mios-osd,mios-osd-ready\n";
        m.write("lvs.out", tags);
        for (ceph, why) in [(CEPH, "may hold its data"), ("exit 1", "does not answer")] {
            m.script("ceph", ceph);
            let said = m.call(BOOTSTRAP, &["add_osd"]).refused(why)?;
            lacks(&said, &["lvremove"])?;
        }
        Ok(())
    }),
    ("CephFS checks a login only where it is on", || {
        let m = Machine::new(&[]);
        m.decides("login_check_on", Ok(""))?;
        // An operator's list of accounts to skip is kept.
        m.write("pam/cephfs-skip-users", "svc-backup\n");
        m.decides("login_check_on", Ok(""))?;
        assert_eq!(m.read("pam/cephfs-skip-users"), "svc-backup\n");
        has(
            text(BOOTSTRAP),
            &["MIOS_CEPH_PAM_GATE:-/etc/mios/pam/cephfs-skip-users}"],
        )?;

        let login: Vec<_> = text("usr/lib/pam.d/system-auth").lines().collect();
        let checks = |line: &&str| line.contains("mios-cephfs-provision") && !line.starts_with('#');
        assert_eq!(login.iter().filter(|line| checks(line)).count(), 1);
        let at = login.iter().position(|line| checks(&line)).unwrap();
        let words = |line: &str| line.split_whitespace().collect::<Vec<_>>().join(" ");
        // pam_exec expands nothing, so the shell reads the user from PAM_USER.
        let check = r#"session optional pam_exec.so type=open_session /bin/sh -c [exec /usr/libexec/mios/mios-cephfs-provision validate "$PAM_USER"]"#;
        assert_eq!(words(login[at]), check);
        let own = text("usr/lib/pam.d/mios-cephfs-auth");
        assert_eq!(own.lines().find(checks).map(words).as_deref(), Some(check));
        // The gate jumps on success only: a jump on failure would make every logout fail.
        assert_eq!(
            words(login[at - 1]),
            "session [success=1 default=ignore] pam_listfile.so item=user sense=allow file=/etc/mios/pam/cephfs-skip-users onerr=succeed quiet"
        );
        Ok(())
    }),
    ("a whole CephFS setup", || {
        let m = Machine::new(&[
            ("storage.cephfs.enable", true.into()),
            ("storage.cephfs.osd_device", "".into()),
            ("storage.cephfs.osd_volume", "fedora/mios-osd".into()),
            ("storage.cephfs.monitors", vec!["192.0.2.10"].into()),
        ]);
        m.script("ceph", CEPH);
        m.script(
            "cephadm",
            r#"case "$*" in
    *bootstrap*) printf "[global]\nfsid = f5\n" > "$STUB/etc/ceph.conf"
        echo SECRET > "$STUB/etc/ceph.client.admin.keyring"
        while [[ "$1" != --config ]]; do shift; done
        cp "$2" "$STUB/settings" ;;
    *) cat >> "$STUB/stdin" ;;
esac"#,
        );
        m.script(
            "lvcreate",
            r#"rm -f "$STUB/lvs.rc"; echo "  ceph.encrypted=1,ceph.osd_fsid=u-1,ceph.osd_id=0,mios-osd" > "$STUB/lvs.out""#,
        );
        m.script("systemctl", r#"[[ "$1" != is-active ]]"#);
        m.script("umount", r#"rm -rf "${1:?}/services""#);
        m.script(
            "firewall-cmd",
            r#"case "$*" in
    *--get-zone*) echo public ;;
    *--list-rich-rules*) for s in ceph ssh; do echo "rule family=\"ipv4\" source address=\"192.0.2.99\" service name=\"$s\" accept"; done ;;
esac"#,
        );
        let done = m.bash(&[BOOTSTRAP]).done()?;
        assert_eq!(done.code, 0, "{}", done.err);
        assert!(m.at("var/.bootstrapped").exists());
        assert!(m.at("pam/cephfs-skip-users").is_file(), "no login check");
        let calls = m.calls();
        let boot = calls
            .lines()
            .find(|line| line.contains(" bootstrap "))
            .unwrap();
        has(
            boot,
            &[
                "--image quay.io/ceph/ceph:v21",
                "--mon-ip 192.0.2.10 ",
                "--skip-firewalld",
                "--skip-ssh",
            ],
        )?;
        lacks(boot, &["--single-host-defaults"])?;
        has(
            &calls,
            &[
                "lvcreate --yes --wipesignatures y --addtag mios-osd --size 100g --name mios-osd fedora",
                "deploy --fsid f5 --name osd.0 --skip-firewalld --config-json -",
                "deploy --fsid f5 --name mds.cephfs.b550 --skip-firewalld --config-json -",
                "MemoryMax=4G",
                &format!(
                    "ceph config set mgr mgr/dashboard/ssl_server_port {}\n",
                    setting(&["ports", "ceph_dashboard"])
                ),
                r#"--remove-rich-rule=rule family="ipv4" source address="192.0.2.99" service name="ceph" accept"#,
            ],
        )?;
        // Other rules stay.
        lacks(&calls, &[r#"service name="ssh""#])?;
        let prepared = calls
            .find("lvm prepare --data fedora/mios-osd --dmcrypt\n")
            .unwrap();
        has(
            &calls[prepared..],
            &["lvchange --quiet --addtag mios-osd-ready fedora/mios-osd\n"],
        )?;
        let mounts = format!("RequiresMountsFor={}\n", m.at("var").display());
        has(
            &m.read("units/ceph-f5@.service.d/10-mios.conf"),
            &[
                r#"grep -qF " 192.0.2.10/""#,
                "StartLimitIntervalSec=0\n[Service]",
                &mounts,
                "OOMScoreAdjust=-900\n",
            ],
        )?;
        has(
            &m.read("settings"),
            &[
                "osd_pool_default_size = 1\n",
                "osd_memory_target = 1073741824\n",
                "osd_memory_target_autotune = false\n",
                "mon_memory_target = 536870912\n",
                "mds_cache_memory_limit = 1073741824\n",
            ],
        )?;
        // Keys go through a pipe only.
        lacks(&(calls + &done.out + &done.err), &["SECRET"])?;
        has(&m.read("stdin"), &["SECRET"])?;
        // The second is the disk key, outside the monitor's records.
        for key in ["etc/ceph.client.mios-shared.keyring", "etc/osd-u-1.luks"] {
            has(&m.read(key), &["SECRET"])?;
            assert_eq!(mode(&m.at(key)), 0o600, "{key}");
        }
        Ok(())
    }),
    ("a service keeps its old folder by default", || {
        assert_eq!(
            setting(&["storage", "shared", "services"]).to_string(),
            "[]"
        );
        let mut m = service(false)?;
        m.hold().ends(0)?;
        has(&m.calls(), &["systemd-notify --ready"])?;
        lacks(&m.calls(), &["mount -t ceph"])?;

        // Still on CephFS from before: switched back.
        m.write("mounts", &format!("{}\n", m.folder.display()));
        m.hold().ends(0)?;
        has(&m.calls(), &[&format!("umount {}", m.folder.display())])?;
        assert_eq!(m.read("mounts"), "");
        // And to CephFS again, without a new copy.
        m.set(&[("storage.shared.services", vec!["forge"].into())]);
        has(&m.hold().ends(75)?, &["newer data in its old folder"])?;
        m.bash(&[SHARED_DATA, "copy", "forge"])
            .refused("already on CephFS")?;
        Ok(())
    }),
    ("no service on CephFS falls back to its old folder", || {
        let m = service(true)?;
        m.write("no-ceph", "");
        has(&m.hold().ends(1)?, &["CephFS is not available"])?;
        m.remove("no-ceph");
        has(&m.hold().ends(75)?, &["was never copied"])?;
        m.write("mios.json", "{}");
        has(&m.hold().ends(75)?, &["mios.toml cannot be read"])?;
        lacks(&m.calls(), &["systemd-notify"])
    }),
    ("one machine at a time runs a service on CephFS", || {
        let (first, second) = two_machines()?;
        let mut running = first.hold();
        assert!(running.runs());
        has(&second.hold().ends(75)?, &["already runs on b550"])?;
        lacks(&second.calls(), &["systemd-notify"])?;
        // The machine dies, and its lock goes with it.
        running.dies();
        assert!(second.hold().runs());
        Ok(())
    }),
    ("a machine waits for its own old lock", || {
        let (before, mut after) = two_machines()?;
        after.write("hostname.out", "b550\n");
        after.env.push(("MIOS_SHARED_WAIT_S".into(), "20".into()));
        let mut old = before.hold();
        assert!(old.runs());
        // CephFS gives the old lock up.
        let gone = thread::spawn(move || {
            thread::sleep(Duration::from_secs(3));
            let end = Instant::now();
            old.dies();
            (end, old)
        });
        let mut new = after.hold();
        let ready = Instant::now();
        assert!(new.runs());
        has(&after.calls(), &["systemd-notify --ready"])?;
        assert!(gone.join().unwrap().0 < ready, "it did not wait");
        Ok(())
    }),
    ("a machine that CephFS dropped starts over", || {
        let mut m = service(true)?;
        m.env.push(("MIOS_SHARED_CHECK_S".into(), "0.2".into()));
        write(&m.folder.join(".mios-copied"), "copied\n");
        let mut running = m.hold();
        thread::sleep(Duration::from_secs(1));
        assert!(running.runs());
        // Another machine took over. systemd then restarts this, and the service with it.
        write(&m.folder.join(".mios-writer"), "x870e\n");
        has(&running.ends(1)?, &["CephFS dropped this machine"])
    }),
    ("a service that gave up waiting starts later", || {
        let m = service(true)?;
        m.script(
            "systemctl",
            r#"case "$*" in
    *NRestarts*) cat "$STUB/restarts" ;;
    *RequiredBy*) echo "mios-a.service mios-b.service" ;;
    "is-enabled mios-a.service") echo enabled ;;
    is-enabled*) echo static; exit 1 ;;
esac"#,
        );
        m.write("restarts", "0\n");
        m.bash(&[SHARED_DATA, "resume", "forge"]).ok()?;
        lacks(&m.calls(), &["--no-block"])?;
        m.write("restarts", "1\n");
        m.bash(&[SHARED_DATA, "resume", "forge"]).ok()?;
        has(
            &m.calls(),
            &["systemctl start --no-block mios-forge.service mios-a.service\n"],
        )
    }),
    ("the data of a running service is not copied", || {
        let m = service(false)?;
        let copy = || m.bash(&[SHARED_DATA, "copy", "forge"]);
        for state in ["active\n", "activating\n"] {
            m.write("active", state);
            copy().refused("stop mios-forge.service first")?;
        }
        m.remove("active");
        m.write("requires", "sysinit.target\n");
        copy().refused("two machines could run it")?;
        m.remove("requires");
        let lock = File::create(m.at("staging-forge.lock"))?;
        lock.lock()?;
        // And nothing starts during a copy.
        has(&m.hold().ends(75)?, &["is being copied"])?;
        copy().refused("try again")?;
        assert!(!m.at("staging").exists());
        Ok(())
    }),
    ("service data is copied, and an older copy kept", || {
        if !installed("rsync") {
            return skip("needs rsync");
        }
        let m = service(false)?;
        let copy = |more: &[&str]| m.bash(&[&[SHARED_DATA, "copy", "forge"], more].concat());
        copy(&[]).ok()?;
        // The service does not start on the old folder after it.
        has(&m.hold().ends(75)?, &["was copied to CephFS"])?;
        assert_eq!(m.read("staging/forge/forgejo.db"), "first");
        has(&m.read("staging/forge/.mios-copied"), &["copied from b550"])?;
        assert_eq!(
            names(&m.folder),
            ["forgejo.db"],
            "the old folder is as it was"
        );
        m.write("data/forgejo.db", "second");
        copy(&[]).refused("--replace keeps that copy aside")?;
        copy(&["--replace"]).ok()?;
        assert_eq!(m.read("staging/forge/forgejo.db"), "second");
        let staged = names(&m.at("staging"));
        let aside = staged
            .iter()
            .find(|name| name.starts_with("forge."))
            .unwrap();
        assert_eq!(m.read(&format!("staging/{aside}/forgejo.db")), "first");
        // Another machine's copy.
        m.write("from-x870e/forgejo.db", "third");
        copy(&["--replace", m.at("from-x870e").to_str().unwrap()]).ok()?;
        assert_eq!(m.read("staging/forge/forgejo.db"), "third");
        Ok(())
    }),
    ("three services can keep their data on CephFS", || {
        let folders = setting(&["storage", "shared", "folders"])
            .as_table()
            .unwrap();
        let mut services: Vec<_> = folders.keys().collect();
        services.sort();
        assert_eq!(services, ["forge", "open-webui", "pgvector"]);
        // One declaration: this folder is the database's own data_dir, which the script reads resolved.
        assert_eq!(
            folders["pgvector"].as_str(),
            Some("${MIOS_PGVECTOR_DATA_DIR}")
        );
        let mut m = Machine::new(&[]);
        for (service, folder) in [
            ("pgvector", setting(&["pgvector", "data_dir"])),
            ("forge", &folders["forge"]),
        ] {
            let seen = m.call(SHARED_DATA, &["folder_of", service]).ok()?;
            assert_eq!(seen.trim_end(), folder.as_str().unwrap());
        }
        m.set(&[(
            "storage.shared.folders.pgvector",
            "${MIOS_NO_SUCH_KEY}".into(),
        )]);
        let lost = m.call(SHARED_DATA, &["folder_of", "pgvector"]).done()?;
        assert!(lost.code != 0 && lost.out.is_empty(), "{lost:?}");
        has(&lost.err, &["does not resolve"])?;

        for (name, folder) in folders {
            let unit = setting(&["containers", &format!("mios-{name}")]);
            let lock = format!("mios-shared-data@{name}.service");
            for key in ["Requires", "After"] {
                let units = unit["Unit"][key].as_str().unwrap();
                assert!(
                    units.split(' ').any(|unit| unit == lock),
                    "{name} {key}: {units}"
                );
            }
            let folder = folder.as_str().unwrap().trim_end_matches('}');
            let volumes = unit["Container"]["Volume"].as_array().unwrap();
            let held = |volume: &toml::Value| {
                let rest = volume.as_str().unwrap().strip_prefix(folder);
                rest.is_some_and(|rest| rest.starts_with([':', '}']))
            };
            assert!(volumes.iter().any(held), "{name}: {volumes:?}");
        }

        let holder = setting(&["units", "mios-shared-data@.service", "Service"]);
        let rights = holder["CapabilityBoundingSet"].as_str().unwrap();
        // mount.ceph reads the key in a child that gives up its rights; without CAP_SETPCAP every mount fails.
        has(rights, &["CAP_SYS_ADMIN", "CAP_SETPCAP"])?;
        has(
            holder["ExecStartPost"].as_str().unwrap(),
            &["mios-shared-data resume %i"],
        )?;
        // The migration guard must not touch the old folder when CephFS is down, nor hold the lock after it has run.
        let guard = setting(&["units", "mios-pgvector-major-upgrade.service"]);
        assert_eq!(
            guard["Unit"]["Requires"].as_str(),
            Some("mios-shared-data@pgvector.service")
        );
        assert!(guard["Service"].get("RemainAfterExit").is_none());
        Ok(())
    }),
    ("Forge starts only on its own image and database", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let (data, db) = (root.join("data"), root.join("data/forgejo.db"));
        write(&root.join("patch"), "fixture patch\n");
        write(&db, "fixture database");
        let env = forge_image(root, &root.join("patch"))?;
        admit(&env, &data, "true", Some("shared storage was not copied"))?;
        write(&data.join(".mios-copied"), "fixture\n");
        admit(&env, &data, "true", None)?;

        let receipt = root.join("forge-build.json");
        let good = fs::read_to_string(&receipt)?;
        let built: Value = serde_json::from_str(&good)?;
        assert_eq!(built["stdin_password"], 1);
        for (key, digit) in [("base_digest", "c"), ("builder_digest", "d")] {
            assert_eq!(built[key], format!("sha256:{}", digit.repeat(64)));
        }
        for key in ["stdin_password", "image_digest"] {
            let mut less = built.clone();
            less.as_object_mut().unwrap().remove(key);
            write(&receipt, &less.to_string());
            admit(&env, &data, "true", Some("receipt invalid"))?;
        }
        write(&receipt, &good);

        let podman = root.join("forge-podman");
        let image = fs::read_to_string(&podman)?;
        let patch = built["patch_sha256"].as_str().unwrap();
        write(&podman, &image.replace(patch, &"0".repeat(64)));
        admit(&env, &data, "true", Some("image provenance mismatch"))?;
        write(&podman, &image);
        fs::remove_file(&db)?;
        admit(&env, &data, "true", Some("database is not ready"))?;
        // No empty database, and no writer lock.
        assert_eq!(names(&data), [".mios-copied"]);
        Ok(())
    }),
    ("a Forge backup restores whole or not at all", || {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let at = |name: &str| root.join(name).display().to_string();
        for (name, content) in [
            (
                "source/git/repositories/owner/repo.git/HEAD",
                "ref: refs/heads/main\n",
            ),
            ("source/git/lfs/objects/obj", "lfs fixture"),
            (
                "source-config/app.ini",
                "[repository]\nROOT=/data/git/repositories\n",
            ),
            ("patch", "fixture patch\n"),
        ] {
            write(&root.join(name), content);
        }
        let make_db = "import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); c.execute('create table fixture(value text)'); c.execute(\"insert into fixture values ('ok')\"); c.commit()";
        run("python3")
            .args(["-c", make_db, &at("source/forgejo.db")])
            .ok()?;
        let bin = root.join("bin");
        let findmnt = stand_in(&bin, "findmnt", "#!/bin/sh\necho ext4\n");
        let forge_runs =
            |code: i32| stand_in(&bin, "systemctl", &format!("#!/bin/sh\nexit {code}\n"));
        let systemctl = forge_runs(3);
        let bundle = |action: &str, dirs: &[&str]| {
            let call = r#"source "$1"; SVC=forge; forge_bundle "${@:2}""#;
            run("bash")
                .args(["-c", call, "bash", SHARED_DATA, action])
                .args(dirs.iter().map(|dir| at(dir)))
                .env("MIOS_FINDMNT_BIN", &findmnt)
                .env("MIOS_SYSTEMCTL_BIN", &systemctl)
        };
        bundle("backup", &["source", "source-config", "bundle"]).ok()?;
        forge_runs(0);
        bundle("backup", &["source", "source-config", "second"]).refused("must be inactive")?;
        assert!(!root.join("second").exists());
        forge_runs(3);
        let manifest = root.join("bundle/manifest.json");
        assert_eq!(
            (mode(&root.join("bundle")), mode(&manifest)),
            (0o700, 0o600)
        );
        bundle("verify", &["bundle"]).ok()?;
        bundle("restore", &["bundle", "restored", "restored-config"]).ok()?;
        for file in [
            "/git/repositories/owner/repo.git/HEAD",
            "/git/lfs/objects/obj",
            "-config/app.ini",
        ] {
            assert_eq!(
                fs::read(at("source") + file)?,
                fs::read(at("restored") + file)?,
                "{file}"
            );
        }
        assert!(!root.join("restored/.mios-writer").exists());
        let env = forge_image(root, &root.join("patch"))?;
        admit(&env, &root.join("restored"), "false", None)?;

        let private = |path: &Path, content: &str| {
            write(path, content);
            fs::set_permissions(path, fs::Permissions::from_mode(0o600))
        };
        let refused = |name: &str, why: &str| bundle("verify", &[name]).refused(why);
        write(&root.join("db-only/forgejo.db"), "");
        fs::copy(
            root.join("bundle/database/forgejo.db"),
            root.join("db-only/forgejo.db"),
        )?;
        fs::set_permissions(root.join("db-only"), fs::Permissions::from_mode(0o700))?;
        let only = r#"{"components": {"database": "."}, "sha256": {}}"#;
        private(&root.join("db-only/manifest.json"), only)?;
        refused("db-only", "DB-only or incomplete")?;

        let good = fs::read_to_string(&manifest)?;
        let mut redirected: Value = serde_json::from_str(&good)?;
        redirected["components"]["repositories"] = "../source-config".into();
        private(&manifest, &redirected.to_string())?;
        refused("bundle", "redirected Forge bundle manifest")?;
        private(&manifest, &good)?;
        let object = root.join("bundle/lfs/objects/obj");
        write(&object, "lfs fixture, tampered");
        refused("bundle", "checksum mismatch")?;
        write(&object, "lfs fixture");
        bundle("verify", &["bundle"]).ok()?;
        fs::set_permissions(&manifest, fs::Permissions::from_mode(0o644))?;
        refused("bundle", "manifest permissions are not private")?;

        // Nothing half-made is left beside them.
        assert_eq!(
            names(root),
            [
                "bin",
                "bundle",
                "db-only",
                "forge-build.json",
                "forge-podman",
                "patch",
                "restored",
                "restored-config",
                "source",
                "source-config"
            ]
        );
        Ok(())
    }),
];
