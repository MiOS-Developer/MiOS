// AI-hint: The private image store of the agent apps: admission of its configuration, setup of its session runroot, and the plan to move it to local XFS.
// AI-doc: usr/share/doc/mios/guides/agent-apps.md
use super::{err, field, lower_hex, string, usage, Fail};
use serde_json::{json, Value as Json};
use std::{
    env,
    ffi::{CString, OsString},
    fs::{self, OpenOptions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path, PathBuf},
    process::Command,
};
use toml::Value;

const HEADROOM: u64 = 32 << 30;

/// Runs one program and returns what it printed.
type Programs<'a> = dyn Fn(&str, &[&str]) -> Result<String, String> + 'a;

/// What admission reads of the machine, so that a test can supply its own.
pub(super) struct Host<'a> {
    owner: u32,
    runtime: PathBuf,
    session: Option<OsString>,
    mounted: &'a dyn Fn(&Path) -> Result<Json, String>,
    output: &'a Programs<'a>,
}
impl Host<'static> {
    pub(super) fn real() -> Self {
        let owner = super::uid();
        Self {
            owner,
            runtime: format!("/run/user/{owner}").into(),
            session: env::var_os("XDG_RUNTIME_DIR"),
            mounted: &mounted,
            output: &checked_output,
        }
    }
}

pub(super) fn private_dir(path: &Path, owner: u32, barred: u32) -> Result<fs::Metadata, String> {
    let st = fs::symlink_metadata(path).map_err(err)?;
    if path.canonicalize().map_err(err)? != path
        || !st.is_dir()
        || st.uid() != owner
        || st.mode() & barred != 0
    {
        return Err(format!(
            "{} is not an isolated owner-controlled directory",
            path.display()
        ));
    }
    Ok(st)
}

fn checked_output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new("/usr/bin/timeout")
        .arg("5")
        .arg(program)
        .args(args)
        .output()
        .map_err(err)?;
    if !out.status.success() {
        return Err(format!("storage check failed: {program}"));
    }
    String::from_utf8(out.stdout).map_err(err)
}

fn mounted(path: &Path) -> Result<Json, String> {
    let p = path.to_str().ok_or("invalid storage path")?;
    let columns = "SOURCE,TARGET,FSTYPE,OPTIONS";
    let raw = checked_output(
        "/usr/bin/findmnt",
        &["--json", "-o", columns, "--target", p],
    )?;
    let data: Json = serde_json::from_str(&raw).map_err(err)?;
    data["filesystems"]
        .get(0)
        .cloned()
        .ok_or("missing storage mount".into())
}

fn writable(mount: &Json) -> bool {
    mount["options"]
        .as_str()
        .is_some_and(|s| s.split(',').any(|x| x == "rw"))
}

fn exact_runtime_mount(runtime: &Path, mount: &Json) -> bool {
    mount["target"].as_str() == runtime.to_str() && mount["fstype"] == "tmpfs" && writable(mount)
}

fn local_xfs(base: &Path, mount: &Json, xfs: &str) -> bool {
    mount["target"].as_str() == base.to_str()
        && mount["fstype"] == "xfs"
        && mount["source"]
            .as_str()
            .is_some_and(|s| s.starts_with("/dev/"))
        && writable(mount)
        && xfs.contains("ftype=1")
}

fn store_token(parent: &Path, owner: u32) -> String {
    let digest = super::sha256(parent.to_string_lossy().as_bytes());
    format!("mios-agent-apps-store-{owner}-{}", &digest[..16])
}

fn split_layout(
    parent: &Path,
    graph: &Path,
    runroot: &Path,
    host: &Host,
    [graph_mount, runtime_mount]: [&Json; 2],
    xfs: &str,
) -> Result<(), String> {
    let store = format!(".mios-agent-apps-store-{}", host.owner);
    if parent.file_name().and_then(|n| n.to_str()) != Some(store.as_str())
        || graph != parent.join("graph")
        || runroot != host.runtime.join(store_token(parent, host.owner))
        || !local_xfs(
            parent.parent().ok_or("missing mounted base")?,
            graph_mount,
            xfs,
        )
        || !exact_runtime_mount(&host.runtime, runtime_mount)
    {
        return Err("split store is not exact local XFS + private tmpfs runroot".into());
    }
    Ok(())
}

/// Opens, or on request creates, the one admitted child of the session runtime; true when it was created.
/// An existing directory is never repaired and no parent is ever made.
fn runtime_child(runroot: &Path, initialize: bool, host: &Host) -> Result<bool, String> {
    let runtime = host.runtime.as_path();
    let name = runroot
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    let prefix = format!("mios-agent-apps-store-{}-", host.owner);
    if runroot.parent() != Some(runtime)
        || !name.strip_prefix(&prefix).is_some_and(|x| lower_hex(x, 16))
    {
        return Err("runtime child is outside operator session".into());
    }
    let initial = private_dir(runtime, host.owner, 0o077)?;
    if initial.mode() & 0o7777 != 0o700 || !exact_runtime_mount(runtime, &(host.mounted)(runtime)?)
    {
        return Err("operator runtime is not exact writable private session tmpfs".into());
    }
    let parent = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(runtime)
        .map_err(err)?;
    let actual = parent.metadata().map_err(err)?;
    if (initial.dev(), initial.ino()) != (actual.dev(), actual.ino())
        || actual.uid() != host.owner
        || actual.mode() & 0o7777 != 0o700
    {
        return Err("operator runtime identity changed".into());
    }
    let name = CString::new(name).map_err(err)?;
    let mut created = false;
    if initialize {
        // Only the exact deterministic child has already passed the split-layout
        // and persistent graph gates. Never create parents or modify existing modes.
        // SAFETY: the name is NUL-terminated and the parent descriptor is open.
        created = unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } == 0;
        let error = std::io::Error::last_os_error();
        if !created && error.kind() != std::io::ErrorKind::AlreadyExists {
            return Err(err(error));
        }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: the name is NUL-terminated and the parent descriptor is open.
    let raw = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if raw < 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::NotFound {
            return Err("private session runroot is absent; initialize the configured runtime before dock inspection".into());
        }
        return Err(err(error));
    }
    // SAFETY: openat returned this descriptor and nothing else owns it.
    let child = unsafe { fs::File::from_raw_fd(raw) };
    let st = child.metadata().map_err(err)?;
    let by_path = private_dir(runroot, host.owner, 0o077)?;
    if !st.is_dir()
        || st.uid() != host.owner
        || st.mode() & 0o7777 != 0o700
        || st.dev() != actual.dev()
        || (st.dev(), st.ino()) != (by_path.dev(), by_path.ino())
        || !exact_runtime_mount(runtime, &(host.mounted)(runroot)?)
    {
        return Err("runtime child is not exact owner-private session directory".into());
    }
    Ok(created)
}

fn split_store(
    parent: &Path,
    graph: &Path,
    runroot: &Path,
    initialize: bool,
    host: &Host,
) -> Result<bool, String> {
    let base = parent
        .parent()
        .and_then(Path::to_str)
        .ok_or("missing mounted XFS base")?;
    if host.session.as_deref() != Some(host.runtime.as_os_str()) {
        return Err("canonical operator graphical session runtime required".into());
    }
    private_dir(&host.runtime, host.owner, 0o077)?;
    let mounts = [(host.mounted)(graph)?, (host.mounted)(&host.runtime)?];
    let xfs = (host.output)("/usr/bin/xfs_info", &[base])?;
    split_layout(parent, graph, runroot, host, [&mounts[0], &mounts[1]], &xfs)?;
    // Require the normal graphroot SELinux equivalence before touching the
    // tmpfs child, rather than changing policy, access or labels.
    let home =
        PathBuf::from(env::var("HOME").map_err(err)?).join(".local/share/containers/storage");
    let graph = graph.to_str().ok_or("invalid graph path")?;
    let label = |path: &str| -> Result<Option<String>, String> {
        let whole = (host.output)("/usr/bin/matchpathcon", &["-n", path])?;
        let kind = whole.trim().split(':').nth(2).map(str::to_owned);
        Ok(kind.filter(|x| !x.is_empty()))
    };
    let expected = label(home.to_str().ok_or("invalid default storage")?)?;
    if expected.is_none() || label(graph)? != expected {
        return Err("missing normal rootless graph SELinux equivalence".into());
    }
    (host.output)("/usr/bin/matchpathcon", &["-V", graph])?;
    runtime_child(runroot, initialize, host)
}

#[derive(Debug)]
pub(super) struct Admitted {
    pub(super) path: PathBuf,
    runroot: PathBuf,
    created: bool,
}

/// Validates a private store. Only `initialize`, an explicit request of the operator, may create its session runroot.
pub(super) fn admit(path: &Path, initialize: bool, host: &Host) -> Result<Admitted, String> {
    let st = fs::symlink_metadata(path).map_err(err)?;
    if !st.is_file()
        || st.uid() != host.owner
        || st.mode() & 0o022 != 0
        || path.canonicalize().map_err(err)? != path
    {
        return Err("invalid private storage config".into());
    }
    let dir = path.parent().ok_or("storage parent absent")?;
    private_dir(dir, host.owner, 0o077)?;
    let cfg: Value = toml::from_str(&fs::read_to_string(path).map_err(err)?).map_err(err)?;
    let storage = field(&cfg, "storage")?;
    let graph = PathBuf::from(string(storage, "graphroot")?);
    let runroot = PathBuf::from(string(storage, "runroot")?);
    private_dir(&graph, host.owner, 0o077)?;
    if !graph.starts_with(dir) {
        return Err("graphroot is outside own private store".into());
    }
    let created = if runroot.starts_with(dir) {
        // Never recreate legacy contained stores or their persistent directories.
        private_dir(&runroot, host.owner, 0o077)?;
        false
    } else {
        if string(storage, "driver")? != "overlay" {
            return Err("split store requires overlay".into());
        }
        split_store(dir, &graph, &runroot, initialize, host)?
    };
    Ok(Admitted {
        path: path.into(),
        runroot,
        created,
    })
}

pub(super) fn initialize_runtime(path: &Path, host: &Host) -> Result<Json, String> {
    let store = admit(path, true, host)?;
    Ok(
        json!({"storage_config":store.path,"runroot":store.runroot,"created":store.created,
        "activation":false,"copy_started":false}),
    )
}

/// The store to move and the evidence about its destination.
struct Move<'a> {
    base: &'a Path,
    source_config: &'a Path,
    source: &'a Value,
    mount: &'a Json,
    xfs: &'a str,
    runtime: &'a Path,
    owner: u32,
    image_id: &'a str,
    image_digest: &'a str,
    free_bytes: u64,
}

/// Describes the local copy of the image store to `base`. It creates and copies nothing.
fn relocation(m: &Move) -> Result<Json, String> {
    let canonical = |path: &Path| {
        path.is_absolute()
            && !path.components().any(|c| c == Component::ParentDir)
            && path.to_str().is_some_and(|s| {
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
            })
    };
    let owner = m.owner;
    if ![m.base, m.source_config, m.runtime]
        .iter()
        .all(|p| canonical(p))
    {
        return Err("noncanonical store path".into());
    }
    let id = m
        .image_id
        .strip_prefix("sha256:")
        .filter(|_| super::image_ok(m.image_id) && super::image_ok(m.image_digest))
        .ok_or("immutable image ID and manifest digest required")?;
    if !local_xfs(m.base, m.mount, m.xfs) {
        return Err(
            "destination must be a distinct mounted local writable XFS with ftype=1".into(),
        );
    }
    if m.free_bytes < HEADROOM {
        return Err("insufficient destination headroom for verified image relocation".into());
    }
    if m.runtime != Path::new(&format!("/run/user/{owner}")) {
        return Err("invalid canonical operator runtime".into());
    }
    if string(m.source, "driver")? != "overlay" {
        return Err("unsupported existing image store driver".into());
    }
    let private = m
        .source_config
        .parent()
        .ok_or("source store parent absent")?;
    let source = [string(m.source, "graphroot")?, string(m.source, "runroot")?];
    if !source
        .iter()
        .all(|p| canonical(Path::new(p)) && Path::new(p).starts_with(private))
    {
        return Err("source store outside private config parent".into());
    }
    let target = m.base.join(format!(".mios-agent-apps-store-{owner}"));
    let graph = target.join("graph");
    let runroot = m.runtime.join(store_token(&target, owner));
    // Local, explicit and immutable: no registry, no implicit default store, no credentials.
    let from = format!(
        "containers-storage:[overlay@{}+{}]{id}",
        source[0], source[1]
    );
    let to = format!(
        "containers-storage:[overlay@{}+{}]localhost/mios-agent-apps:relocated-{}",
        graph.display(),
        runroot.display(),
        &id[..16]
    );
    Ok(
        json!({"schema_version":1,"activation":false,"copy_started":false,
        "source_config":m.source_config,"message":"plan only, no directories created",
        "source_image_id":m.image_id,"source_manifest_digest":m.image_digest,
        "destination":{"filesystem":"local-xfs","source":m.mount["source"],"store":target,
            "config":target.join("storage.conf"),"graphroot":graph,"runroot":runroot,
            "owner":owner,"mode":"0700","free_bytes":m.free_bytes},
        "steps":["both voters ready and sustained low pressure; no active private canaries",
            "prove destination rootless isolated overlay canary and normal SELinux rootless graph labeling",
            "materialize private config and empty graph; initialize only its deterministic session runroot",
            "verify source manifest; copy directly local-to-local preserving digest",
            "verify destination exact image ID, manifest digest, recipe, membership and installed package receipts",
            "verify destination default uid map, byte/frame sandbox proof, no remap",
            "explicitly authorize atomic local catalog/storage reference switch; retain old store for rollback"],
        "copy_argv":["skopeo","copy","--preserve-digests",from,to],
        "warning":"if digest preservation or SELinux/UID proof fails, stop; never fall back to mutable tag or chown image layers"}),
    )
}

fn free_bytes(path: &Path) -> Result<u64, String> {
    let name = CString::new(path.as_os_str().as_encoded_bytes()).map_err(err)?;
    // SAFETY: an all-zero statvfs is a valid value to be filled in.
    let mut fs: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is NUL-terminated and `fs` outlives the call.
    if unsafe { libc::statvfs(name.as_ptr(), &mut fs) } != 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    #[allow(clippy::unnecessary_cast)] // The field types differ between C libraries.
    Ok(fs.f_bavail as u64 * fs.f_frsize as u64)
}

pub(super) fn plan_move(
    base: &Path,
    config: &Path,
    image_id: &str,
    image_digest: &str,
) -> Result<Json, Fail> {
    let owner = super::OWNER;
    private_dir(base, owner, 0o022)?;
    private_dir(
        config.parent().ok_or("source store parent absent")?,
        owner,
        0o077,
    )?;
    let st = fs::symlink_metadata(config).map_err(err)?;
    if config.canonicalize().map_err(err)? != config
        || !st.is_file()
        || st.uid() != owner
        || st.mode() & 0o022 != 0
    {
        return Err(usage("invalid private source configuration"));
    }
    let cfg: Value = toml::from_str(&fs::read_to_string(config).map_err(err)?).map_err(err)?;
    let source = field(&cfg, "storage")?;
    for key in ["graphroot", "runroot"] {
        private_dir(Path::new(string(source, key)?), owner, 0o077)?;
    }
    let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is unset")?);
    let mount = mounted(base)?;
    let xfs = checked_output(
        "/usr/bin/xfs_info",
        &[base.to_str().ok_or("invalid base path")?],
    )?;
    private_dir(&runtime, owner, 0o077)?;
    if !exact_runtime_mount(&runtime, &mounted(&runtime)?) {
        return Err(usage(
            "operator runroot must remain exact writable session tmpfs",
        ));
    }
    let plan = relocation(&Move {
        base,
        source_config: config,
        source,
        mount: &mount,
        xfs: &xfs,
        runtime: &runtime,
        owner,
        image_id,
        image_digest,
        free_bytes: free_bytes(base)?,
    })?;
    for key in ["store", "runroot"] {
        let path = plan["destination"][key].as_str().unwrap_or_default();
        if fs::symlink_metadata(path).is_ok() {
            return Err(usage(
                "destination not empty/new; refuse automatic overwrite",
            ));
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        os::unix::fs::{chown, symlink, PermissionsExt},
    };

    fn private_temp() -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap();
        chmod(&path, 0o700);
        (temp, path)
    }
    fn chmod(path: &Path, mode: u32) {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }
    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().mode() & 0o7777
    }
    fn mount(target: &Path, fstype: &str, options: &str) -> Json {
        json!({"source":"/dev/md127","target":target,"fstype":fstype,"options":options})
    }
    fn host<'a>(
        owner: u32,
        runtime: &Path,
        mounted: &'a dyn Fn(&Path) -> Result<Json, String>,
    ) -> Host<'a> {
        Host {
            owner,
            runtime: runtime.into(),
            session: Some(runtime.into()),
            mounted,
            output: &|_, _| panic!("no program is needed here"),
        }
    }

    #[test]
    fn a_move_is_only_planned_and_only_to_a_local_writable_xfs() {
        let source: Value = toml::from_str(
            "driver = \"overlay\"\ngraphroot = \"/home/o/private/graph\"\nrunroot = \"/home/o/private/run\"",
        )
        .unwrap();
        let foreign: Value = toml::from_str(
            "driver = \"overlay\"\ngraphroot = \"/var/lib/containers/storage\"\nrunroot = \"/home/o/private/run\"",
        )
        .unwrap();
        let base = Path::new("/srv/VAULT-0");
        let (id, digest) = (
            format!("sha256:{}", "a".repeat(64)),
            format!("sha256:{}", "b".repeat(64)),
        );
        let good = mount(base, "xfs", "rw,nosuid,nodev");
        let good = || Move {
            base,
            source_config: Path::new("/home/o/private/storage.conf"),
            source: &source,
            mount: &good,
            xfs: "ftype=1",
            runtime: Path::new("/run/user/1000"),
            owner: 1000,
            image_id: &id,
            image_digest: &digest,
            free_bytes: 64 << 30,
        };
        let plan = relocation(&good()).unwrap();
        assert_eq!(
            (&plan["activation"], &plan["copy_started"]),
            (&json!(false), &json!(false))
        );
        let to = &plan["destination"];
        let store = Path::new("/srv/VAULT-0/.mios-agent-apps-store-1000");
        assert_eq!(to["graphroot"], json!(store.join("graph")));
        let runroot = Path::new("/run/user/1000").join(store_token(store, 1000));
        assert_eq!(to["runroot"], json!(runroot));
        assert!(runroot.ends_with("mios-agent-apps-store-1000-e591550ba8814501"));
        let argv = plan["copy_argv"].to_string();
        assert!(argv.contains("--preserve-digests") && !argv.contains("docker://"));

        let host = host(1000, Path::new("/run/user/1000"), &|_| {
            Err("not asked".into())
        });
        let mut remote = mount(base, "xfs", "rw");
        remote["source"] = json!("//server/share");
        for wrong in [
            mount(base, "cifs", "rw"),
            remote,
            mount(Path::new("/"), "xfs", "rw"),
            mount(base, "xfs", "ro"),
        ] {
            let bad = Move {
                mount: &wrong,
                ..good()
            };
            let why = relocation(&bad).unwrap_err();
            assert!(
                why.starts_with("destination must be a distinct mounted"),
                "{wrong}: {why}"
            );
            let session = mount(&host.runtime, "tmpfs", "rw");
            let mounts = [&wrong, &session];
            let graph = store.join("graph");
            assert!(split_layout(store, &graph, &runroot, &host, mounts, "ftype=1").is_err());
        }
        for (bad, why) in [
            (
                Move {
                    xfs: "ftype=0",
                    ..good()
                },
                "destination must be",
            ),
            (
                Move {
                    image_id: "latest",
                    ..good()
                },
                "immutable image ID",
            ),
            (
                Move {
                    image_digest: "sha256:123",
                    ..good()
                },
                "immutable image ID",
            ),
            (
                Move {
                    free_bytes: 1,
                    ..good()
                },
                "insufficient destination",
            ),
            (
                Move {
                    runtime: Path::new("/tmp"),
                    ..good()
                },
                "invalid canonical operator",
            ),
            (
                Move {
                    base: Path::new("/srv/../x"),
                    ..good()
                },
                "noncanonical",
            ),
            (
                Move {
                    source: &foreign,
                    ..good()
                },
                "source store outside",
            ),
        ] {
            let got = relocation(&bad).unwrap_err();
            assert!(got.starts_with(why), "{why}: {got}");
        }

        let (xfs, session) = (good().mount, mount(&host.runtime, "tmpfs", "rw,nosuid"));
        let layout = |runroot: &Path, runtime: &Json, info: &str| {
            let graph = store.join("graph");
            split_layout(store, &graph, runroot, &host, [xfs, runtime], info).is_ok()
        };
        assert!(layout(&runroot, &session, "ftype=1"));
        assert!(!layout(
            Path::new("/run/user/1000/other"),
            &session,
            "ftype=1"
        ));
        assert!(!layout(&runroot, &session, "ftype=0"));
        for (target, fstype, options) in [
            ("/run/user/1000", "xfs", "rw"),
            ("/run", "tmpfs", "rw"),
            ("/run/user/1000", "tmpfs", "ro"),
        ] {
            let wrong = mount(Path::new(target), fstype, options);
            assert!(!layout(&runroot, &wrong, "ftype=1"), "{wrong}");
        }
    }

    #[test]
    fn a_session_runroot_is_made_only_on_request_and_never_repaired() {
        let (_temp, runtime) = private_temp();
        let me = super::super::uid();
        let held = RefCell::new(mount(&runtime, "tmpfs", "rw,nosuid,nodev"));
        let mounted = |_: &Path| Ok(held.borrow().clone());
        let host_of = |owner| host(owner, &runtime, &mounted);
        let host = host_of(me);
        let named =
            |owner| runtime.join(format!("mios-agent-apps-store-{owner}-{}", "a".repeat(16)));
        let child = named(me);

        let why = runtime_child(&child, false, &host).unwrap_err();
        assert!(why.contains("absent") && !child.exists(), "{why}");
        // Wrong owner, wrong mount, wrong place: nothing is created.
        assert!(runtime_child(&named(me + 1), true, &host_of(me + 1)).is_err());
        for (target, fstype, options) in [
            (runtime.as_path(), "xfs", "rw"),
            (Path::new("/unrelated"), "tmpfs", "rw"),
            (runtime.as_path(), "tmpfs", "ro"),
        ] {
            let good = held.replace(mount(target, fstype, options));
            assert!(
                runtime_child(&child, true, &host).is_err(),
                "{fstype} {options}"
            );
            held.replace(good);
        }
        let outside = runtime.parent().unwrap().join(child.file_name().unwrap());
        for path in [runtime.join("other"), outside, named(me + 1)] {
            assert!(runtime_child(&path, true, &host).is_err());
            assert!(!path.exists(), "{path:?}");
        }
        chmod(&runtime, 0o755);
        assert!(runtime_child(&child, true, &host).is_err());
        chmod(&runtime, 0o700);
        assert!(!child.exists());

        // A link or an open directory in its place stays as it is.
        let other = runtime.join("other");
        fs::create_dir(&other).unwrap();
        chmod(&other, 0o700);
        symlink(&other, &child).unwrap();
        for initialize in [false, true] {
            assert!(runtime_child(&child, initialize, &host).is_err());
        }
        assert!(child.is_symlink());
        fs::remove_file(&child).unwrap();
        fs::create_dir(&child).unwrap();
        chmod(&child, 0o755);
        assert!(runtime_child(&child, true, &host).is_err());
        assert_eq!(mode(&child), 0o755);
        fs::remove_dir(&child).unwrap();

        assert_eq!(runtime_child(&child, true, &host), Ok(true));
        let made = fs::metadata(&child).unwrap();
        assert_eq!((made.uid(), mode(&child)), (me, 0o700));
        fs::write(child.join("marker"), "keep").unwrap();
        assert_eq!(runtime_child(&child, true, &host), Ok(false));
        assert_eq!(runtime_child(&child, false, &host), Ok(false));
        assert_eq!(fs::metadata(&child).unwrap().ino(), made.ino());
        assert_eq!(fs::read_to_string(child.join("marker")).unwrap(), "keep");

        // Its own mount over the child, or a child of somebody else.
        let split = |path: &Path| Ok(mount(path, "tmpfs", "rw"));
        assert!(runtime_child(&child, true, &super::tests::host(me, &runtime, &split)).is_err());
        if me == 0 {
            chown(&child, Some(1), None).unwrap();
            assert!(runtime_child(&child, true, &host).is_err());
            assert_eq!(fs::metadata(&child).unwrap().uid(), 1);
        }
    }

    #[test]
    fn a_store_is_proven_before_its_runroot_is_made() {
        let (_temp, base) = private_temp();
        let me = super::super::uid();
        let dir = |path: PathBuf| {
            fs::create_dir(&path).unwrap();
            chmod(&path, 0o700);
            path
        };
        let runtime = dir(base.join("runtime"));
        let parent = dir(base.join(format!(".mios-agent-apps-store-{me}")));
        let graph = dir(parent.join("graph"));
        let runroot = runtime.join(store_token(&parent, me));
        let config = parent.join("storage.conf");
        let write = |driver: &str, graph: &Path, runroot: &Path| {
            let text = format!(
                "[storage]\ndriver = \"{driver}\"\ngraphroot = {graph:?}\nrunroot = {runroot:?}\n"
            );
            fs::write(&config, text).unwrap();
            chmod(&config, 0o600);
        };
        write("overlay", &graph, &runroot);
        let (fstype, label) = (RefCell::new("cifs"), RefCell::new("user_home_t"));
        let mounted = |path: &Path| match path.starts_with(&runtime) {
            true => Ok(mount(&runtime, "tmpfs", "rw")),
            false => Ok(mount(&base, &fstype.borrow(), "rw")),
        };
        let output = |program: &str, args: &[&str]| {
            assert!(!runroot.exists(), "made before it was proven");
            Ok(match (program, args) {
                ("/usr/bin/xfs_info", [_]) => "naming =version 2 ftype=1".into(),
                (_, ["-n", path]) if Path::new(path) == graph => {
                    format!("system_u:object_r:{}:s0\n", label.borrow())
                }
                (_, ["-n", _]) => "system_u:object_r:container_file_t:s0\n".to_string(),
                (_, ["-V", _]) => String::new(),
                other => panic!("{other:?}"),
            })
        };
        let mut host = host(me, &runtime, &mounted);
        host.output = &output;
        let refused = |why: &str, host: &Host| {
            let got = initialize_runtime(&config, host).unwrap_err();
            assert!(got.contains(why) && !runroot.exists(), "{why}: {got}");
        };
        refused("local XFS", &host);
        fstype.replace("xfs");
        refused("SELinux", &host);
        label.replace("container_file_t");
        let session = host.session.take();
        refused("graphical session runtime", &host);
        host.session = session;
        write("vfs", &graph, &runroot);
        refused("overlay", &host);
        write("overlay", &runtime, &runroot);
        refused("outside own private store", &host);
        write("overlay", &graph, &runroot);
        chmod(&config, 0o666);
        refused("invalid private storage config", &host);
        chmod(&config, 0o600);
        assert!(admit(&config, false, &host).unwrap_err().contains("absent"));

        let made = initialize_runtime(&config, &host).unwrap();
        assert_eq!(
            made,
            json!({"storage_config":config,"runroot":runroot,"created":true,"activation":false,
                "copy_started":false})
        );
        host.output = &|program, _| {
            Ok(match program {
                "/usr/bin/xfs_info" => "ftype=1".into(),
                _ => "u:r:container_file_t:s0".into(),
            })
        };
        assert!(!admit(&config, true, &host).unwrap().created);
        assert_eq!(admit(&config, false, &host).unwrap().path, config);

        // An older store that holds its own runroot is admitted as it is and never made again.
        let inside = parent.join("run");
        write("overlay", &graph, &inside);
        assert!(admit(&config, true, &host).is_err() && !inside.exists());
        dir(inside);
        assert!(!admit(&config, true, &host).unwrap().created);
    }
}
