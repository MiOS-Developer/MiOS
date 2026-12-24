// AI-hint: Builds the MiOS-Xbox image: runs every stage in order under the build lock and a memory limit, refuses a host or SSOT that cannot finish, and removes the worker VM whatever happens.
// AI-related: usr/libexec/mios/win/xbox/build.py, usr/share/mios/mios.toml, usr/share/mios/windows/build/New-MiOSXboxImage.ps1, usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1
use super::{
    accounts::operator_home,
    base::{self, sha256_file, write_atomic},
    capture, conform, coverage,
    fetch::fetch_all,
    identity::check_oem_logo_projection,
    image::{hive_keys, pick_index, wim_extract},
    manifest::{resolve_all, write_manifest},
    observe::{parse_reg_text, Observations},
    resolve::{load_config, Curl, Http, MANIFEST_NAME},
    setup_script::service_binpath,
    spec::{guest_projection, render},
    stage::render_payload,
    value::Value,
    worker::{self, Host, ThisHost, WorkerConfig, WorkerError},
    wt::write_public,
};
use crate::dict;
use mios_runtime::support::{self, Outcome};
use std::{
    cell::OnceCell,
    env,
    ffi::CString,
    fmt,
    fs::{self, DirBuilder, OpenOptions, Permissions},
    io::{self, ErrorKind, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    panic::{catch_unwind, resume_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

pub const TOOLS: &[mios_runtime::Tool] = &[(NAME, main)];

const NAME: &str = "build.py";
const IMAGE: &str = "mios-xbox";
/// Set for the process that already holds the build lock and runs in the memory-limited scope.
const SCOPED_ENV: &str = "XBOX_BUILD_SCOPED";
/// Below the tree root.
const WINDOWS_BUILD_DIR: &str = "usr/share/mios/windows/build";
const ISO_TIMEOUT: Duration = Duration::from_secs(3600);
const GIB: u64 = 1 << 30;

/// A stage or guard refused the build. The text names the stage and the key or artefact, never a secret.
#[derive(Debug)]
struct BuildError(String);

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for BuildError {}

fn refuse<T>(why: impl Into<String>) -> Outcome<T> {
    Err(BuildError(why.into()).into())
}

/// An error at `path`, which the system's own message does not name.
fn at(path: &Path) -> impl Fn(io::Error) -> Box<dyn std::error::Error + Send + Sync> + '_ {
    move |e| format!("{}: {e}", path.display()).into()
}

fn read_json(path: &Path) -> Outcome<Value> {
    let text = fs::read_to_string(path).map_err(at(path))?;
    Value::parse_json(&text).map_err(|e| format!("{}: {e}", path.display()).into())
}

fn json_text(value: &Value) -> String {
    value.json().pretty(2, true, true) + "\n"
}

fn write_json(path: &Path, value: &Value) -> Outcome<()> {
    write_public(path, &json_text(value)).map_err(at(path))
}

/// The content only: the copy must not take over a read-only mode.
fn copy(from: &Path, to: &Path) -> Outcome<()> {
    fs::write(to, fs::read(from).map_err(at(from))?).map_err(at(to))
}

fn remove_tree(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// A directory in `dir` that only its owner can enter, whatever the umask, and that goes away with the value.
fn private_scratch(prefix: &str, dir: &Path) -> Outcome<tempfile::TempDir> {
    let mut scratch = tempfile::Builder::new();
    let owner = Permissions::from_mode(0o700);
    let made = scratch.prefix(prefix).permissions(owner).tempdir_in(dir);
    made.map_err(at(dir))
}

/// `src` below `dst`, hard-linked where the filesystem allows it. A symlink is refused.
fn link_tree(src: &Path, dst: &Path) -> Outcome<()> {
    let mut private = DirBuilder::new();
    private.mode(0o700).recursive(true);
    private.create(dst).map_err(at(dst))?;
    for entry in fs::read_dir(src).map_err(at(src))? {
        let entry = entry.map_err(at(src))?;
        let (from, to) = (entry.path(), dst.join(entry.file_name()));
        let kind = entry.file_type().map_err(at(&from))?;
        if kind.is_symlink() {
            let from = from.display();
            return refuse(format!("job staging: {from} is a symlink (refused)"));
        }
        if kind.is_dir() {
            link_tree(&from, &to)?;
        } else if fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to).map_err(at(&from))?;
        }
    }
    Ok(())
}

fn is_root() -> bool {
    // SAFETY: geteuid takes nothing and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

/// The layer files, lowest precedence first. Under sudo the user layer is the invoking operator's, not root's.
fn build_layers() -> Vec<PathBuf> {
    let set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
    if is_root() && set("SUDO_USER") && !set("MIOS_USER_TOML") {
        let own = operator_home().join(".config/mios");
        env::set_var("MIOS_USER_TOML", own.join("mios.toml"));
        if env::var_os("MIOS_USER_TOML_D").is_none() {
            env::set_var("MIOS_USER_TOML_D", own.join("mios.d"));
        }
    }
    base::layer_paths()
}

// ---- admission ----

fn free_bytes(path: &Path) -> io::Result<u64> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: `path` ends in NUL, and `st` is plain integers that statvfs fills.
    let st = unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(path.as_ptr(), &mut st) != 0 {
            return Err(io::Error::last_os_error());
        }
        st
    };
    Ok(st.f_bavail.saturating_mul(st.f_frsize))
}

fn holds(free_bytes: u64, gib: u64) -> bool {
    u128::from(free_bytes) >= u128::from(gib) * u128::from(GIB)
}

/// The room on the filesystems of the two build roots. Only what exists is looked at: this must not create the roots.
fn storage_capacity(build: &Value) -> Outcome<Value> {
    let required = build["exchange_disk_gib"].as_int();
    let required = required.and_then(|gib| u64::try_from(gib).ok());
    let Some(required) = required.filter(|gib| *gib > 0) else {
        return refuse("[storage] windows.xbox.build.exchange_disk_gib must be a positive integer");
    };
    let (mut roots, mut blockers) = (Vec::new(), Vec::new());
    for key in ["work_root", "artifact_root"] {
        let asked = build[key].text();
        if asked.trim().is_empty() {
            return refuse(format!(
                "[storage] windows.xbox.build.{key} must be a nonempty path"
            ));
        }
        let path = std::path::absolute(asked)?;
        let mut ancestor = path.as_path();
        let entry = loop {
            match (fs::metadata(ancestor), ancestor.parent()) {
                (Err(e), Some(up)) if e.kind() == ErrorKind::NotFound => ancestor = up,
                (entry, _) => break entry,
            }
        };
        let room = entry.and_then(|entry| match entry.is_dir() {
            true => Ok((entry.dev(), free_bytes(ancestor)?)),
            false => Err(io::Error::other("not a directory")),
        });
        let (path, ancestor) = (path.display().to_string(), ancestor.display().to_string());
        let row = match room {
            Ok((device, free)) => {
                let enough = holds(free, required);
                if !enough {
                    blockers.push(format!(
                        "storage {key} {path}: {} GiB free on {ancestor} < {required} GiB required by windows.xbox.build.exchange_disk_gib",
                        free / GIB
                    ));
                }
                dict! {
                    "path" => path, "existing_ancestor" => ancestor, "sufficient" => enough,
                    "filesystem_device" => device as i64, "free_bytes" => free as i64,
                    "free_gib" => tenths(free as f64 / GIB as f64),
                }
            }
            Err(e) => {
                blockers.push(format!(
                    "storage {key} {path}: cannot inspect {ancestor}: {e}"
                ));
                dict! {
                    "path" => path, "existing_ancestor" => ancestor, "sufficient" => false,
                    "error" => e.to_string(),
                }
            }
        };
        roots.push((key, row));
    }
    Ok(dict! {
        "required_gib" => required as i64,
        "roots" => roots.into_iter().collect::<Value>(),
        "blockers" => blockers,
    })
}

/// Rounded to one decimal.
fn tenths(value: f64) -> f64 {
    format!("{value:.1}").parse().unwrap_or(value)
}

fn require_storage(build: &Value) -> Outcome<()> {
    let capacity = storage_capacity(build)?;
    let blockers = capacity["blockers"].rows().iter().map(Value::text);
    let blockers: Vec<_> = blockers.collect();
    if !blockers.is_empty() {
        return refuse(format!("[preflight] {}", blockers.join("; ")));
    }
    Ok(())
}

/// The tracked logo projection is the tree's own, whatever the operator's layers say.
fn oem_logo_problems(tree: &Path) -> Vec<String> {
    let bad = check_oem_logo_projection(tree).unwrap_or_else(|e| vec![e.to_string()]);
    let named = bad.iter().map(|why| format!("oem logo projection: {why}"));
    named.collect()
}

/// Every key of the image must be rendered or declared, and the logo projection current.
fn admit(merged: &Value, layers: &[PathBuf], tree: &Path) -> Outcome<()> {
    let (_, bad) = coverage::check(merged, layers, tree, Some(IMAGE))?;
    if !bad.is_empty() {
        return refuse(format!("[preflight] spec coverage: {}", bad.join("; ")));
    }
    let bad = oem_logo_problems(tree);
    if !bad.is_empty() {
        return refuse(format!("[preflight] {}", bad.join("; ")));
    }
    Ok(())
}

/// Before any stage writes or downloads: this process must be able to drive the worker. A refusal costs seconds here
/// instead of the whole staging.
fn host_preflight(command: &str, doc: &Value, host: &dyn Host) -> Outcome<()> {
    let build = &doc["spec"]["build"];
    require_storage(build)?;
    if command == "gate" {
        return Ok(()); // the offline gates need no VM
    }
    let root = Path::new(build["work_root"].text());
    WorkerConfig::from_spec(doc, root.join("mios-xbox-access-probe"))
        .and_then(|cfg| host.qemu_access(&cfg, true))
        .and_then(|()| worker::virsh_file_access(root, host))
        .or_else(|e| refuse(format!("[preflight] {e}")))
}

// ---- plan ----

fn on_path(program: &str) -> bool {
    let runs = |path: PathBuf| {
        fs::metadata(path).is_ok_and(|st| st.is_file() && st.permissions().mode() & 0o111 != 0)
    };
    env::var_os("PATH").is_some_and(|path| env::split_paths(&path).any(|d| runs(d.join(program))))
}

fn presence(path: &str) -> &'static str {
    match fs::metadata(path) {
        Ok(st) if st.is_file() => "present",
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            "unreadable (root-only; run plan with sudo)"
        }
        _ => "missing",
    }
}

fn sorted_keys(table: &Value) -> Vec<&str> {
    let mut keys: Vec<_> = table.as_dict().into_iter().flat_map(|t| t.keys()).collect();
    keys.sort_unstable();
    keys
}

/// Everything that can be checked without writing or downloading.
fn plan(layers: &[PathBuf], tree: &Path, host: &dyn Host) -> Outcome<Value> {
    const FILES: [&str; 4] = [
        "usr/share/mios/windows/build/New-MiOSXboxImage.ps1",
        "usr/share/mios/windows/build/MiOS-Xbox-Worker.ps1",
        "usr/share/mios/windows/build/MiOS-Xbox.Provision.ps1",
        "usr/share/mios/windows/mios-looking-glass-idd.ps1",
    ];
    // pwsh: the gates run the shipped guest script's own spec reader.
    const HOST_TOOLS: &str =
        "wimlib-imagex perl hivexregedit 7z rpm2cpio cpio qemu-img virsh guestfish pwsh";
    let named = |e| BuildError(format!("[plan] {e}"));
    let merged = base::load_merged(Some(layers))?;
    let doc = render(&merged, layers, tree, &operator_home(), None).map_err(named)?;
    let cfg = load_config(&merged, IMAGE).map_err(|e| named(e.into()))?;
    for (name, account) in doc["users"].as_dict().into_iter().flat_map(|u| u.items()) {
        let Some(password) = account.get("password").map(Value::to_string) else {
            continue;
        };
        let why = match password.trim().to_lowercase().as_str() {
            "" => "empty credential",
            "mios" => "equals vendor default 'mios' (refused)",
            _ => continue,
        };
        return refuse(format!("[plan] users.{name}.password: {why}"));
    }
    let x = &doc["spec"];
    let (coverage, bad) = coverage::check(&merged, layers, tree, Some(IMAGE))?;
    let bad = bad.iter().map(|why| format!("spec coverage: {why}"));
    let mut problems: Vec<_> = bad.chain(oem_logo_problems(tree)).collect();
    let is_file = |rel: &str| tree.join(rel).is_file();
    let shipped = x["components"]["ship"].rows();
    for component in shipped {
        let (name, source) = (&component["name"], component["source"].text());
        if component["kind"].text() != "native" && !is_file(source) {
            problems.push(format!("component {name}: {source} missing"));
        }
    }
    let files = [x["drivers"]["gpu_step"].text()].into_iter().chain(FILES);
    problems.extend(
        files
            .filter(|f| !is_file(f))
            .map(|f| format!("{f} missing")),
    );
    let html = doc["resolved"]["wallpaper.html_ref"].text();
    if !is_file(html.trim_start_matches('/')) {
        problems.push(format!("windows.xbox.wallpaper.html_ref: {html} missing"));
    }
    let services = sorted_keys(&x["services"]);
    let bad = services
        .iter()
        .filter_map(|name| service_binpath(&doc, name, tree).err());
    problems.extend(bad.map(|e| e.to_string()));
    let families: Vec<_> = sorted_keys(&x["start"]["layout_assets"])
        .into_iter()
        .map(|family| (family, capture::check_assets(&doc, family, tree)))
        .collect();
    let tools: Vec<_> = HOST_TOOLS.split(' ').map(|t| (t, on_path(t))).collect();
    let missing = tools.iter().filter(|tool| !tool.1);
    problems.extend(missing.map(|tool| format!("host tool {} missing", tool.0)));

    let own = &x["vm"]["worker"];
    let domains = [&x["vm"]["name"], &own["overlay_of"], &own["name"]]
        .map(|name| (name.text(), worker::domstate(name.text(), host)));
    let memory = host.mem_available_gib().ok().map(tenths);
    let whole = |value: &Value| value.as_int().unwrap_or_default();
    let need = whole(&own["memory_gib"]) + whole(&x["build"]["memory_headroom_gib"]);
    let mut blockers = Vec::new();
    if families.iter().all(|family| family.1.is_some()) {
        blockers.push(
            "no Start layout family is captured yet: the build captures it on the worker first"
                .to_owned(),
        );
    }
    for (name, state) in &domains[..2] {
        let state = state.as_deref().unwrap_or_default();
        if !state.is_empty() && !state.contains("shut off") {
            blockers.push(format!(
                "{name} is {state}: cold-stop it before the worker starts"
            ));
        }
    }
    if let Some(memory) = memory.filter(|have| *have < need as f64) {
        let have = Value::Float(memory);
        blockers.push(format!(
            "MemAvailable {have} GiB < {need} GiB (worker + headroom)"
        ));
    }
    let quiet = host.watchdog_inactive()?;
    if !quiet {
        blockers.push("hardware watchdog armed".into());
    }
    let storage = storage_capacity(&x["build"])?;
    let short = storage["blockers"].rows().iter();
    blockers.extend(short.map(|why| why.text().to_owned()));

    let fods = x["features"]["capabilities_add"].rows().iter();
    let fods = fods.map(|capability| {
        let capability = capability.text();
        let package = &x["features"]["capability_fod"][capability]["package"];
        (capability, package)
    });
    let toggles = doc["feature_overrides"].rows().iter();
    let toggles = toggles.filter(|f| f["enabled"].truthy()).count();
    let controls = x["gate"]["negative_controls"].rows().iter();
    let desktop = &doc["users"]["desktop"];
    let source = ["uup_ring", "uup_arch", "uup_edition", "uup_lang"].map(|k| (k, &cfg[k]));
    let state = |why: &Option<String>| why.clone().unwrap_or_else(|| "captured".into());
    Ok(dict! {
        "schema" => "mios-xbox-plan/1",
        "layers" => named_layers(layers),
        "source" => source.into_iter().collect::<Value>(),
        "desktop_account" => &desktop["name"],
        "autologon_logon_count" => &desktop["logon_count"],
        "service_account_never_autologon" => &doc["users"]["service_account"]["name"],
        "registry_values" => doc["registry"].rows().len() as i64,
        "feature_toggles" => toggles as i64,
        "components" => shipped.iter().map(|c| c["name"].clone()).collect::<Vec<_>>(),
        "capabilities_baked_offline" => fods.collect::<Value>(),
        "ssh" => dict! {
            "port" => &doc["ssh"]["port"],
            "authorized_keys" => doc["ssh"]["authorized_keys"].rows().len() as i64,
        },
        "services" => services,
        "tasks" => sorted_keys(&x["tasks"]),
        "first_logon_commands" => &x["provision"]["first_logon_commands"],
        "start_layout_assets_captured" => families.iter().map(|f| (f.0, f.1.is_none())).collect::<Value>(),
        "start_layout_assets_status" => families.iter().map(|f| (f.0, state(&f.1))).collect::<Value>(),
        "negative_controls" => controls.map(|p| (p.text(), presence(p.text()))).collect::<Value>(),
        "tools" => tools.into_iter().collect::<Value>(),
        "domains" => domains.into_iter().collect::<Value>(),
        "mem_available_gib" => memory,
        "worker_needs_gib" => need,
        "storage" => storage,
        "watchdog_inactive" => quiet,
        "spec_coverage" => coverage,
        "problems" => problems,
        "blockers" => blockers,
    })
}

fn named_layers(layers: &[PathBuf]) -> Vec<String> {
    layers.iter().map(|p| p.display().to_string()).collect()
}

// ---- one build directory ----

struct Build {
    root: PathBuf,
    layers: Vec<PathBuf>,
    tree: PathBuf,
    /// Admitted, and frozen here: a later save cannot change what the stages render or resolve.
    merged: Value,
    doc: OnceCell<Value>,
}

impl Build {
    fn open(root: &Path, layers: Vec<PathBuf>, tree: PathBuf, merged: Value) -> Outcome<Self> {
        let root = std::path::absolute(root)?;
        if root.file_name().is_none() {
            // The name also picks the work directory, which is removed at the end.
            let root = root.display();
            return refuse(format!("[preflight] {root} names no build directory"));
        }
        Ok(Self {
            root,
            layers,
            tree,
            merged,
            doc: OnceCell::new(),
        })
    }

    /// A build directory nobody else has: an existing one is an error.
    fn create(
        artifacts: &Path,
        layers: Vec<PathBuf>,
        tree: PathBuf,
        merged: Value,
    ) -> Outcome<Self> {
        let now = chrono::Utc::now().format("build-%Y%m%dT%H%M%SZ");
        let b = Self::open(&artifacts.join(now.to_string()), layers, tree, merged)?;
        fs::create_dir_all(artifacts).map_err(at(artifacts))?;
        for dir in [b.root.clone(), b.root.join("reports")] {
            let made = DirBuilder::new().mode(0o700).create(&dir);
            made.map_err(at(&dir))?;
        }
        Ok(b)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
    /// The full spec: it holds credentials.
    fn spec_path(&self) -> PathBuf {
        self.path("xbox-spec.json")
    }
    fn guest_spec_path(&self) -> PathBuf {
        self.path("xbox-spec.guest.json")
    }
    fn manifest(&self) -> Outcome<Value> {
        read_json(&self.path(MANIFEST_NAME))
    }
    fn inputs(&self) -> Outcome<Value> {
        read_json(&self.work()?.join("inputs.json"))
    }
    /// Where the copy-out left the worker's output.
    fn out(&self) -> PathBuf {
        let dir = self.path("worker-out");
        let below = dir.join("out");
        if below.is_dir() {
            below
        } else {
            dir
        }
    }

    /// To stdout and build.log. A closed terminal or a full disk must not end a build that has a VM to clean up.
    fn log(&self, message: &str) {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
        let line = format!("[{now}] {message}\n");
        let _ = io::stdout().write_all(line.as_bytes());
        let mut file = OpenOptions::new();
        let file = file.append(true).create(true).mode(0o600);
        let path = self.path("build.log");
        if let Err(e) = file
            .open(&path)
            .and_then(|mut f| f.write_all(line.as_bytes()))
        {
            let _ = writeln!(io::stderr(), "build: {}: {e}", path.display());
        }
    }

    fn step<T>(&self, name: &str, stage: impl FnOnce() -> Outcome<T>) -> Outcome<T> {
        self.log(&format!("stage {name}: start"));
        match stage() {
            Ok(done) => {
                self.log(&format!("stage {name}: ok"));
                Ok(done)
            }
            Err(e) => {
                self.log(&format!("stage {name}: FAILED: {e}"));
                if e.is::<BuildError>() {
                    return Err(e);
                }
                refuse(format!("[{name}] {e}"))
            }
        }
    }

    /// The rendering this process made, or the saved one of a resumed build. A saved one counts only when the admitted
    /// configuration still renders to it, apart from the storage locations it records.
    fn spec(&self) -> Outcome<&Value> {
        if let Some(doc) = self.doc.get() {
            return Ok(doc);
        }
        let bind = || -> Outcome<Option<Value>> {
            let saved = read_json(&self.spec_path())?;
            let mut merged = self.merged.clone();
            let build = ["windows", "xbox", "build"]
                .iter()
                .try_fold(&mut merged, |node, key| node.as_dict_mut()?.get_mut(key))
                .and_then(Value::as_dict_mut)
                .ok_or("no windows.xbox.build")?;
            for key in ["work_root", "artifact_root"] {
                build.insert(key, &saved["spec"]["build"][key]);
            }
            let expected = render(&merged, &self.layers, &self.tree, &operator_home(), None)?;
            // Layer paths say where the values came from, not what they are; passwords are not in the projection.
            let identity = |doc: &Value| {
                let mut doc = guest_projection(doc);
                doc.as_dict_mut().map(|doc| doc.remove("layers"));
                doc
            };
            Ok((identity(&saved) == identity(&expected)).then_some(saved))
        };
        match bind() {
            Ok(Some(saved)) => Ok(self.doc.get_or_init(|| saved)),
            _ => refuse("[preflight] cannot bind saved spec to the admitted configuration; preserve this build state and start a new build or re-render before resuming"),
        }
    }

    /// Downloads, staging and the worker's disks; scratch of this build only.
    fn work(&self) -> Outcome<PathBuf> {
        let root = Path::new(self.spec()?["spec"]["build"]["work_root"].text());
        let name = self.root.file_name().ok_or("no build directory name")?;
        Ok(root.join(name))
    }
}

// ---- stages ----

fn stage_render(b: &Build) -> Outcome<()> {
    let doc = render(&b.merged, &b.layers, &b.tree, &operator_home(), None)?;
    let path = b.spec_path();
    write_atomic(&path, &json_text(&doc)).map_err(at(&path))?;
    write_json(&b.guest_spec_path(), &guest_projection(&doc))?;
    b.doc
        .set(doc)
        .map_err(|_| "this build is already rendered".into())
}

fn stage_resolve(b: &Build, http: &dyn Http) -> Outcome<()> {
    b.spec()?; // A saved spec that no longer fits stops here, before any request.
    let manifest = resolve_all(&load_config(&b.merged, IMAGE)?, http)?;
    let path = b.path(MANIFEST_NAME);
    write_manifest(&path, &manifest).map_err(at(&path))
}

fn stage_fetch(b: &Build, http: &dyn Http) -> Outcome<()> {
    let work = b.work()?;
    let inputs = fetch_all(&b.manifest()?, b.spec()?, &work.join("inputs"), None, http)?;
    let path = work.join("inputs.json");
    write_atomic(&path, &json_text(&inputs)).map_err(at(&path))
}

fn edition_esd(uup_dir: &Path, edition: &str, lang: &str) -> Outcome<Option<PathBuf>> {
    let want = format!("{edition}_{lang}.esd").to_lowercase();
    let mut names = Vec::new();
    for entry in fs::read_dir(uup_dir).map_err(at(uup_dir))? {
        let name = entry.map_err(at(uup_dir))?.file_name();
        let lower = name.to_string_lossy().to_lowercase();
        if lower.strip_prefix("metadataesd_").unwrap_or(&lower) == want {
            names.push(name);
        }
    }
    Ok(names.iter().min().map(|name| uup_dir.join(name)))
}

/// The build family the image itself names, read from its registry before any VM starts.
fn image_family(b: &Build) -> Outcome<String> {
    let x = &b.spec()?["spec"];
    let (inputs, manifest) = (b.inputs()?, b.manifest()?);
    let uup = &manifest["artifacts"]["windows_uup"];
    let (edition, lang) = (uup["edition"].text(), uup["lang"].text());
    let Some(esd) = edition_esd(Path::new(inputs["uup_dir"].text()), edition, lang)? else {
        return refuse(format!("[family] the UUP set has no {edition}_{lang}.esd"));
    };
    let esd = esd.to_string_lossy();
    let index = pick_index(&esd, x["source"]["edition"].text())?;
    let work = b.work()?;
    let scratch = private_scratch("family.", &work)?;
    const HIVE: &str = "/Windows/System32/config/SOFTWARE";
    wim_extract(&esd, index, &[HIVE], scratch.path())?;
    let text = hive_keys(
        &scratch.path().join(&HIVE[1..]),
        r"HKEY_LOCAL_MACHINE\SOFTWARE",
        &[r"\Microsoft\Windows NT\CurrentVersion"],
    )?;
    let mut obs = Observations::default();
    parse_reg_text(&text, "SOFTWARE", &mut obs)?;
    let source = x["start"]["layout_family_source"].text();
    let found = obs.reg.iter().find(|o| o.name == source.to_lowercase());
    match found.map(|o| o.value.to_string()) {
        Some(family) if !family.is_empty() => Ok(family),
        _ => refuse(format!("[family] the image has no {source} value")),
    }
}

/// The SSOT key of `family`, whose Start layout must be captured and unaltered. There is no fallback layout.
fn stage_family(b: &Build, family: &str) -> Outcome<String> {
    let doc = b.spec()?;
    match (
        capture::check_assets(doc, family, &b.tree),
        capture::find_asset(doc, family),
    ) {
        (None, Some((key, _))) => Ok(key.to_owned()),
        (why, _) => refuse(format!(
            "[family] {} (capture it on the worker: build.py capture); no fallback blob",
            why.unwrap_or_default()
        )),
    }
}

/// Capture the Start layout of `family`, or of the worker's own, and install it into the tree.
fn stage_capture(b: &Build, family: Option<&str>, host: &dyn Host) -> Outcome<()> {
    let (doc, work) = (b.spec()?, b.work()?);
    let cfg = WorkerConfig::from_spec(doc, work.join("capture-worker"))?;
    let (job, dest) = (work.join("capture/job"), work.join("capture/copy-out"));
    capture::capture_job(doc, family, &job, &b.tree)?;
    let out = capture::run_capture(&cfg, &job, &dest, host, &|line| b.log(line))?;
    let (record, data, key) = capture::verify_capture(&out, doc, family)?;
    let places = capture::install_assets(doc, &key, &record, &data, &b.tree, &cfg.name)?;
    copy(&places, &b.path("reports/start-capture.json"))?;
    if let Some(why) = capture::check_assets(doc, &key, &b.tree) {
        return refuse(format!(
            "[capture] the installed assets do not verify: {why}"
        ));
    }
    let places = match record["visible_places"].truthy() {
        true => "captured",
        false => "not written by Windows (policy-enforced folders)",
    };
    b.log(&format!(
        "captured Start layout of family {key} (build {}.{}): start2.bin {}, {} pins, VisiblePlaces {places}",
        record["build"],
        record["ubr"],
        base::sha256_bytes(&data),
        record["pinned_export"]["pinnedList"].rows().len(),
    ));
    Ok(())
}

fn stage_payload(b: &Build) -> Outcome<()> {
    let (inputs, payload) = (b.inputs()?, b.path("payload"));
    remove_tree(&payload).map_err(at(&payload))?;
    render_payload(b.spec()?, &inputs, &payload, &b.tree, None).map(drop)
}

fn stage_gate_rendered(b: &Build) -> Outcome<()> {
    let drivers = b.inputs()?["drivers_dir"].text().into();
    let report = b.path("reports/conform-rendered.json");
    let spec = b.spec_path();
    let inputs = [b.path("payload"), drivers];
    if conform::run_rendered(&spec.to_string_lossy(), &inputs, Some(&report), &b.tree)? != 0 {
        let report = report.display();
        return refuse(format!(
            "[gate-rendered] the rendered inputs are NON-CONFORMING (see {report})"
        ));
    }
    Ok(())
}

/// All the worker needs, in one directory for the exchange disk.
fn stage_job(b: &Build, family: &str) -> Outcome<PathBuf> {
    let x = &b.spec()?["spec"];
    let (inputs, job) = (b.inputs()?, b.work()?.join("job"));
    remove_tree(&job).map_err(at(&job))?;
    link_tree(&b.path("payload"), &job.join("payload"))?;
    for name in ["MiOS-Xbox-Worker.ps1", "New-MiOSXboxImage.ps1"] {
        copy(&b.tree.join(WINDOWS_BUILD_DIR).join(name), &job.join(name))?;
    }
    copy(&b.guest_spec_path(), &job.join("xbox-spec.json"))?;
    for name in ["drivers", "uup", "converter"] {
        let from = inputs[format!("{name}_dir").as_str()].text();
        link_tree(Path::new(from), &job.join(name))?;
    }
    // The feature packages stay apart from the set the converter consumes.
    let (fod, to) = (inputs["fod_dir"].text(), job.join("fod"));
    if Path::new(fod).is_dir() {
        link_tree(Path::new(fod), &to)?;
    } else if x["features"]["capabilities_add"].truthy() {
        return refuse("[job] the capability FOD set was not fetched (inputs.json fod_dir): capabilities are baked offline");
    } else {
        DirBuilder::new().mode(0o700).create(&to).map_err(at(&to))?;
    }
    let (assets, mut index) = (job.join("start-assets"), Vec::new());
    let layouts = x["start"]["layout_assets"].as_dict();
    for (name, asset) in layouts.into_iter().flat_map(|t| t.items()) {
        let blob = b.tree.join(asset["start2"].text());
        if blob.is_file() {
            let dir = assets.join(name);
            fs::create_dir_all(&dir).map_err(at(&dir))?;
            copy(&blob, &dir.join("start2.bin"))?;
            let sha = sha256_file(&blob).map_err(at(&blob))?;
            index.push((name, dict! {"start2_sha256" => sha}));
        }
    }
    if !index
        .iter()
        .any(|row| row.0.to_lowercase() == family.to_lowercase())
    {
        return refuse(format!(
            "[job] Start layout of family {family} is not staged"
        ));
    }
    write_json(
        &assets.join("start-assets.json"),
        &index.into_iter().collect(),
    )?;
    let name = b.root.file_name().unwrap_or_default().to_string_lossy();
    let record = dict! {
        "schema" => "mios-xbox-job/1", "build" => name.into_owned(), "family" => family,
        "converter_entry" => &x["build"]["converter"]["entry"],
        "iso_name" => &x["build"]["iso_name"], "iso_label" => &x["build"]["iso_label"],
    };
    write_json(&job.join("job.json"), &record)?;
    Ok(job)
}

/// Convert, service and write the ISO on the worker. Once preflight passed the worker is always stopped, copied out
/// and removed, and the job directory too, also when `host` unwinds: both hold the answer file.
fn stage_worker(b: &Build, job: &Path, host: &dyn Host) -> Outcome<()> {
    let cfg = WorkerConfig::from_spec(b.spec()?, b.work()?.join("worker"))?;
    worker::preflight(&cfg, host)?;
    let ran = catch_unwind(AssertUnwindSafe(|| {
        worker::prepare_exchange(&cfg, job, host)?;
        worker::define(&cfg, host)?;
        worker::start(&cfg, host)?;
        b.log(&format!("worker {} started", cfg.name));
        let guest = worker::wait_winrm(&cfg, host)?;
        b.log(&format!("worker {}", worker::quiesce(&*guest, host)?));
        worker::submit_job(&*guest, host)?;
        worker::poll_job(&cfg, &*guest, host, &|line| b.log(line))
    }));
    worker::stop(&cfg, host);
    if cfg.exchange().exists() {
        let copied = || -> Result<PathBuf, WorkerError> {
            // First: the ISO never needs room beside the overlay.
            let freed = worker::drop_overlay(&cfg, host)? as f64 / GIB as f64;
            b.log(&format!(
                "worker overlay removed before the copy-out ({freed:.1} GiB)"
            ));
            let out = b.path("worker-out");
            remove_tree(&out)?;
            worker::extract(&cfg, &out, host)
        };
        if let Err(e) = copied() {
            b.log(&format!("copy-out failed: {e}"));
        }
    }
    let cleaned = worker::cleanup(&cfg, host);
    if let Err(e) = &cleaned {
        b.log(&format!("worker cleanup failed: {e}"));
    }
    let _ = fs::remove_dir_all(job);
    let status = ran.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned?;
    if status["status"].text() != "done" {
        let field = |key, none: &str| status.get(key).map_or(none.to_owned(), Value::to_string);
        let (stage, error) = (field("stage", "?"), field("error", "no status"));
        return Err(WorkerError(format!("worker job {stage} failed: {error}")).into());
    }
    Ok(())
}

/// The image gate on the install image and root answer file of an ISO.
fn iso_gate(b: &Build, iso: &Path, report: &Path, index: i64) -> Outcome<i32> {
    let work = b.work()?;
    // It takes a copy of the answer file and goes away with this scope.
    let scratch = private_scratch("gate.", &work)?;
    let (dir, name) = (scratch.path(), iso.to_string_lossy());
    let done = support::run(
        &[
            "7z",
            "x",
            "-y",
            "-bd",
            "-ssc-",
            &format!("-o{}", dir.display()),
            &name,
            "sources/install.wim",
            "sources/install.esd",
            "autounattend.xml",
        ],
        None,
        Some(ISO_TIMEOUT),
    )
    .map_err(|e| format!("7z: {e}"))?;
    let images = ["sources/install.wim", "sources/install.esd"].map(|name| dir.join(name));
    let image = images.iter().find(|path| path.is_file());
    let Some(image) = image.filter(|_| !done.timed_out && matches!(done.code, 0 | 1)) else {
        return refuse(format!("cannot read sources/install.wim|esd from {name}"));
    };
    let answer = Some(dir.join("autounattend.xml")).filter(|path| path.is_file());
    conform::run_image(
        &b.spec_path().to_string_lossy(),
        &image.to_string_lossy(),
        index,
        answer.as_deref(),
        Some(&dir.join("x")),
        Some(report),
        &b.tree,
    )
}

/// Take the worker's ISO over and gate it. Returns its path and the worker's record.
fn stage_gate_image(
    b: &Build,
    gate: &dyn Fn(&Path, &Path) -> Outcome<i32>,
) -> Outcome<(PathBuf, Value)> {
    let out = b.out();
    let status = read_json(&out.join("status.json"))?;
    if ["stage", "status"]
        .iter()
        .any(|key| status[*key].text() != "done")
    {
        return refuse("[gate-image] worker did not complete; refusing stale or partial output");
    }
    let result = read_json(&out.join("result.json"))?;
    let name = b.spec()?["spec"]["build"]["iso_name"].text();
    let made = out.join(name);
    if result["status"].text() != "done" || !made.is_file() {
        return refuse("[gate-image] the worker produced no ISO");
    }
    let sha = sha256_file(&made).map_err(at(&made))?;
    if sha != result["iso"]["sha256"].text().to_lowercase() {
        return refuse("[gate-image] the copied-out ISO differs from the worker's record");
    }
    let iso = b.path(name);
    fs::rename(&made, &iso).map_err(at(&iso))?;
    // It carries the answer file.
    fs::set_permissions(&iso, Permissions::from_mode(0o600)).map_err(at(&iso))?;
    let report = b.path("reports/conform-image.json");
    if gate(&iso, &report)? != 0 {
        fs::rename(&iso, b.path(&format!("{name}.rejected"))).map_err(at(&iso))?;
        let report = report.display();
        return refuse(format!(
            "[gate-image] the image is NON-CONFORMING (see {report}); ISO renamed .rejected"
        ));
    }
    Ok((iso, result))
}

/// The same gate must reject the known bad media: one that passes them proves nothing. Returns each one's report.
fn stage_gate_negative(b: &Build, gate: &dyn Fn(&Path, &Path) -> Outcome<i32>) -> Outcome<Value> {
    let controls = b.spec()?["spec"]["gate"]["negative_controls"].rows();
    if controls.is_empty() {
        return refuse("[gate-negative] windows.xbox.gate.negative_controls is empty (the image gate needs a negative control)");
    }
    let mut reports = Vec::new();
    for iso in controls.iter().map(Value::text) {
        if !Path::new(iso).is_file() {
            return refuse(format!("[gate-negative] negative control {iso} missing"));
        }
        let name = iso.rsplit('/').next().unwrap_or_default();
        let safe = name.replace(|c: char| !c.is_alphanumeric() && !"_.-".contains(c), "_");
        let report = format!("reports/conform-negative-{safe}.json");
        let code = gate(Path::new(iso), &b.path(&report))?;
        if code != 1 {
            return refuse(format!("[gate-negative] {iso} was not reported NON-CONFORMING (rc {code}): the gate does not bite"));
        }
        b.log(&format!(
            "negative control {name}: NON-CONFORMING as required ({report})"
        ));
        reports.push((iso, report));
    }
    Ok(reports.into_iter().collect())
}

/// Record in the manifest what was built and which gates it passed.
fn stage_manifest(b: &Build, iso: &Path, result: &Value, negative: Value) -> Outcome<()> {
    let mut manifest = b.manifest()?;
    let asset = capture::find_asset(b.spec()?, result["family"].text());
    let sha = |path: &Path| sha256_file(path).map_err(at(path));
    let start2 = asset.map(|(_, asset)| sha(&b.tree.join(asset["start2"].text())));
    let field = |key| asset.map(|(_, asset)| &asset[key]);
    let windows = ["edition", "build", "ubr", "branch", "family"].map(|key| (key, &result[key]));
    let name = b.root.file_name().unwrap_or_default().to_string_lossy();
    let record = dict! {
        "id" => name.into_owned(),
        "layers" => named_layers(&b.layers),
        "windows" => windows.into_iter().collect::<Value>(),
        "iso" => dict! {
            "path" => iso.display().to_string(),
            "sha256" => &result["iso"]["sha256"], "size" => &result["iso"]["size"],
        },
        "install_wim_sha256" => &result["install_wim_sha256"],
        "drivers" => &result["drivers"],
        "features" => &result["features"],
        "capabilities" => &result["capabilities"],
        "installers_verified_on_worker" => &result["installers"],
        "gates" => dict! {
            "rendered" => "reports/conform-rendered.json", "image" => "reports/conform-image.json",
            "negative_controls" => negative,
        },
        "start_layout" => dict! {
            "family" => asset.map(|asset| asset.0), "start2" => field("start2"),
            "start2_sha256" => start2.transpose()?, "record" => field("visible_places"),
        },
        "spec_guest_sha256" => sha(&b.guest_spec_path())?,
    };
    let table = manifest.as_dict_mut().ok_or("the manifest is no table")?;
    table.insert("build", record);
    let path = b.path(MANIFEST_NAME);
    write_manifest(&path, &manifest).map_err(at(&path))
}

// ---- commands ----

fn run_stage(b: &Build) -> Outcome<PathBuf> {
    b.step("render", || stage_render(b))?;
    b.step("resolve", || stage_resolve(b, &Curl))?;
    b.step("fetch", || stage_fetch(b, &Curl))?;
    let detected = b.step("family-detect", || image_family(b))?;
    if capture::check_assets(b.spec()?, &detected, &b.tree).is_some() {
        b.step("capture", || {
            interruptible(|| stage_capture(b, Some(&detected), &Attended))
        })?;
    }
    let family = b.step("family", || stage_family(b, &detected))?;
    b.step("payload", || stage_payload(b))?;
    b.step("gate-rendered", || stage_gate_rendered(b))?;
    b.step("job", || stage_job(b, &family))
}

fn run_gate(b: &Build) -> Outcome<()> {
    let first = |iso: &Path, report: &Path| iso_gate(b, iso, report, 1);
    let (iso, result) = b.step("gate-image", || stage_gate_image(b, &first))?;
    // An old medium has other images too: the gate finds the edition.
    let edition = |iso: &Path, report: &Path| iso_gate(b, iso, report, 0);
    let negative = b.step("gate-negative", || stage_gate_negative(b, &edition))?;
    b.step("manifest", || stage_manifest(b, &iso, &result, negative))?;
    let _ = fs::remove_dir_all(b.work()?);
    let quiet = Value::Bool(ThisHost.watchdog_inactive()?);
    b.log(&format!(
        "BUILD OK {} (watchdog inactive: {quiet})",
        iso.display()
    ));
    Ok(())
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn note_interrupt(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

/// What an interrupt unwinds with.
struct Interrupt;

/// This machine while an operator may press Ctrl-C: the next command or wait then unwinds, so that the worker and its
/// disks are removed on the way out. A second one also ends that removal.
struct Attended;

impl Attended {
    fn check(&self) {
        if INTERRUPTED.swap(false, Ordering::Relaxed) {
            resume_unwind(Box::new(Interrupt));
        }
    }
}

impl Host for Attended {
    fn run(&self, argv: &[&str]) -> (i32, String) {
        let done = ThisHost.run(argv);
        self.check();
        done
    }
    fn sleep(&self, time: Duration) {
        // Not thread::sleep: that one goes on after a signal.
        let time = libc::timespec {
            tv_sec: time.as_secs() as _,
            tv_nsec: time.subsec_nanos().into(),
        };
        // SAFETY: `time` is a valid timespec and the remaining time is not asked for.
        unsafe { libc::nanosleep(&time, std::ptr::null_mut()) };
        self.check();
    }
}

/// Run `work`, which drives the worker through `Attended`. After an interrupt this process ends by SIGINT, once `work`
/// has cleaned up.
fn interruptible<T>(work: impl FnOnce() -> T) -> T {
    let handler = note_interrupt as extern "C" fn(libc::c_int);
    // SAFETY: the handler only stores to an atomic; the old disposition is one signal() returned.
    let before = unsafe { libc::signal(libc::SIGINT, handler as libc::sighandler_t) };
    let restore = || unsafe { libc::signal(libc::SIGINT, before) };
    if before == libc::SIG_IGN {
        restore(); // started in the background: Ctrl-C is not for this process
    }
    let done = catch_unwind(AssertUnwindSafe(work));
    restore();
    let unwound = done
        .as_ref()
        .err()
        .is_some_and(|panic| panic.is::<Interrupt>());
    if unwound || INTERRUPTED.swap(false, Ordering::Relaxed) {
        // SAFETY: raise only sends this process a signal.
        unsafe { libc::raise(libc::SIGINT) };
        std::process::exit(128 + libc::SIGINT);
    }
    done.unwrap_or_else(|panic| resume_unwind(panic))
}

/// This program again with the same arguments, holding the build lock, in a scope with limited memory. The lock's
/// holder waits for it.
fn scoped(args: &[String], build: &Value) -> io::Result<Command> {
    let mut command = Command::new("flock");
    command
        .args(["-w", "600", build["heavy_lock"].text()])
        .args(["systemd-run", "--scope", "-q", "-p"])
        .arg(format!("MemoryMax={}", build["host_memory_max"]))
        .args(["-p", "MemorySwapMax=0"])
        .arg(format!("--setenv={SCOPED_ENV}=1"))
        .arg(env::current_exe()?)
        .args(["run", NAME])
        .args(args);
    Ok(command)
}

const USAGE: &str = "usage: build.py [-h] [--build-dir BUILD_DIR] [--family FAMILY] {plan,capture,stage,service,gate,run}";
const HELP: &str = "MiOS-Xbox image build (one entry, every stage fail-closed)

  plan      check the SSOT, tree, tools and VM guards; writes nothing
  capture   on the worker: capture the Start layout of its build family
  stage     render, resolve, fetch, family, payload, rendered gate, worker job
  service   on the worker: convert, service, write the ISO, copy it out
  gate      offline image gate on the ISO, negative controls, final manifest
  run       stage, service and gate

  --build-dir BUILD_DIR  an existing build-<ts>/ (service and gate need it)
  --family FAMILY        capture: the build family to require of the worker (default: the worker's own)

Exit 0 ok, 1 a gate found non-conformance, 2 a stage failed (named). All but plan need sudo.";
const COMMANDS: [&str; 6] = ["plan", "capture", "stage", "service", "gate", "run"];

#[derive(Default)]
struct Args<'a> {
    command: &'a str,
    build_dir: Option<&'a str>,
    family: Option<&'a str>,
}

impl Args<'_> {
    /// Whether the command goes on with an existing build.
    fn resumes(&self) -> bool {
        matches!(self.command, "service" | "gate")
    }
}

fn parse(args: &[String]) -> Result<Args<'_>, String> {
    let mut out = Args::default();
    let mut rest = args.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        let (name, given) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        };
        let slot = match name {
            "--build-dir" => &mut out.build_dir,
            "--family" => &mut out.family,
            _ if arg.starts_with('-') || !out.command.is_empty() => {
                return Err(format!("unrecognized arguments: {arg}"));
            }
            _ if !COMMANDS.contains(&arg) => {
                let known = COMMANDS.join(", ");
                return Err(format!(
                    "argument command: invalid choice: '{arg}' (choose from {known})"
                ));
            }
            _ => {
                out.command = arg;
                continue;
            }
        };
        let value = given.or_else(|| rest.next().filter(|next| !next.starts_with('-')));
        let value = value.ok_or_else(|| format!("argument {name}: expected one argument"))?;
        *slot = Some(value).filter(|value| !value.is_empty());
    }
    if out.command.is_empty() {
        return Err("the following arguments are required: command".into());
    }
    Ok(out)
}

/// 2 when the build could not run, else 0.
fn plan_code(plan: &Value) -> i32 {
    let stuck = plan["problems"].truthy() || plan["blockers"].truthy();
    if stuck {
        2
    } else {
        0
    }
}

fn allowed(args: &Args, root: bool) -> Outcome<()> {
    let command = args.command;
    if !root {
        return refuse("stage/service/gate/run write root-only build artefacts and drive libvirt: run with sudo");
    }
    if args.resumes() && args.build_dir.is_none() {
        return refuse(format!("{command} needs --build-dir build-<ts>"));
    }
    Ok(())
}

/// Every check that needs no other program, before anything is started or written. Returns the rendered spec.
fn admitted(args: &Args, merged: &Value, layers: &[PathBuf], tree: &Path) -> Outcome<Value> {
    admit(merged, layers, tree)?;
    let doc = render(merged, layers, tree, &operator_home(), None)?;
    let build = &doc["spec"]["build"];
    // Before the handoff below, which may create the lock file, and again inside the scope.
    require_storage(build)?;
    if let Some(dir) = args.build_dir {
        // A resumed build keeps the work root it recorded, wherever the defaults point by now.
        let mut build = build.clone();
        if args.resumes() {
            let saved = read_json(&Path::new(dir).join("xbox-spec.json"));
            build = match saved.as_ref().map(|saved| saved.at("spec.build")) {
                Ok(Some(build)) => build.clone(),
                Ok(None) => {
                    return refuse("[preflight] cannot read existing build spec: no spec.build")
                }
                Err(e) => {
                    return refuse(format!("[preflight] cannot read existing build spec: {e}"))
                }
            };
        }
        let output = std::path::absolute(dir)?.display().to_string();
        if let Some(build) = build.as_dict_mut() {
            build.insert("artifact_root", output);
        }
        require_storage(&build)?;
    }
    Ok(doc)
}

/// The build directory, made only once this host passed.
fn begin(
    args: &Args,
    doc: &Value,
    layers: Vec<PathBuf>,
    tree: PathBuf,
    merged: Value,
    host: &dyn Host,
) -> Outcome<Build> {
    host_preflight(args.command, doc, host)?;
    if let Some(dir) = args.build_dir {
        return Build::open(Path::new(dir), layers, tree, merged);
    }
    let artifacts = doc["spec"]["build"]["artifact_root"].text();
    Build::create(Path::new(artifacts), layers, tree, merged)
}

fn run(args: &Args, argv: &[String]) -> Outcome<i32> {
    let (command, tree, layers) = (args.command, base::tree(), build_layers());
    if command == "plan" {
        let plan = plan(&layers, &tree, &ThisHost)?;
        let _ = io::stdout().write_all(json_text(&plan).as_bytes());
        return Ok(plan_code(&plan));
    }
    allowed(args, is_root())?;
    let merged = base::load_merged(Some(&layers))?;
    let doc = admitted(args, &merged, &layers, &tree)?;
    if env::var_os(SCOPED_ENV).is_none_or(|set| set != "1") {
        let failed = scoped(argv, &doc["spec"]["build"])?.exec();
        return refuse(format!("[preflight] cannot run flock: {failed}"));
    }
    let b = begin(args, &doc, layers, tree, merged, &ThisHost)?;
    if command == "capture" {
        b.step("render", || stage_render(&b))?;
        b.step("capture", || {
            interruptible(|| stage_capture(&b, args.family, &Attended))
        })?;
        let _ = fs::remove_dir_all(b.work()?);
        return Ok(0);
    }
    let job = match command {
        "stage" | "run" => run_stage(&b)?,
        _ => b.work()?.join("job"),
    };
    if matches!(command, "service" | "run") {
        b.step("worker", || {
            interruptible(|| stage_worker(&b, &job, &Attended))
        })?;
    }
    if matches!(command, "gate" | "run") {
        run_gate(&b)?;
    }
    Ok(0)
}

fn main(argv: &[String]) -> i32 {
    if argv.iter().any(|arg| arg == "-h" || arg == "--help") {
        let _ = writeln!(io::stdout(), "{USAGE}\n\n{HELP}");
        return 0;
    }
    let args = match parse(argv) {
        Ok(args) => args,
        Err(why) => {
            eprintln!("{USAGE}\nbuild.py: error: {why}");
            return 2;
        }
    };
    run(&args, argv).unwrap_or_else(|e| {
        let why = e.to_string();
        eprintln!("build: {why}");
        if e.is::<BuildError>() && why.contains("NON-CONFORMING") {
            1
        } else {
            2
        }
    })
}

#[cfg(test)]
mod tests {
    use super::super::winrm::{self, PowerShell, Reply};
    use super::*;
    use crate::xbox::{
        identity::write_oem_logo_projection,
        resolve::{Call, Failure, Response},
        testing::{declared, have, live, put, put_hive, repo, set, LAYERS},
    };
    use std::{
        cell::{Cell, RefCell},
        net::{Ipv4Addr, TcpListener},
        os::unix::{fs::symlink, process::ExitStatusExt},
        rc::Rc,
    };

    fn why<T>(got: Outcome<T>) -> String {
        got.err().unwrap().to_string()
    }
    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o777
    }
    fn save(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    /// Below a filesystem that never has free room.
    const FULL: &str = "/proc/none";

    /// A build in `dir` that rendered a spec with only what the stages under test read.
    fn small(dir: &Path) -> Build {
        let text = |name: &str| dir.join(name).display().to_string();
        let (build, work) = (dir.join("build-1"), dir.join("work/build-1"));
        for made in [build.join("reports"), work] {
            fs::create_dir_all(made).unwrap();
        }
        let spec = dict! {
            "vm" => dict! {"name" => "target", "worker" => dict! {
                "gpu_passthrough" => false, "name" => "worker", "overlay_of" => "base", "memory_gib" => 1, "vcpus" => 1,
                "credential_source" => "base-answer-file", "base_answer_file" => "/none",
            }},
            "build" => dict! {
                "work_root" => text("work"), "exchange_disk_gib" => 1, "memory_headroom_gib" => 1,
                "worker_boot_timeout_s" => 60, "worker_build_timeout_s" => 60, "worker_poll_s" => 1,
                "extract_memsize_mib" => 1, "iso_name" => "a.iso",
                "heavy_lock" => "/l", "host_memory_max" => "6G", "converter" => dict! {"entry" => "c.cmd"},
            },
            "probe" => dict! {
                "winrm_port" => 1, "transport" => "ntlm", "operation_timeout_s" => 1, "read_timeout_s" => 2,
            },
            "gate" => dict! {"negative_controls" => vec![text("old one.iso")]},
            "start" => dict! {"layout_assets" => dict! {
                "br_a" => dict! {"start2" => "a/start2.bin", "visible_places" => "a/v.json"},
            }},
            "features" => dict! {"capabilities_add" => vec!["C"]},
        };
        Build {
            root: build,
            layers: vec!["/v.toml".into()],
            tree: dir.join("tree"),
            merged: Value::dict(),
            doc: OnceCell::from(dict! {"spec" => spec}),
        }
    }

    #[test]
    fn storage_is_checked_per_root_and_nothing_is_made() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        save(&file, "");
        let root = |name: &str| dir.path().join(name).display().to_string();
        let mut build = dict! {
            "exchange_disk_gib" => 1, "work_root" => root("w/x"), "artifact_root" => root("a"),
        };
        let capacity = storage_capacity(&build).unwrap();
        let row = &capacity["roots"]["work_root"];
        assert_eq!(
            row["existing_ancestor"].text(),
            dir.path().to_str().unwrap()
        );
        assert!(row["free_bytes"].as_int() > Some(GIB as i64) && row["sufficient"].truthy());
        require_storage(&build).unwrap();
        assert_eq!(capacity["required_gib"], Value::Int(1));
        assert!(!capacity["blockers"].truthy());
        let row = &capacity["roots"]["artifact_root"];
        assert_eq!(
            row["existing_ancestor"].text(),
            dir.path().to_str().unwrap()
        );
        assert!(!dir.path().join("w").exists() && !dir.path().join("a").exists());

        // Each root counts on its own: a filesystem without room blocks that root alone.
        for low in ["work_root", "artifact_root"] {
            let mut build = build.clone();
            set(&mut build, low, FULL);
            let capacity = storage_capacity(&build).unwrap();
            let [blocker] = capacity["blockers"].rows() else {
                panic!("{}", capacity.repr())
            };
            assert!(blocker.text().starts_with(&format!("storage {low} {FULL}")));
            assert!(blocker.text().contains("exchange_disk_gib"));
            assert!(!capacity["roots"][low]["sufficient"].truthy());
        }
        assert!(holds(3 * GIB, 3) && !holds(3 * GIB - 1, 3));
        set(&mut build, "exchange_disk_gib", 1_i64 << 40);
        let refused = why(require_storage(&build));
        assert!(refused.starts_with("[preflight] storage work_root "));
        assert!(refused.ends_with("required by windows.xbox.build.exchange_disk_gib"));
        set(&mut build, "exchange_disk_gib", 1);
        set(&mut build, "artifact_root", root("file"));
        let refused = why(require_storage(&build));
        let want = format!(
            "storage artifact_root {0}: cannot inspect {0}: not a",
            file.display()
        );
        assert!(refused.contains(&want), "{refused}");
        for bad in [Value::Bool(true), Value::Int(0), Value::Null] {
            set(&mut build, "exchange_disk_gib", bad);
            assert!(why(storage_capacity(&build)).contains("must be a positive integer"));
        }
    }

    #[test]
    fn a_resumed_build_must_still_render_to_its_saved_spec() {
        let dir = tempfile::tempdir().unwrap();
        let tree = own_tree(dir.path());
        let mut layers = LAYERS.map(|layer| repo().join(layer)).to_vec();
        layers.push(put(dir.path(), "own.toml", "[colors]\nbg = \"#010203\"\n"));
        let mut merged = base::load_merged(Some(&layers)).unwrap();
        let edition = merged["windows"]["xbox"]["source"]["edition"].clone();
        let recorded = dir.path().join("work").display().to_string();
        set(&mut merged, "windows.xbox.build.work_root", &recorded);
        let artifacts = dir.path().join("art");
        let b = Build::create(&artifacts, layers.clone(), tree.clone(), merged.clone()).unwrap();
        // The layers saved after the admission change nothing.
        let late = "[windows.xbox.source]\nedition = \"late\"\n[colors]\nbg = \"#040506\"\n";
        put(dir.path(), "own.toml", late);
        b.step("render", || stage_render(&b)).unwrap();
        let saved = read_json(&b.spec_path()).unwrap();
        assert_eq!(saved["source"]["edition"], edition);
        assert_eq!(
            load_config(&b.merged, IMAGE).unwrap()["uup_edition"],
            edition
        );
        // The operator's colour is in the image; the tracked logo keeps to the vendor's.
        assert_eq!(
            saved["identity"]["oem_logo"]["background"].text(),
            "#010203"
        );
        assert_eq!(check_oem_logo_projection(&tree).unwrap(), [""; 0]);
        assert_eq!([mode(&b.root), mode(&b.path("reports"))], [0o700; 2]);
        assert_eq!(
            [mode(&b.spec_path()), mode(&b.path("build.log"))],
            [0o600; 2]
        );
        assert_eq!(mode(&b.guest_spec_path()), 0o644);
        let secret = "Fixture-Only-Pw-7x!";
        assert!(!json_text(&read_json(&b.guest_spec_path()).unwrap()).contains(secret));
        let users = &read_json(&b.guest_spec_path()).unwrap()["users"];
        assert!(users.truthy() && !json_text(users).contains("password"));
        // A directory that is there, as in the same second, is not taken over.
        let next = Build::create(&artifacts, layers.clone(), tree.clone(), merged.clone());
        assert!(next.map_or(true, |next| next.root != b.root));
        let log = fs::read_to_string(b.path("build.log")).unwrap();
        assert!(log.contains("] stage render: start\n") && log.ends_with("] stage render: ok\n"));

        let resume = |merged: &Value| {
            Build::open(&b.root, Vec::new(), tree.clone(), merged.clone()).unwrap()
        };
        set(&mut merged, "windows.xbox.build.work_root", "/moved/since");
        let name = b.root.file_name().unwrap();
        assert_eq!(
            resume(&merged).work().unwrap(),
            Path::new(&recorded).join(name)
        );
        // Only a saved spec that still fits lets the resolver ask anything.
        let files = || [b.spec_path(), b.guest_spec_path()].map(|path| fs::read(path).unwrap());
        let before = files();
        let asked = Asked::default();
        assert!(stage_resolve(&resume(&merged), &asked).is_err());
        assert!(asked.0.take() > 0);
        let mut missing = resume(&merged);
        missing.root = dir.path().join("missing");
        let refused = why(stage_resolve(&missing, &asked));
        assert!(refused.contains("start a new build or re-render"));
        for (key, value) in [("build.iso_label", "OTHER"), ("source.edition", "changed")] {
            let mut merged = merged.clone();
            set(&mut merged, &format!("windows.xbox.{key}"), value);
            let refused = why(stage_resolve(&resume(&merged), &asked));
            assert!(refused.contains("cannot bind saved spec"), "{refused}");
            assert!(refused.contains("preserve this build state"), "{refused}");
        }
        assert_eq!((asked.0.get(), files()), (0, before));
        assert!(!b.path(MANIFEST_NAME).exists());
        assert!(Build::open(Path::new("/"), Vec::new(), tree, merged).is_err());
    }

    /// Counts the requests and finds nothing.
    #[derive(Default)]
    struct Asked(Cell<usize>);

    impl Http for Asked {
        fn request(&self, _: &str, _: &Call) -> Result<Response, Failure> {
            self.0.set(self.0.get() + 1);
            Ok(Response::new(404, &[], ""))
        }
        fn sleep(&self, _: f64) {}
    }

    const UNREAD: &str = "[colors]\nspec_probe_unread = \"#010203\"\n";
    const PRIVATE: &str = "fixture-private-parity-value";

    fn private_parity() -> String {
        format!("[identity]\ndefault_password = \"{PRIVATE}\"\n[spec.parity]\nequal = [[\"identity.default_password\", \"identity.username\"]]\n")
    }

    /// The parts of the checkout the image is rendered from, with a current tracked logo.
    fn own_tree(dir: &Path) -> PathBuf {
        let share = "usr/share/mios";
        let tree = dir.join("tree");
        for part in [
            "branding",
            "fastfetch",
            "oh-my-posh",
            "portal",
            "vendored",
            "windows",
        ] {
            link_tree(&repo().join(share).join(part), &tree.join(share).join(part)).unwrap();
        }
        copy(&repo().join(LAYERS[0]), &tree.join(LAYERS[0])).unwrap();
        write_oem_logo_projection(&tree).unwrap();
        tree
    }

    fn outdate(tree: &Path) {
        let logo = tree.join("usr/share/mios/branding/mios-oem-logo.bmp");
        fs::write(logo, "old").unwrap();
    }

    /// Point the tracked logo outside `tree`.
    fn escape(tree: &Path) {
        let vendor = tree.join(LAYERS[0]);
        let text = fs::read_to_string(&vendor).unwrap();
        let (from, to) = (
            "\"usr/share/mios/branding/mios-oem-logo.bmp\"",
            "\"../logo.bmp\"",
        );
        assert!(text.contains(from));
        fs::write(vendor, text.replace(from, to)).unwrap();
    }

    const STALE: &str = "oem logo projection: usr/share/mios/branding/mios-oem-logo.bmp: sha256 ";
    const ESCAPED: &str = "oem logo projection: windows.xbox.identity.oem_logo_projection";

    #[test]
    fn a_plan_lists_coverage_and_logo_faults_and_no_value() {
        struct Quiet;
        impl Host for Quiet {
            fn run(&self, _: &[&str]) -> (i32, String) {
                (0, "shut off\n".into())
            }
            fn mem_available_gib(&self) -> Result<f64, WorkerError> {
                Ok(1024.0)
            }
            fn watchdog_inactive(&self) -> Result<bool, WorkerError> {
                Ok(true)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let mut layers = LAYERS.map(|layer| repo().join(layer)).to_vec();
        layers.push(put(dir.path(), "own.toml", declared()));
        let tree = own_tree(dir.path());
        let faults = |layers: &[PathBuf], tree: &Path| {
            let plan = plan(layers, tree, &Quiet).unwrap();
            let problems = plan["problems"].rows().iter().map(Value::to_string);
            let named =
                |why: &String| why.starts_with("spec coverage:") || why.starts_with("oem logo");
            (problems.filter(named).collect::<Vec<_>>(), plan)
        };
        let (found, clean) = faults(&layers, &tree);
        assert_eq!(found, [""; 0]);
        let covered = clean["spec_coverage"]["images"][IMAGE]["covered"].as_int();
        assert!(covered > Some(0));

        outdate(&tree);
        let (found, _) = faults(&layers, &tree);
        assert!(found.len() == 1 && found[0].starts_with(STALE), "{found:?}");
        escape(&tree);
        layers.push(put(
            dir.path(),
            "more.toml",
            UNREAD.to_owned() + &private_parity(),
        ));
        let (found, plan) = faults(&layers, &tree);
        let unread = "spec coverage: mios-xbox: colors.spec_probe_unread applies";
        let parity =
            "spec coverage: parity: identity.default_password differs from identity.username ";
        assert_eq!(found.len(), 3, "{found:?}");
        for (why, want) in found.iter().zip([unread, parity, ESCAPED]) {
            assert!(why.starts_with(want), "{why}");
        }
        assert!(!json_text(&plan).contains(PRIVATE));
    }

    #[test]
    fn every_command_is_refused_before_it_touches_anything() {
        const CHILD: &str = "XBOX_BUILD_TEST_ADMISSION";
        if let Some(line) = env::var_os(CHILD) {
            let line = line.into_string().unwrap();
            let args: Vec<_> = line.split(' ').map(str::to_owned).collect();
            std::process::exit(main(&args));
        }
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name);
        let ran = path("ran");
        for program in [
            "flock",
            "systemd-run",
            "virsh",
            "qemu-img",
            "guestfish",
            "curl",
            "7z",
        ] {
            let text = format!("#!/bin/sh\necho {program} >> '{}'\nexit 9\n", ran.display());
            let made = put(&path("bin"), program, text);
            fs::set_permissions(made, Permissions::from_mode(0o755)).unwrap();
        }
        let saved = put(&path("saved"), "xbox-spec.json", "saved");
        let own = format!(
            "[windows.xbox.build]\nwork_root = \"{0}/work\"\nartifact_root = \"{0}/made\"\nexchange_disk_gib = 1\n",
            dir.path().display()
        );
        put(dir.path(), "own.toml", own + &declared());
        put(&path("unread"), "more.toml", UNREAD);
        put(
            &path("ungated"),
            "more.toml",
            "[spec.coverage]\ngated = []\n",
        );
        put(&path("parity"), "more.toml", private_parity());
        let full = "[windows.xbox.build]\nexchange_disk_gib = 1099511627776\n";
        put(&path("full"), "more.toml", full);
        // `more` names the folder of the layers on top.
        let run = |command: &str, more: &str, tree: &Path| {
            let args = match command {
                "service" | "gate" => format!("{command} --build-dir {}", path("saved").display()),
                _ => command.to_owned(),
            };
            let exe = env::current_exe().unwrap();
            let mut child = Command::new("unshare");
            child.arg("--map-root-user").arg(exe); // the build itself wants root
            let done = child
                .args(["xbox::build::tests::every_command_is_refused_before_it_touches_anything"])
                .args(["--exact", "--nocapture"])
                .env(CHILD, args)
                .env("MIOS_ROOT", tree)
                .env("MIOS_VENDOR_TOML", repo().join(LAYERS[0]))
                .env("MIOS_VENDOR_TOML_D", path("none"))
                .env("MIOS_HOST_TOML", repo().join(LAYERS[1]))
                .env("MIOS_HOST_TOML_D", path("none"))
                .env("MIOS_USER_TOML", path("own.toml"))
                .env("MIOS_USER_TOML_D", path(more))
                .env("PATH", format!("{}:/usr/bin:/bin", path("bin").display()))
                .env_remove(SCOPED_ENV)
                .output()
                .unwrap();
            let said = [done.stdout, done.stderr].concat();
            let said = String::from_utf8_lossy(&said).into_owned();
            assert!(!path("work").exists() && !path("made").exists(), "{said}");
            assert_eq!(fs::read_dir(path("saved")).unwrap().count(), 1);
            assert_eq!(fs::read_to_string(&saved).unwrap(), "saved");
            (done.status.code(), said)
        };
        // Settings that pass get as far as the build lock.
        let tree = own_tree(dir.path());
        assert_eq!(run("stage", "none", &tree).0, Some(9));
        assert_eq!(fs::read_to_string(&ran).unwrap(), "flock\n");
        fs::remove_file(&ran).unwrap();
        let (code, said) = run("run", "full", &tree);
        assert!(
            code == Some(2) && said.contains("exchange_disk_gib"),
            "{said}"
        );
        assert!(!ran.exists());

        outdate(&tree);
        let outside = own_tree(&path("outside"));
        escape(&outside);
        let (stale, escaped) = (
            format!("[preflight] {STALE}"),
            format!("[preflight] {ESCAPED}"),
        );
        let unread = "[preflight] spec coverage: mios-xbox: colors.spec_probe_unread ";
        let mut cases = vec![
            ("run", "none", &outside, &*escaped),
            ("run", "ungated", &tree, "this pipeline requires its image"),
            (
                "run",
                "parity",
                &tree,
                "identity.default_password differs from identity.username",
            ),
        ];
        for command in &COMMANDS[1..] {
            cases.push((command, "unread", &tree, unread));
            cases.push((command, "none", &tree, &stale));
        }
        let (run, ran) = (&run, &ran);
        std::thread::scope(|scope| {
            for cases in cases.chunks(cases.len().div_ceil(4)) {
                scope.spawn(move || {
                    for (command, more, tree, want) in cases {
                        let (code, said) = run(command, more, tree);
                        assert_eq!(code, Some(2), "{command} {more}: {said}");
                        assert!(said.contains(want), "{command} {more}: {said}");
                        assert!(
                            !said.contains(PRIVATE) && !ran.exists(),
                            "{command} {more}: {said}"
                        );
                    }
                });
            }
        });
    }

    /// Answers like virsh, qemu-img and libguestfs, and unwinds in the first wait when told to.
    struct Fake {
        dir: PathBuf,
        status: &'static str,
        interrupt: bool,
        /// What the copy-out finds: a capture record and start2.bin.
        capture: Option<(String, &'static str)>,
        state: RefCell<Option<&'static str>>,
        log: Rc<RefCell<Vec<String>>>,
        /// How many times submitting the job fails with a fault that a retry clears.
        faults: Rc<Cell<u32>>,
    }

    struct Guest(&'static str, Rc<RefCell<Vec<String>>>, Rc<Cell<u32>>);

    impl PowerShell for Guest {
        fn run_ps(&self, script: &str) -> winrm::Result<Reply> {
            let polled = script.contains("status.json");
            let mut log = self.1.borrow_mut();
            if script.contains("Register-ScheduledTask") {
                log.push("submit".into());
                assert!(script.contains("S-1-5-18"));
                if let Some(left) = self.2.get().checked_sub(1) {
                    self.2.set(left);
                    let mut fault = winrm::Error::new(winrm::Kind::WsmanFault, "key deleted");
                    fault.wsman_fault_code = Some(0x8007_03FA);
                    return Err(fault);
                }
            }
            if script.contains("shutdown.exe") {
                log.push("reboot".into());
            }
            let boots = log.iter().filter(|line| *line == "reboot").count();
            if script.contains("LastBootUpTime") {
                return Ok(Reply {
                    std_out: format!("boot {boots}").into(),
                    ..Default::default()
                });
            }
            Ok(Reply {
                std_out: if polled { self.0 } else { "5" }.into(),
                ..Default::default()
            })
        }
        fn run_ps_input(&self, script: &str, _: &str) -> winrm::Result<Reply> {
            self.run_ps(script)
        }
    }

    impl Host for Fake {
        fn run(&self, argv: &[&str]) -> (i32, String) {
            let mut state = self.state.borrow_mut();
            let (mut said, mut out) = (argv[3.min(argv.len() - 1)].to_owned(), String::new());
            match argv {
                ["virsh", _, "test:///default", ..] => said.clear(),
                [_, _, _, "domstate", "worker"] => {
                    return state.map_or((1, "no domain".into()), |state| (0, state.into()))
                }
                [_, _, _, "domstate", _] => return (0, "shut off\n".into()),
                [_, _, _, "domifaddr", ..] => return (0, " v 52:54 ipv4 127.0.0.1/24\n".into()),
                [_, _, _, "dumpxml", ..] => {
                    let vars = self.dir.join("vars").display().to_string();
                    out = format!("<domain type='kvm'><name>base</name><os><type>hvm</type><nvram>{vars}</nvram></os><devices><disk type='file' device='disk'><driver name='qemu' type='qcow2'/><source file='/b'/><target dev='vda' bus='virtio'/></disk></devices></domain>");
                }
                [_, _, _, "start", _] => *state = Some("running"),
                [_, _, _, "undefine", ..] => *state = None,
                [_, _, _, _, _] if argv[0] == "virsh" => *state = Some("shut off"),
                ["qemu-img", .., "1G"] => {
                    fs::write(argv[5], "").unwrap();
                    said = "exchange".into();
                }
                ["qemu-img", .., overlay] => {
                    fs::write(overlay, "x").unwrap();
                    said = "overlay".into();
                }
                ["env", ..] => {
                    let overlay = self.dir.join("work/build-1/worker/worker-overlay.qcow2");
                    said = format!("guestfish {} overlay={}", argv[4], overlay.exists());
                    if let (Some((record, blob)), "--ro") = (&self.capture, argv[4]) {
                        let out = self.dir.join("work/build-1/capture/copy-out/out");
                        save(&out.join("capture.json"), record);
                        save(&out.join("start2.bin"), blob);
                    }
                }
                _ => panic!("unexpected command {argv:?}"),
            }
            self.log.borrow_mut().push(said);
            (0, out)
        }
        fn sleep(&self, _: Duration) {
            if self.interrupt && *self.state.borrow() == Some("running") {
                resume_unwind(Box::new(Interrupt));
            }
        }
        fn mem_available_gib(&self) -> Result<f64, WorkerError> {
            Ok(64.0)
        }
        fn watchdog_inactive(&self) -> Result<bool, WorkerError> {
            Ok(true)
        }
        fn qemu_access(&self, _: &WorkerConfig, _: bool) -> Result<(), WorkerError> {
            Ok(())
        }
        fn session(
            &self,
            _: &WorkerConfig,
            _: Ipv4Addr,
        ) -> Result<Box<dyn PowerShell>, WorkerError> {
            Ok(Box::new(Guest(
                self.status,
                self.log.clone(),
                self.faults.clone(),
            )))
        }
    }

    /// Run the worker stage; the outcome, what was asked in order, and what is left of its files.
    fn drive(
        status: &'static str,
        interrupt: bool,
        faults: u32,
    ) -> (std::thread::Result<Outcome<()>>, String, usize) {
        let dir = tempfile::tempdir().unwrap();
        let mut b = small(dir.path());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        set(
            b.doc.get_mut().unwrap(),
            "spec.probe.winrm_port",
            i64::from(port),
        );
        save(&dir.path().join("vars"), "");
        let job = dir.path().join("work/build-1/job");
        save(&job.join("payload/autounattend.xml"), "secret");
        let host = Fake {
            dir: dir.path().into(),
            status,
            interrupt,
            capture: None,
            state: RefCell::default(),
            log: Rc::default(),
            faults: Rc::new(Cell::new(faults)),
        };
        let done = catch_unwind(AssertUnwindSafe(|| stage_worker(&b, &job, &host)));
        assert!(!job.exists() && host.state.borrow().is_none());
        let left = fs::read_dir(dir.path().join("work/build-1/worker")).unwrap();
        let mut log = host.log.take();
        log.retain(|line| !line.is_empty());
        (done, log.join(","), left.count())
    }

    #[test]
    fn the_worker_is_always_copied_out_and_removed() {
        const ORDER: &str = "exchange,guestfish --rw overlay=false,dumpxml,overlay,define,start,submit,shutdown,guestfish --ro overlay=false,undefine";
        let (done, log, left) = drive(r#"{"stage": "done", "status": "done"}"#, false, 0);
        done.ok().unwrap().unwrap();
        assert_eq!((log.as_str(), left), (ORDER, 0));

        let failed = r#"{"stage": "convert", "status": "failed", "error": "no space"}"#;
        let (done, log, left) = drive(failed, false, 0);
        assert_eq!(
            why(done.ok().unwrap()),
            "worker job convert failed: no space"
        );
        assert_eq!((log.as_str(), left), (ORDER, 0));

        let (done, log, left) = drive("{}", true, 0);
        assert!(done.unwrap_err().is::<Interrupt>());
        assert_eq!((log.as_str(), left), (ORDER, 0));

        // One lost shell is retried; a worker that never recovers is named, and still removed.
        let (done, log, left) = drive(r#"{"stage": "done", "status": "done"}"#, false, 1);
        done.ok().unwrap().unwrap();
        assert_eq!(
            (log, left),
            (ORDER.replace("submit", &["submit"; 2].join(",")), 0)
        );
        let (done, log, left) = drive("{}", false, 99);
        assert!(why(done.ok().unwrap()).contains("0x800703fa, attempt 7/7"));
        assert_eq!(
            (log, left),
            (ORDER.replace("submit", &["submit"; 7].join(",")), 0)
        );
    }

    #[test]
    fn a_captured_layout_is_installed_and_a_bad_one_is_not() {
        for (pins, ok) in [("[]", true), (r#"[{"desktopAppLink": "x.lnk"}]"#, false)] {
            let dir = tempfile::tempdir().unwrap();
            let mut b = small(dir.path());
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = i64::from(listener.local_addr().unwrap().port());
            let (_, live) = live();
            let doc = b.doc.get_mut().unwrap();
            set(doc, "spec.probe.winrm_port", port);
            set(doc, "users", &live["users"]);
            set(doc, "registry", &live["registry"]);
            for key in ["capture", "folders", "layout_family_source"] {
                set(
                    doc,
                    &format!("spec.start.{key}"),
                    &live["spec"]["start"][key],
                );
            }
            set(doc, "spec.start.pins", Value::List(vec![]));
            let script = "MiOS-Xbox-Capture.ps1";
            save(&b.tree.join(WINDOWS_BUILD_DIR).join(script), script);
            save(&dir.path().join("vars"), "");
            let observed = live["registry"].rows().iter().map(|row| {
                dict! {"key" => &row["key"], "name" => &row["name"], "value" => &row["data"]}
            });
            let observed = Value::List(observed.collect()).json().dumps(false, true);
            let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
            let record = format!(
                r#"{{"schema": "mios-xbox-start-capture/1", "status": "done", "family": "br_a", "start2_sha256": "{sha}",
                "start2_size": 3, "pinned_export": {{"pinnedList": {pins}}}, "policy_observed": {observed}}}"#
            );
            let host = Fake {
                dir: dir.path().into(),
                status: "",
                interrupt: false,
                capture: Some((record, "abc")),
                state: RefCell::default(),
                log: Rc::default(),
                faults: Rc::default(),
            };
            let done = stage_capture(&b, Some("br_a"), &host);
            let family = stage_family(&b, "br_a");
            if ok {
                done.unwrap();
                assert!(b.path("reports/start-capture.json").is_file());
                assert_eq!(family.unwrap(), "br_a");
            } else {
                assert!(why(done).contains("captured Start grid has 1 pins"));
                assert!(why(family).ends_with("no fallback blob"));
                assert!(!b.tree.join("a").exists());
            }
        }
    }

    #[test]
    fn an_interrupt_cleans_up_and_then_ends_the_process() {
        const CHILD: &str = "XBOX_BUILD_TEST_INTERRUPT";
        if let Some(dir) = env::var_os(CHILD) {
            let dir = PathBuf::from(dir);
            // SAFETY: a test runner started in the background passes on an ignored SIGINT; this child must not keep it.
            unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
            interruptible(|| {
                let waited = catch_unwind(|| {
                    fs::write(dir.join("ready"), "").unwrap();
                    Attended.sleep(Duration::from_secs(60));
                });
                fs::write(dir.join("cleaned"), "").unwrap();
                waited.unwrap_or_else(|panic| resume_unwind(panic));
            });
            unreachable!();
        }
        let dir = tempfile::tempdir().unwrap();
        let test = "xbox::build::tests::an_interrupt_cleans_up_and_then_ends_the_process";
        let mut child = Command::new(env::current_exe().unwrap())
            .args([test, "--exact"])
            .env(CHILD, dir.path())
            .spawn()
            .unwrap();
        while !dir.path().join("ready").exists() {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::thread::sleep(Duration::from_millis(200));
        // A test runs beside the idle main thread, which a process-wide signal would reach: signal every thread.
        while child.try_wait().unwrap().is_none() {
            for task in fs::read_dir(format!("/proc/{}/task", child.id()))
                .into_iter()
                .flatten()
            {
                let tid: i32 = task.unwrap().file_name().to_str().unwrap().parse().unwrap();
                // SAFETY: a plain system call on this test's own child.
                unsafe { libc::syscall(libc::SYS_tgkill, child.id(), tid, libc::SIGINT) };
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        assert_eq!(child.wait().unwrap().signal(), Some(libc::SIGINT));
        assert!(dir.path().join("cleaned").exists());
    }

    #[test]
    fn a_plan_names_what_is_missing_and_only_asks_for_domain_states() {
        struct Off;
        impl Host for Off {
            fn run(&self, argv: &[&str]) -> (i32, String) {
                assert!(argv.contains(&"domstate"), "{argv:?}");
                (0, "shut off\n".into())
            }
        }
        let tree = repo();
        let dir = tempfile::tempdir().unwrap();
        let page = "[theme.wallpaper]\nhtml_path = '/usr/share/mios/branding/no-such-living-wallpaper.html'\n";
        save(&dir.path().join("no-page.toml"), page);
        let mut layers = LAYERS.map(|layer| tree.join(layer)).to_vec();
        let got = plan(&layers, &tree, &Off).unwrap();
        // Unmapped settings are the coverage test's; their names may hold these words.
        let problems = |got: &Value| {
            let rows = got["problems"].rows().iter().map(Value::text);
            let rows = rows.filter(|row| !row.starts_with("spec coverage: "));
            rows.map(str::to_owned).collect::<Vec<_>>()
        };
        let odd = |row: &String| row.contains("wallpaper") || row.contains("services.");
        assert!(!problems(&got).iter().any(odd), "{:?}", problems(&got));
        assert_eq!(got["first_logon_commands"], Value::Bool(false));
        assert_eq!(
            got["capabilities_baked_offline"],
            dict! {"OpenSSH.Server" => "OpenSSH-Server-Package"}
        );
        let known = &crate::xbox::testing::live().1["spec"]["services"];
        let mut known: Vec<Value> = known.as_dict().unwrap().keys().map(Value::from).collect();
        known.sort_by_key(|name| name.text().to_owned());
        assert_eq!(got["services"].rows(), known);
        let tools = got["tools"].as_dict().unwrap();
        assert!(tools.get("pwsh").is_some());
        for (tool, here) in tools.items() {
            let missing = format!("host tool {tool} missing");
            assert_eq!(problems(&got).contains(&missing), !here.truthy(), "{tool}");
        }
        layers.push(dir.path().join("no-page.toml"));
        let bad = problems(&plan(&layers, &tree, &Off).unwrap());
        assert!(bad
            .iter()
            .any(|row| row.starts_with("windows.xbox.wallpaper.html_ref: ")));
    }

    #[test]
    fn a_job_holds_the_inputs_and_refuses_what_is_missing() {
        let dir = tempfile::tempdir().unwrap();
        let b = small(dir.path());
        let path = |name: &str| dir.path().join(name);
        for name in ["MiOS-Xbox-Worker.ps1", "New-MiOSXboxImage.ps1"] {
            save(&b.tree.join(WINDOWS_BUILD_DIR).join(name), name);
        }
        save(&b.guest_spec_path(), "{}");
        save(&b.path("payload/autounattend.xml"), "x");
        save(&path("uup/Sub/a.esd"), "x");
        for name in ["drivers", "converter"] {
            fs::create_dir(path(name)).unwrap();
        }
        let mut inputs: Value = ["drivers", "uup", "converter", "fod"]
            .map(|name| (format!("{name}_dir"), path(name).display().to_string()))
            .into_iter()
            .collect();
        let write = |inputs: &Value| write_json(&path("work/build-1/inputs.json"), inputs).unwrap();
        write(&inputs);
        assert!(why(stage_job(&b, "BR_A")).contains("FOD set was not fetched"));
        save(&path("fod/Ssh~31bf3856ad364e35~amd64~~.cab"), "cab");
        assert_eq!(
            why(stage_job(&b, "BR_A")),
            "[job] Start layout of family BR_A is not staged"
        );
        assert_eq!(
            why(stage_family(&b, "br_a")),
            "[family] a/start2.bin (family br_a) is not captured yet (capture it on the worker: build.py capture); no fallback blob"
        );
        assert_eq!(
            why(stage_family(&b, "ge_unknown")),
            "[family] image build family 'ge_unknown' has no [windows.xbox.start.layout_assets.ge_unknown] (capture it on the worker: build.py capture); no fallback blob"
        );
        save(&b.tree.join("a/start2.bin"), "abc");
        let job = stage_job(&b, "BR_A").unwrap();
        assert!(job.join("fod/Ssh~31bf3856ad364e35~amd64~~.cab").is_file());
        assert_eq!([mode(&job), mode(&job.join("uup/Sub"))], [0o700; 2]);
        let linked = fs::metadata(job.join("uup/Sub/a.esd")).unwrap();
        assert_eq!(linked.nlink(), 2);
        let sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        let index = read_json(&job.join("start-assets/start-assets.json")).unwrap();
        assert_eq!(
            index.repr(),
            format!("{{'br_a': {{'start2_sha256': '{sha}'}}}}")
        );
        // What json.dump(..., indent=2, sort_keys=True) wrote for the same build.
        assert_eq!(
            fs::read_to_string(job.join("job.json")).unwrap(),
            "{\n  \"build\": \"build-1\",\n  \"converter_entry\": \"c.cmd\",\n  \"family\": \"BR_A\",\n  \"iso_label\": null,\n  \"iso_name\": \"a.iso\",\n  \"schema\": \"mios-xbox-job/1\"\n}\n"
        );
        symlink("/etc/passwd", path("drivers/link")).unwrap();
        assert!(why(stage_job(&b, "br_a")).ends_with("drivers/link is a symlink (refused)"));
        set(&mut inputs, "drivers_dir", "/none/such");
        write(&inputs);
        assert!(stage_job(&b, "br_a").is_err());
    }

    #[test]
    fn the_image_gate_takes_only_a_finished_iso_and_must_reject_old_media() {
        let dir = tempfile::tempdir().unwrap();
        let mut b = small(dir.path());
        let out = b.path("worker-out/out");
        let iso = out.join("a.iso");
        let gate = |code| move |_: &Path, _: &Path| Ok(code);
        let sha = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD";
        let result = format!(
            r#"{{"status": "done", "family": "BR_A", "iso": {{"sha256": "{sha}", "size": 3}}}}"#
        );
        save(&iso, "abc");
        save(&out.join("result.json"), &result);
        for status in [
            r#"{"stage": "convert", "status": "done"}"#,
            r#"{"stage": "done", "status": "failed"}"#,
        ] {
            save(&out.join("status.json"), status);
            let gated = stage_gate_image(&b, &|_, _| panic!("a stale image was gated"));
            assert!(why(gated).contains("stale or partial") && iso.is_file());
        }
        save(
            &out.join("status.json"),
            r#"{"stage": "done", "status": "done"}"#,
        );
        save(&iso, "abcd");
        assert!(why(stage_gate_image(&b, &gate(0))).contains("differs from the worker's record"));
        save(&iso, "abc");
        assert!(why(stage_gate_image(&b, &gate(1))).contains("NON-CONFORMING"));
        assert!(b.path("a.iso.rejected").exists() && !b.path("a.iso").exists());
        save(&iso, "abc");
        let (iso, result) = stage_gate_image(&b, &gate(0)).unwrap();
        assert_eq!(
            (mode(&iso), iso.as_path()),
            (0o600, b.path("a.iso").as_path())
        );

        assert!(why(stage_gate_negative(&b, &gate(1))).ends_with("old one.iso missing"));
        let old = dir.path().join("old one.iso");
        save(&old, "no iso");
        assert!(why(stage_gate_negative(&b, &gate(0))).ends_with("(rc 0): the gate does not bite"));
        assert!(why(iso_gate(&b, &old, &b.path("r"), 0)).contains("install.wim"));
        let scratch = private_scratch("gate.", dir.path()).unwrap();
        assert_eq!(mode(scratch.path()), 0o700);
        let negative = stage_gate_negative(&b, &gate(1)).unwrap();
        let report = "reports/conform-negative-old_one.iso.json";
        assert_eq!(negative[old.to_str().unwrap()].text(), report);

        save(&b.path(MANIFEST_NAME), r#"{"schema": "s"}"#);
        save(&b.guest_spec_path(), "{}");
        save(&b.tree.join("a/start2.bin"), "abc");
        stage_manifest(&b, &iso, &result, negative).unwrap();
        let made = &b.manifest().unwrap()["build"];
        assert_eq!(made["start_layout"]["family"].text(), "br_a");
        assert_eq!(
            made["start_layout"]["start2_sha256"].text(),
            sha.to_lowercase()
        );
        assert_eq!(
            made["windows"].repr(),
            "{'branch': None, 'build': None, 'edition': None, 'family': 'BR_A', 'ubr': None}"
        );
        let doc = b.doc.get_mut().unwrap();
        set(doc, "spec.gate.negative_controls", Value::List(vec![]));
        assert!(why(stage_gate_negative(&b, &gate(1))).contains("negative_controls is empty"));
    }

    #[test]
    fn the_handoff_locks_limits_memory_and_keeps_the_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let args = ["service", "--build-dir=/b", "--family", ""].map(str::to_owned);
        let b = small(dir.path());
        let command = scoped(&args, &b.spec().unwrap()["spec"]["build"]).unwrap();
        let text: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        let exe = env::current_exe().unwrap();
        let want = format!("-w 600 /l systemd-run --scope -q -p MemoryMax=6G -p MemorySwapMax=0 --setenv=XBOX_BUILD_SCOPED=1 {} run build.py service --build-dir=/b --family ", exe.display());
        assert_eq!(
            (command.get_program().to_str(), text.join(" ")),
            (Some("flock"), want)
        );
        let parsed = parse(&args).unwrap();
        assert_eq!(
            (parsed.command, parsed.build_dir, parsed.family),
            ("service", Some("/b"), None)
        );
        let bad = |args: &[&str]| {
            parse(&args.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>())
                .err()
                .unwrap()
        };
        assert!(bad(&["--family", "f"]).contains("required: command"));
        assert!(bad(&["stage", "gate"]).contains("unrecognized"));
        assert!(bad(&["gate", "--build-dir", "--family"]).contains("expected one"));
    }

    /// Records its programs and answers all of them with one code.
    struct Answers {
        code: i32,
        access: Result<(), WorkerError>,
        ran: RefCell<Vec<String>>,
    }
    impl Host for Answers {
        fn run(&self, argv: &[&str]) -> (i32, String) {
            self.ran.borrow_mut().push(argv[0].to_owned());
            (self.code, "Permission denied".into())
        }
        fn qemu_access(&self, cfg: &WorkerConfig, validate_only: bool) -> Result<(), WorkerError> {
            assert!(validate_only && cfg.work_dir.starts_with(&cfg.work_root));
            self.access.clone()
        }
    }
    fn answers(code: i32) -> Answers {
        Answers {
            code,
            access: Ok(()),
            ran: RefCell::default(),
        }
    }

    #[test]
    fn preflight_asks_for_room_then_paths_then_a_virsh_that_reads() {
        const HEAVY: [&str; 4] = ["capture", "stage", "service", "run"];
        let dir = tempfile::tempdir().unwrap();
        let mut b = small(dir.path());
        let artifacts = dir.path().join("art");
        let mut doc = b.doc.take().unwrap();
        set(
            &mut doc,
            "spec.build.artifact_root",
            artifacts.display().to_string(),
        );
        let denied = answers(1);
        for command in HEAVY {
            let refused = why(host_preflight(command, &doc, &denied));
            assert!(
                refused.starts_with("[preflight] virsh cannot read"),
                "{refused}"
            );
        }
        assert_eq!(denied.ran.take(), ["virsh"; 4]);
        host_preflight("gate", &doc, &denied).unwrap(); // no VM: no program runs
        host_preflight("run", &doc, &answers(0)).unwrap();

        let start = |doc: &Value, host: &Answers| {
            let args = Args {
                command: "stage",
                ..Args::default()
            };
            begin(&args, doc, vec![], b.tree.clone(), Value::dict(), host)
        };
        assert!(why(start(&doc, &denied)).contains("virsh cannot read") && !artifacts.exists());
        assert!(start(&doc, &answers(0)).unwrap().root.is_dir());

        let unsafe_path = Answers {
            access: Err(WorkerError("unsafe path".into())),
            ..answers(0)
        };
        assert_eq!(
            why(host_preflight("run", &doc, &unsafe_path)),
            "[preflight] unsafe path"
        );
        let mut full = doc.clone();
        set(&mut full, "spec.build.work_root", FULL);
        let silent = answers(0);
        for command in HEAVY.into_iter().chain(["gate"]) {
            assert!(why(host_preflight(command, &full, &silent)).contains("storage work_root"));
        }
        assert!(silent.ran.take().is_empty() && unsafe_path.ran.take().is_empty());
    }

    #[test]
    fn a_command_is_admitted_before_anything_starts() {
        let args = |command, build_dir| Args {
            command,
            build_dir,
            ..Args::default()
        };
        assert!(why(allowed(&args("stage", None), false)).ends_with("run with sudo"));
        assert!(why(allowed(&args("gate", None), true)).contains("needs --build-dir"));
        allowed(&args("run", None), true).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).display().to_string();
        let tree = own_tree(dir.path());
        let mut layers = LAYERS.map(|layer| repo().join(layer)).to_vec();
        layers.push(put(dir.path(), "own.toml", declared()));
        let mut merged = base::load_merged(Some(&layers)).unwrap();
        for (key, value) in [
            ("work_root", path("work").into()),
            ("artifact_root", path("art").into()),
            ("exchange_disk_gib", Value::Int(1)),
        ] {
            set(&mut merged, &format!("windows.xbox.build.{key}"), value);
        }
        let admit = |args: &Args, merged: &Value| admitted(args, merged, &layers, &tree);
        admit(&args("run", None), &merged).unwrap();
        let mut full = merged.clone();
        set(&mut full, "windows.xbox.build.work_root", FULL);
        assert!(why(admit(&args("run", None), &full)).contains("exchange_disk_gib"));

        // A resumed build is measured where it recorded its work and where its output is.
        let (old, recorded) = (path("old"), path("recorded"));
        for command in ["gate", "service"] {
            let resume = |work: &str, gib: i64| {
                let build = dict! {"work_root" => work, "exchange_disk_gib" => gib};
                let saved = dict! {"spec" => dict! {"build" => build}};
                save(
                    &dir.path().join("old/xbox-spec.json"),
                    &saved.json().dumps(false, true),
                );
                admit(&args(command, Some(&old)), &merged)
            };
            resume(&recorded, 1).unwrap();
            let refused = why(resume(FULL, 1));
            assert!(
                refused.contains(&format!("storage work_root {FULL}"))
                    && !refused.contains("artifact_root")
            );
            let refused = why(resume(&recorded, 1 << 40));
            for low in [
                format!("work_root {recorded}"),
                format!("artifact_root {old}"),
            ] {
                assert!(refused.contains(&format!("storage {low}: ")), "{refused}");
            }
        }
        assert!(!dir.path().join("work").exists() && !dir.path().join("art").exists());

        let layer =
            format!("[windows.xbox.build]\nwork_root = '{FULL}'\nartifact_root = '{FULL}'\n");
        let top = dir.path().join("top.toml");
        save(&top, &layer);
        let layers = [layers.to_vec(), vec![top]].concat();
        let mut plan = plan(&layers, &tree, &answers(1)).unwrap();
        let blockers = plan["blockers"].rows().iter().map(Value::text);
        let blockers: Vec<_> = blockers.filter(|why| why.starts_with("storage ")).collect();
        assert!(blockers[0].contains("work_root") && blockers[1].contains("artifact_root"));
        assert_eq!(
            plan["storage"]["required_gib"],
            live().1["spec"]["build"]["exchange_disk_gib"]
        );
        set(&mut plan, "problems", Value::Null);
        assert_eq!(plan_code(&plan), 2);
        set(&mut plan, "blockers", Value::Null);
        assert_eq!(plan_code(&plan), 0);
    }

    #[test]
    fn the_image_names_its_own_build_family() {
        if !have(&["wimlib-imagex", "hivexregedit"]) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut b = small(dir.path());
        let doc = b.doc.get_mut().unwrap();
        set(doc, "spec.source", dict! {"edition" => "Professional"});
        set(doc, "spec.start.layout_family_source", "BuildBranch");
        let windows = dict! {"edition" => "professional", "lang" => "en-us"};
        let manifest = dict! {"artifacts" => dict! {"windows_uup" => windows}};
        save(&b.path(MANIFEST_NAME), &json_text(&manifest));
        let (image, uup) = (dir.path().join("image"), dir.path().join("uup"));
        let inputs = dict! {"uup_dir" => uup.display().to_string()};
        save(
            &dir.path().join("work/build-1/inputs.json"),
            &json_text(&inputs),
        );
        fs::create_dir(&uup).unwrap();
        assert!(why(image_family(&b)).ends_with("no professional_en-us.esd"));
        let hive = "[\\Microsoft\\Windows NT\\CurrentVersion]\n\"BuildBranch\"=\"ge_unknown\"\n";
        put_hive(&image, "Windows/System32/config/SOFTWARE", hive);
        let esd = uup.join("professional_en-us.esd");
        let argv = [
            "wimlib-imagex",
            "capture",
            image.to_str().unwrap(),
            esd.to_str().unwrap(),
            "Pro",
            "--image-property=WINDOWS/EDITIONID=Professional",
        ];
        assert_eq!(support::run(&argv, None, None).unwrap().code, 0);
        assert_eq!(image_family(&b).unwrap(), "ge_unknown");
        let renamed = uup.join("MetadataESD_professional_en-us.esd");
        fs::rename(esd, &renamed).unwrap();
        assert_eq!(
            edition_esd(&uup, "professional", "en-us").unwrap(),
            Some(renamed)
        );
    }
}
